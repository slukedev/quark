//! Certificates from an ACME CA (RFC 8555) such as Let's Encrypt, when `[acme]` is on.
//!
//! Each domain and component gets its own certificate, so a name whose DNS isn't set up yet
//! can't hold the others back. Challenges are HTTP-01, answered by the web listener at
//! `/.well-known/acme-challenge/`. Certificates go to `<cert_dir>/<name>.acme/` as
//! `fullchain.pem` + `privkey.pem`, where the certificate store reloads them like any other;
//! the self-signed fallback serves until the first one arrives. A name that already has a real
//! certificate from elsewhere (Gluon copying Caddy's) is left alone while it's valid.
//!
//! Nothing here blocks startup: the work runs in the background, renews `acme.renew_days`
//! before expiry or once a third of the certificate's life is left, whichever comes later
//! (short-lived certificates), spread a little so many names don't renew at once, and after a
//! failure tries again later, waiting longer each time.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::BodyExt;
use instant_acme::{
    Account, AccountCredentials, AuthorizationStatus, BodyWrapper, BytesResponse, ChallengeType, Identifier, NewAccount, NewOrder,
    OrderStatus, RetryPolicy,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use tokio::sync::Notify;

use crate::config::AcmeSection;
use crate::modules::Module;
use crate::server::Server;

const DAY_MS: i64 = 86_400_000;
/// How often the names are looked at, besides when the config changes.
const TICK: Duration = Duration::from_secs(600);
/// A new certificate is never renewed sooner than this, whatever its dates say.
const MIN_LIFE_MS: i64 = 3_600_000;
/// One certificate from order to download.
const ISSUE_TIMEOUT: Duration = Duration::from_secs(300);
/// A challenge answer is served this long at most.
const CHALLENGE_TTL: Duration = Duration::from_secs(600);
/// Looked at again this often while another certificate covers the name.
const ELSEWHERE_RECHECK_MS: i64 = DAY_MS;
const FIRST_RETRY: Duration = Duration::from_secs(600);
const LONGEST_RETRY: Duration = Duration::from_secs(6 * 3600);

/// Starts the certificate manager.
pub struct Acme;

#[async_trait]
impl Module for Acme {
    fn name(&self) -> &'static str {
        "acme"
    }

    fn start(&self, srv: &Arc<Server>) {
        let srv = Arc::downgrade(srv);
        tokio::spawn(async move { manage(srv).await });
    }
}

/// HTTP-01 answers waiting for the CA, by token.
#[derive(Default)]
struct Challenges(Mutex<HashMap<String, (String, Instant)>>);

/// Wakes the manager early, after a config change.
#[derive(Default)]
struct Wake(Notify);

/// Looks at the names again soon, e.g. after `reload` turned ACME on or added a domain.
pub fn wake(srv: &Server) {
    srv.ext::<Wake>().0.notify_one();
}

/// The key authorization for an HTTP-01 token the CA asks for.
pub fn challenge_answer(srv: &Server, token: &str) -> Option<String> {
    let c = srv.ext::<Challenges>();
    let mut map = c.0.lock();
    let now = Instant::now();
    map.retain(|_, (_, until)| *until > now);
    map.get(token).map(|(answer, _)| answer.clone())
}

/// Serves challenge answers while held; they're withdrawn when it drops.
struct Served {
    srv: Arc<Server>,
    tokens: Vec<String>,
}

impl Served {
    fn add(&mut self, token: &str, answer: &str) {
        self.srv.ext::<Challenges>().0.lock().insert(token.to_string(), (answer.to_string(), Instant::now() + CHALLENGE_TTL));
        self.tokens.push(token.to_string());
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        let c = self.srv.ext::<Challenges>();
        let mut map = c.0.lock();
        for t in &self.tokens {
            map.remove(t);
        }
    }
}

// ------------------------------------------------------------------------------ decisions

/// What to do about one name now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// Ask the CA for a certificate.
    Order,
    /// Nothing until this time (ms).
    Wait(i64),
}

/// A certificate this manager got, as found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    /// The directory it came from: switching from staging to production replaces it.
    pub directory: String,
    pub not_before: i64,
    pub not_after: i64,
}

/// When a certificate valid from `not_before` to `not_after` (ms) is renewed: `renew_days`
/// before it ends, or when a third of its life is left if that's later, brought forward by
/// `jitter` (up to a day, and at most a tenth of that window).
pub fn renew_at(not_before: i64, not_after: i64, renew_days: u32, jitter: i64) -> i64 {
    let window = (i64::from(renew_days) * DAY_MS).min((not_after - not_before).max(0) / 3);
    not_after - window - jitter.clamp(0, (window / 10).min(DAY_MS - 1))
}

/// How long to wait after `failures` failed attempts in a row: 10 minutes, doubling, at most
/// 6 hours, so a fixed DNS record is picked up the same day and a broken name stays well under
/// the CA's limits (Let's Encrypt allows 5 failed validations per name per hour).
pub fn retry_after(failures: u32) -> Duration {
    let factor = 1u32.checked_shl(failures.saturating_sub(1).min(16)).unwrap_or(u32::MAX);
    FIRST_RETRY.saturating_mul(factor).min(LONGEST_RETRY)
}

/// Decides for one name. `ours` is what this manager stored, `elsewhere` the expiry of a real
/// certificate from another source.
pub fn plan(ours: Option<&Issued>, elsewhere: Option<i64>, directory: &str, now: i64, renew_days: u32, jitter: i64) -> Plan {
    let window = i64::from(renew_days) * DAY_MS;
    if let Some(other) = elsewhere.filter(|t| *t - window > now) {
        let mine = ours.filter(|o| o.directory == directory).map_or(i64::MIN, |o| o.not_after);
        if other >= mine {
            return Plan::Wait((now + ELSEWHERE_RECHECK_MS).min(other - window));
        }
    }
    match ours {
        Some(o) if o.directory == directory => {
            let at = renew_at(o.not_before, o.not_after, renew_days, jitter);
            if at > now {
                Plan::Wait(at)
            } else {
                Plan::Order
            }
        }
        _ => Plan::Order,
    }
}

// ------------------------------------------------------------------------------ storage

#[derive(Serialize, Deserialize)]
struct Meta {
    directory: String,
}

/// Where the certificate for `name` is kept.
pub fn folder(cert_dir: &Path, name: &str) -> PathBuf {
    cert_dir.join(format!("{name}.acme"))
}

/// The certificate stored for `name`, when there is a readable one.
pub fn read_issued(dir: &Path) -> Option<Issued> {
    let meta: Meta = serde_json::from_slice(&std::fs::read(dir.join("acme.json")).ok()?).ok()?;
    let pem = std::fs::read(dir.join("fullchain.pem")).ok()?;
    let (not_before, not_after) = validity(&pem)?;
    Some(Issued { directory: meta.directory, not_before, not_after })
}

/// When the first certificate in a PEM chain starts and stops being valid (ms).
fn validity(pem: &[u8]) -> Option<(i64, i64)> {
    use rustls_pki_types::pem::PemObject;
    let der = rustls_pki_types::CertificateDer::pem_slice_iter(pem).next()?.ok()?;
    let (_, x) = x509_parser::parse_x509_certificate(&der).ok()?;
    Some((x.validity().not_before.timestamp() * 1000, x.validity().not_after.timestamp() * 1000))
}

/// Writes a certificate and its key, each through a temporary file and a rename, key first:
/// a reader sees the old pair, or the new key with the old certificate for an instant (which
/// it skips as mismatched), never a half-written file.
pub fn store(dir: &Path, chain: &str, key: &str, directory: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let write = |name: &str, data: &[u8], mode: u32| -> std::io::Result<()> {
        use std::io::Write;
        let tmp = dir.join(format!(".{name}.tmp"));
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, dir.join(name))
    };
    write("privkey.pem", key.as_bytes(), 0o600)?;
    write("fullchain.pem", chain.as_bytes(), 0o644)?;
    let meta = serde_json::to_vec(&Meta { directory: directory.to_string() }).map_err(std::io::Error::other)?;
    write("acme.json", &meta, 0o644)
}

// ------------------------------------------------------------------------------ the CA

#[derive(Debug, thiserror::Error)]
pub enum AcmeError {
    #[error("{0}")]
    Acme(#[from] instant_acme::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

/// Sends the ACME client's requests with reqwest, like the rest of Quark.
struct Http(reqwest::Client);

impl instant_acme::HttpClient for Http {
    fn request(
        &self,
        req: http::Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>> {
        let client = self.0.clone();
        Box::pin(async move {
            let (parts, body) = req.into_parts();
            let body = match body.collect().await {
                Ok(b) => b.to_bytes(),
                Err(never) => match never {},
            };
            let req =
                reqwest::Request::try_from(http::Request::from_parts(parts, body)).map_err(|e| instant_acme::Error::Other(e.into()))?;
            let resp = client.execute(req).await.map_err(|e| instant_acme::Error::Other(e.into()))?;
            Ok(BytesResponse::from(http::Response::<reqwest::Body>::from(resp)))
        })
    }
}

fn http_client(cfg: &AcmeSection) -> Result<Http, AcmeError> {
    let mut b = reqwest::Client::builder()
        .user_agent(concat!("quark/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .https_only(!crate::config::local_test_url(&cfg.directory))
        .redirect(reqwest::redirect::Policy::none());
    if let Some(path) = &cfg.ca_file {
        let pem = std::fs::read(path).map_err(|e| AcmeError::Other(format!("acme.ca_file {}: {e}", path.display())))?;
        let certs =
            reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| AcmeError::Other(format!("acme.ca_file {}: {e}", path.display())))?;
        b = b.tls_certs_merge(certs);
    }
    b.build().map(Http).map_err(|e| AcmeError::Other(e.to_string()))
}

/// The CA account, made on first use and kept in `<data_dir>/acme/` per directory.
async fn load_account(cfg: &AcmeSection, data_dir: &Path) -> Result<Account, AcmeError> {
    let id = hex::encode(&sha2::Sha256::digest(cfg.directory.as_bytes())[..8]);
    let path = data_dir.join("acme").join(format!("account-{id}.json"));
    if let Ok(raw) = tokio::fs::read(&path).await {
        if let Ok(creds) = serde_json::from_slice::<AccountCredentials>(&raw) {
            return Ok(Account::builder_with_http(Box::new(http_client(cfg)?)).from_credentials(creds).await?);
        }
        tracing::warn!(file = %path.display(), "the ACME account file is unreadable; making a new account");
    }
    let contact = cfg.email.as_ref().map(|e| format!("mailto:{e}"));
    let contacts: Vec<&str> = contact.iter().map(String::as_str).collect();
    let new = NewAccount { contact: &contacts, terms_of_service_agreed: true, only_return_existing: false };
    let (account, creds) = Account::builder_with_http(Box::new(http_client(cfg)?)).create(&new, cfg.directory.clone(), None).await?;
    let json = serde_json::to_vec(&creds).map_err(|e| AcmeError::Other(e.to_string()))?;
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let tmp = path.with_extension("tmp");
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)
    })
    .await
    .map_err(|e| AcmeError::Other(e.to_string()))??;
    tracing::info!(directory = %cfg.directory, "made an ACME account");
    Ok(account)
}

/// Orders one certificate for `name`: (chain PEM, key PEM).
async fn issue(srv: &Arc<Server>, account: &Account, name: &str) -> Result<(String, String), AcmeError> {
    let ids = [Identifier::Dns(name.to_string())];
    let mut order = account.new_order(&NewOrder::new(&ids)).await?;
    let mut served = Served { srv: srv.clone(), tokens: Vec::new() };
    let mut auths = order.authorizations();
    while let Some(a) = auths.next().await {
        let mut a = a?;
        match a.status {
            AuthorizationStatus::Valid => continue,
            AuthorizationStatus::Pending => {}
            other => return Err(AcmeError::Other(format!("the CA says the authorization is {other:?}"))),
        }
        let mut ch = a.challenge(ChallengeType::Http01).ok_or_else(|| AcmeError::Other("the CA offers no HTTP-01 challenge".into()))?;
        let answer = ch.key_authorization();
        served.add(&ch.token, answer.as_str());
        ch.set_ready().await?;
    }
    let poll = RetryPolicy::new().initial_delay(Duration::from_secs(1)).backoff(1.5).timeout(Duration::from_secs(120));
    let status = order.poll_ready(&poll).await?;
    drop(served);
    if status != OrderStatus::Ready {
        return Err(AcmeError::Other(format!("the CA didn't accept the challenge (order is {status:?})")));
    }
    let key = order.finalize().await?;
    let chain = order.poll_certificate(&poll).await?;
    Ok((chain, key))
}

// ------------------------------------------------------------------------------ the loop

#[derive(Debug, Default)]
struct NameState {
    /// ms; 0 means now.
    due: i64,
    failures: u32,
}

async fn manage(srv: std::sync::Weak<Server>) {
    let (mut shutdown, wake) = match srv.upgrade() {
        Some(s) => (s.shutdown_signal(), s.ext::<Wake>()),
        None => return,
    };
    let mut names: HashMap<String, NameState> = HashMap::new();
    let mut account: Option<(String, Account)> = None;
    loop {
        if let Some(s) = srv.upgrade() {
            pass(&s, &mut names, &mut account).await;
        } else {
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(TICK) => {}
            _ = wake.0.notified() => {}
            _ = shutdown.changed() => return,
        }
    }
}

/// Looks at every name once, ordering what's due.
async fn pass(srv: &Arc<Server>, names: &mut HashMap<String, NameState>, account: &mut Option<(String, Account)>) {
    let cfg = srv.config();
    if !cfg.acme.enabled {
        return;
    }
    let wanted = srv.certs.domains();
    names.retain(|n, _| wanted.contains(n));
    for name in wanted {
        if name.starts_with("*.") || name.parse::<std::net::IpAddr>().is_ok() {
            continue;
        }
        let state = names.entry(name.clone()).or_default();
        let now = quark_core::time::now_ms();
        if state.due > now {
            continue;
        }
        let dir = folder(&cfg.tls.cert_dir, &name);
        let ours = {
            let d = dir.clone();
            tokio::task::spawn_blocking(move || read_issued(&d)).await.ok().flatten()
        };
        let elsewhere = srv.certs.expiry_elsewhere(&name, &dir);
        let jitter = rand::random::<u32>() as i64 % DAY_MS;
        match plan(ours.as_ref(), elsewhere, &cfg.acme.directory, now, cfg.acme.renew_days, jitter) {
            Plan::Wait(until) => state.due = until,
            Plan::Order => match order_one(srv, &cfg.acme, account, &name, &dir).await {
                Ok((not_before, not_after)) => {
                    tracing::info!(%name, expires = not_after / 1000, "got a certificate from the ACME CA");
                    state.failures = 0;
                    state.due = renew_at(not_before, not_after, cfg.acme.renew_days, jitter).max(now + MIN_LIFE_MS);
                }
                Err(e) => {
                    state.failures += 1;
                    let wait = retry_after(state.failures);
                    tracing::warn!(%name, error = %e, retry_in_min = wait.as_secs() / 60,
                        "couldn't get a certificate; check that DNS for the name points here and port 80 reaches Quark");
                    state.due = now + i64::try_from(wait.as_millis()).unwrap_or(i64::MAX);
                    // A broken account (revoked, or made against another directory) is made again next time.
                    if matches!(e, AcmeError::Acme(instant_acme::Error::Api(ref p)) if p.r#type.as_deref().is_some_and(|t| t.ends_with(":accountDoesNotExist") || t.ends_with(":unauthorized")))
                    {
                        *account = None;
                    }
                }
            },
        }
    }
}

/// Gets and stores a certificate for `name`; returns its validity (ms).
async fn order_one(
    srv: &Arc<Server>,
    cfg: &AcmeSection,
    account: &mut Option<(String, Account)>,
    name: &str,
    dir: &Path,
) -> Result<(i64, i64), AcmeError> {
    let acct = match account {
        Some((d, a)) if *d == cfg.directory => a.clone(),
        _ => {
            let a = load_account(cfg, &srv.config().server.data_dir).await?;
            *account = Some((cfg.directory.clone(), a.clone()));
            a
        }
    };
    let (chain, key) = tokio::time::timeout(ISSUE_TIMEOUT, issue(srv, &acct, name))
        .await
        .map_err(|_| AcmeError::Other("the CA took too long".into()))??;
    let valid = validity(chain.as_bytes()).ok_or_else(|| AcmeError::Other("the CA sent no readable certificate".into()))?;
    let (d, directory, certs) = (dir.to_path_buf(), cfg.directory.clone(), srv.certs.clone());
    tokio::task::spawn_blocking(move || -> Result<(), AcmeError> {
        store(&d, &chain, &key, &directory)?;
        certs.reload().map_err(|e| AcmeError::Other(e.to_string()))?;
        Ok(())
    })
    .await
    .map_err(|e| AcmeError::Other(e.to_string()))??;
    Ok(valid)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;
    const LE: &str = "https://acme-v02.api.letsencrypt.org/directory";

    /// A 90-day certificate with `days_left`.
    fn ours(days_left: i64) -> Issued {
        Issued { directory: LE.into(), not_before: NOW - (90 - days_left) * DAY_MS, not_after: NOW + days_left * DAY_MS }
    }

    #[test]
    fn a_name_without_a_certificate_is_ordered() {
        assert_eq!(plan(None, None, LE, NOW, 30, 0), Plan::Order);
    }

    #[test]
    fn a_fresh_certificate_waits_until_its_renewal_window_less_the_jitter() {
        let p = plan(Some(&ours(89)), None, LE, NOW, 30, 3_600_000);
        assert_eq!(p, Plan::Wait(NOW + 59 * DAY_MS - 3_600_000));
    }

    #[test]
    fn inside_the_window_or_expired_it_is_ordered_again() {
        assert_eq!(plan(Some(&ours(29)), None, LE, NOW, 30, 0), Plan::Order);
        assert_eq!(plan(Some(&ours(-3)), None, LE, NOW, 30, 0), Plan::Order);
        assert_eq!(plan(Some(&ours(30)), None, LE, NOW, 30, 1), Plan::Order, "the jitter only ever brings renewal forward");
    }

    #[test]
    fn a_certificate_from_another_directory_is_replaced() {
        let staging = Issued { directory: "https://acme-staging-v02.api.letsencrypt.org/directory".into(), ..ours(80) };
        assert_eq!(plan(Some(&staging), None, LE, NOW, 30, 0), Plan::Order);
    }

    #[test]
    fn a_valid_certificate_from_elsewhere_is_left_alone_and_looked_at_daily() {
        assert_eq!(plan(None, Some(NOW + 60 * DAY_MS), LE, NOW, 30, 0), Plan::Wait(NOW + DAY_MS));
        assert_eq!(plan(None, Some(NOW + 30 * DAY_MS + 1000), LE, NOW, 30, 0), Plan::Wait(NOW + 1000), "no later than its own window");
        assert_eq!(plan(None, Some(NOW + 20 * DAY_MS), LE, NOW, 30, 0), Plan::Order, "one about to expire isn't trusted to be renewed");
        assert_eq!(
            plan(Some(&ours(85)), Some(NOW + 60 * DAY_MS), LE, NOW, 30, 0),
            Plan::Wait(NOW + 55 * DAY_MS),
            "ours lasts longer, so ours is what counts"
        );
    }

    #[test]
    fn retries_back_off_from_ten_minutes_to_six_hours() {
        let mins: Vec<u64> = (1..=8).map(|n| retry_after(n).as_secs() / 60).collect();
        assert_eq!(mins, vec![10, 20, 40, 80, 160, 320, 360, 360]);
        assert_eq!(retry_after(0), FIRST_RETRY);
        assert_eq!(retry_after(u32::MAX), LONGEST_RETRY);
    }

    #[test]
    fn renewal_jitter_stays_inside_one_day() {
        let start = NOW - 90 * DAY_MS;
        assert_eq!(renew_at(start, NOW, 30, -5), NOW - 30 * DAY_MS);
        assert_eq!(renew_at(start, NOW, 30, 10 * DAY_MS), NOW - 31 * DAY_MS + 1);
    }

    #[test]
    fn short_lived_certificates_renew_with_a_third_of_their_life_left() {
        // Let's Encrypt's six-day certificates: renewed after four days, not every pass.
        let start = NOW - 6 * DAY_MS;
        assert_eq!(renew_at(start, NOW, 30, 0), NOW - 2 * DAY_MS);
        assert_eq!(renew_at(start, NOW, 30, DAY_MS), NOW - 2 * DAY_MS - 2 * DAY_MS / 10, "the jitter shrinks with the window");
        let six_days = Issued { directory: LE.into(), not_before: NOW - DAY_MS, not_after: NOW + 5 * DAY_MS };
        assert_eq!(plan(Some(&six_days), None, LE, NOW, 30, 0), Plan::Wait(NOW + 3 * DAY_MS));
        // 45-day certificates (Let's Encrypt's default from 2028) renew with 15 days left.
        assert_eq!(renew_at(NOW - 45 * DAY_MS, NOW, 30, 0), NOW - 15 * DAY_MS);
    }

    fn cert_pem(name: &str) -> (String, String) {
        let mut p = rcgen::CertificateParams::new(vec![name.to_string()]).unwrap();
        p.not_after = rcgen::date_time_ymd(2030, 1, 1);
        p.not_before = rcgen::date_time_ymd(2020, 1, 1);
        let key = rcgen::KeyPair::generate().unwrap();
        (p.self_signed(&key).unwrap().pem(), key.serialize_pem())
    }

    #[test]
    fn stored_certificates_read_back_with_their_directory_and_private_key_mode() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let dir = folder(d.path(), "chat.example.com");
        assert_eq!(read_issued(&dir), None);
        let (crt, key) = cert_pem("chat.example.com");
        store(&dir, &crt, &key, LE).unwrap();
        let got = read_issued(&dir).unwrap();
        assert_eq!(got, Issued { directory: LE.into(), not_before: 1_577_836_800_000, not_after: 1_893_456_000_000 });
        assert_eq!(std::fs::metadata(dir.join("privkey.pem")).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!dir.join(".privkey.pem.tmp").exists());

        // Storing again replaces both files.
        let (crt2, key2) = cert_pem("chat.example.com");
        store(&dir, &crt2, &key2, "https://ca.example/dir").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("privkey.pem")).unwrap(), key2);
        assert_eq!(read_issued(&dir).unwrap().directory, "https://ca.example/dir");
    }

    #[test]
    fn the_certificate_store_picks_stored_certificates_up_and_tells_them_from_others() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let certs = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let store_ = crate::tls::CertStore::new(certs.path(), data.path(), true);
        store_.set_domains(vec!["chat.example.com".into()]).unwrap();
        assert!(store_.info("chat.example.com").unwrap().self_signed);
        let dir = folder(certs.path(), "chat.example.com");
        let (crt, key) = cert_pem("chat.example.com");
        store(&dir, &crt, &key, LE).unwrap();
        store_.reload().unwrap();
        assert!(!store_.info("chat.example.com").unwrap().self_signed);
        assert_eq!(store_.expiry_elsewhere("chat.example.com", &dir), None, "ours doesn't count as someone else's");
        assert_eq!(store_.expiry_elsewhere("chat.example.com", certs.path().join("other").as_path()), Some(1_893_456_000_000));
    }

    #[tokio::test]
    async fn challenge_answers_are_served_while_held_and_withdrawn_after() {
        let d = tempfile::tempdir().unwrap();
        let srv = crate::run::test_server(d.path(), "");
        {
            let mut s = Served { srv: srv.clone(), tokens: Vec::new() };
            s.add("tok-1", "tok-1.thumb");
            assert_eq!(challenge_answer(&srv, "tok-1").as_deref(), Some("tok-1.thumb"));
            assert_eq!(challenge_answer(&srv, "tok-2"), None);
        }
        assert_eq!(challenge_answer(&srv, "tok-1"), None);
    }
}
