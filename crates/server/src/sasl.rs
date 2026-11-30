//! Server side of SASL: PLAIN (RFC 4616), SCRAM-SHA-1/256/512 with and without channel binding
//! (RFC 5802, RFC 7677, RFC 9266), and FAST tokens (XEP-0484). Transport independent: the
//! stream code feeds it the client's messages and sends back what it returns.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rand::Rng;
use subtle::ConstantTimeEq;

use crate::accounts::{Accounts, ScramCredentials, ScramHash, ITERATIONS};

/// Channel binding data for this connection.
#[derive(Debug, Clone, Default)]
pub struct ChannelBindings {
    /// RFC 9266 `tls-exporter` (TLS 1.3).
    pub exporter: Option<Vec<u8>>,
    /// RFC 5929 `tls-server-end-point`: hash of our certificate.
    pub server_end_point: Option<Vec<u8>>,
}

impl ChannelBindings {
    pub fn get(&self, kind: &str) -> Option<&[u8]> {
        match kind {
            "tls-exporter" => self.exporter.as_deref(),
            "tls-server-end-point" => self.server_end_point.as_deref(),
            _ => None,
        }
    }
    pub fn kinds(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.exporter.is_some() {
            v.push("tls-exporter");
        }
        if self.server_end_point.is_some() {
            v.push("tls-server-end-point");
        }
        v
    }
    pub fn any(&self) -> bool {
        self.exporter.is_some() || self.server_end_point.is_some()
    }
}

/// RFC 6120 §6.5 failure conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Aborted,
    AccountDisabled,
    CredentialsExpired,
    EncryptionRequired,
    IncorrectEncoding,
    InvalidAuthzid,
    InvalidMechanism,
    MalformedRequest,
    MechanismTooWeak,
    NotAuthorized,
    TemporaryAuthFailure,
}

impl Failure {
    pub fn as_str(self) -> &'static str {
        match self {
            Failure::Aborted => "aborted",
            Failure::AccountDisabled => "account-disabled",
            Failure::CredentialsExpired => "credentials-expired",
            Failure::EncryptionRequired => "encryption-required",
            Failure::IncorrectEncoding => "incorrect-encoding",
            Failure::InvalidAuthzid => "invalid-authzid",
            Failure::InvalidMechanism => "invalid-mechanism",
            Failure::MalformedRequest => "malformed-request",
            Failure::MechanismTooWeak => "mechanism-too-weak",
            Failure::NotAuthorized => "not-authorized",
            Failure::TemporaryAuthFailure => "temporary-auth-failure",
        }
    }
}

#[derive(Debug)]
pub enum Step {
    Challenge(Vec<u8>),
    /// Signed in as `user` (the localpart). `data` is the server's final message, if any.
    Success {
        user: String,
        data: Option<Vec<u8>>,
        /// The FAST token that signed in, if one did (for `invalidate`).
        token: Option<Vec<u8>>,
    },
    Failure(Failure, Option<&'static str>),
    /// Refused before any secret was checked (a channel binding we can't do): the client may
    /// try another mechanism, and it isn't a guess at a password.
    Refused(Failure),
}

/// A FAST token secret that is still valid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub secret: Vec<u8>,
    /// The newest token of its device (not yet known to have reached it, or in use).
    pub newest: bool,
}

/// Something that can check FAST tokens (XEP-0484); implemented by the FAST store.
#[async_trait::async_trait]
pub trait TokenCheck: Send + Sync {
    /// Valid tokens of `user` for this mechanism, newest first: per device the newest, and the
    /// one in use while a rotation is in flight.
    async fn tokens(&self, host: &str, user: &str, mechanism: &str) -> Vec<Token>;
    /// A newest token was used to sign in: earlier ones of that device stop working.
    async fn used(&self, host: &str, user: &str, secret: &[u8]);
}

pub struct Context<'a> {
    pub host: &'a str,
    pub accounts: &'a Accounts,
    pub cb: &'a ChannelBindings,
    pub secure: bool,
    /// Whether `-PLUS` mechanisms were offered (a `y` gs2 flag is then a downgrade).
    pub plus_offered: bool,
    pub tokens: Option<&'a dyn TokenCheck>,
}

/// Mechanisms to offer, strongest first. -PLUS only on TLS 1.3: on older TLS, clients default
/// to tls-unique (RFC 5929), which we can't do, and our downgrade check would then refuse their
/// fallback too. Those that know XEP-0440 can still bind with tls-server-end-point.
pub fn mechanisms(cb: &ChannelBindings, secure: bool) -> Vec<&'static str> {
    let mut m = Vec::new();
    if cb.exporter.is_some() {
        m.extend(["SCRAM-SHA-512-PLUS", "SCRAM-SHA-256-PLUS", "SCRAM-SHA-1-PLUS"]);
    }
    m.extend(["SCRAM-SHA-512", "SCRAM-SHA-256", "SCRAM-SHA-1"]);
    if secure {
        m.push("PLAIN");
    }
    m
}

/// FAST mechanisms (XEP-0484 §2), strongest first. EXPR binds to `tls-exporter` and ENDP to
/// `tls-server-end-point`, so each is only offered where that binding exists.
pub const FAST_MECHANISMS: [&str; 3] = ["HT-SHA-256-EXPR", "HT-SHA-256-ENDP", "HT-SHA-256-NONE"];

/// The username a mechanism's initial response signs in as (the localpart, prepared as the
/// mechanism itself does), for counting failed sign-ins per name. None when it doesn't parse.
pub fn username(mechanism: &str, initial: &[u8], host: &str) -> Option<String> {
    let mut fields = initial.split(|b| *b == 0);
    let field = match mechanism {
        "PLAIN" => Some(fields.nth(1)),
        // FAST: username "\0" HMAC.
        m if m.starts_with("HT-") => Some(fields.next()),
        _ => None,
    };
    if let Some(f) = field {
        return localpart(std::str::from_utf8(f?).ok()?, host);
    }
    // SCRAM, read exactly as `scram_first` reads it, so the name counted is the name checked.
    let first = ClientFirst::parse(std::str::from_utf8(initial).ok()?).ok()?;
    localpart(&crate::accounts::saslprep(&first.user), host)
}

/// A SCRAM client-first message (RFC 5802 §7), split up. The one parser for it: both the sign-in
/// itself and the per-user failure count read the username from here.
struct ClientFirst<'a> {
    flag: &'a str,
    authz: &'a str,
    bare: &'a str,
    /// The `n=` value with `=2C` and `=3D` decoded, not yet prepared.
    user: String,
    cnonce: &'a str,
}

impl<'a> ClientFirst<'a> {
    fn parse(msg: &'a str) -> Result<Self, Failure> {
        // gs2-header: flag "," [authzid] ","
        let mut it = msg.splitn(3, ',');
        let (Some(flag), Some(authz), Some(bare)) = (it.next(), it.next(), it.next()) else {
            return Err(Failure::MalformedRequest);
        };
        let mut user = None;
        let mut cnonce = None;
        for part in bare.split(',') {
            if let Some(v) = part.strip_prefix("n=") {
                // RFC 5802 has exactly one username. Two would let a caller be counted under
                // one name and checked against another.
                if user.replace(v.replace("=2C", ",").replace("=3D", "=")).is_some() {
                    return Err(Failure::MalformedRequest);
                }
            } else if let Some(v) = part.strip_prefix("r=") {
                if cnonce.replace(v).is_some() {
                    return Err(Failure::MalformedRequest);
                }
            } else if part.starts_with("m=") {
                return Err(Failure::MalformedRequest);
            }
        }
        let (Some(user), Some(cnonce)) = (user, cnonce) else {
            return Err(Failure::MalformedRequest);
        };
        if cnonce.is_empty() {
            return Err(Failure::MalformedRequest);
        }
        Ok(ClientFirst { flag, authz, bare, user, cnonce })
    }
}

#[expect(clippy::large_enum_variant, reason = "one short-lived value per sign-in in progress")]
enum State {
    Scram {
        hash: ScramHash,
        client_first_bare: String,
        gs2: String,
        cb_kind: Option<String>,
        server_first: String,
        nonce: String,
        user: String,
        cred: ScramCredentials,
        known: bool,
        enabled: bool,
    },
    /// The client named a mechanism without an initial response; we sent an empty challenge.
    AwaitInitial(String),
    Done,
}

pub struct Sasl {
    state: State,
}

impl Sasl {
    /// Starts `mechanism` with the client's initial response. Without one (RFC 6120 §6.4.2),
    /// answers with an empty challenge and takes the next response as the initial one.
    pub async fn start(ctx: &Context<'_>, mechanism: &str, initial: Option<&[u8]>) -> (Option<Sasl>, Step) {
        let Some(initial) = initial else {
            let known = mechanism == "PLAIN" || mechanism.starts_with("HT-SHA-256-") || mechanism.starts_with("SCRAM-SHA-");
            if !known {
                return (None, Step::Failure(Failure::InvalidMechanism, None));
            }
            return (Some(Sasl { state: State::AwaitInitial(mechanism.to_string()) }), Step::Challenge(Vec::new()));
        };
        match mechanism {
            "PLAIN" if ctx.secure => (None, plain(ctx, initial).await),
            "PLAIN" => (None, Step::Failure(Failure::EncryptionRequired, None)),
            m if m.starts_with("HT-SHA-256-") => (None, fast(ctx, m, initial).await),
            m => {
                let (name, plus) = match m.strip_suffix("-PLUS") {
                    Some(n) => (n, true),
                    None => (m, false),
                };
                let hash = match name {
                    "SCRAM-SHA-1" => ScramHash::Sha1,
                    "SCRAM-SHA-256" => ScramHash::Sha256,
                    "SCRAM-SHA-512" => ScramHash::Sha512,
                    _ => return (None, Step::Failure(Failure::InvalidMechanism, None)),
                };
                if plus && !ctx.cb.any() {
                    return (None, Step::Refused(Failure::InvalidMechanism));
                }
                // RFC 5802 §6: a channel binding type we can't do (or none, on -PLUS) fails, but
                // it's negotiation: the client goes on to another mechanism.
                let cb_type = initial.strip_prefix(b"p=").and_then(|r| r.split(|b| *b == b',').next());
                if plus && cb_type.is_none_or(|k| std::str::from_utf8(k).map_or(true, |k| ctx.cb.get(k).is_none())) {
                    return (None, Step::Refused(Failure::NotAuthorized));
                }
                match scram_first(ctx, hash, plus, initial).await {
                    Ok((state, challenge)) => (Some(Sasl { state }), Step::Challenge(challenge)),
                    Err(f) => (None, Step::Failure(f, None)),
                }
            }
        }
    }

    /// The mechanism, while the next response is the initial one (after an empty challenge).
    pub fn awaiting_initial(&self) -> Option<&str> {
        match &self.state {
            State::AwaitInitial(m) => Some(m),
            _ => None,
        }
    }

    pub async fn step(&mut self, ctx: &Context<'_>, response: &[u8]) -> Step {
        match std::mem::replace(&mut self.state, State::Done) {
            State::AwaitInitial(m) => {
                let (next, step) = Box::pin(Self::start(ctx, &m, Some(response))).await;
                if let Some(next) = next {
                    *self = next;
                }
                step
            }
            State::Scram { hash, client_first_bare, gs2, cb_kind, server_first, nonce, user, cred, known, enabled } => {
                let Ok(msg) = std::str::from_utf8(response) else {
                    return Step::Failure(Failure::MalformedRequest, None);
                };
                let Some((without_proof, proof)) = msg.rsplit_once(",p=") else {
                    return Step::Failure(Failure::MalformedRequest, None);
                };
                let mut c = None;
                let mut r = None;
                for part in without_proof.split(',') {
                    if let Some(v) = part.strip_prefix("c=") {
                        c = Some(v);
                    } else if let Some(v) = part.strip_prefix("r=") {
                        r = Some(v);
                    }
                }
                let (Some(c), Some(r)) = (c, r) else {
                    return Step::Failure(Failure::MalformedRequest, None);
                };
                if r != nonce {
                    return Step::Failure(Failure::NotAuthorized, None);
                }
                // The client must echo the gs2 header plus our channel binding data.
                let mut expect = gs2.into_bytes();
                if let Some(kind) = &cb_kind {
                    match ctx.cb.get(kind) {
                        Some(d) => expect.extend_from_slice(d),
                        None => return Step::Failure(Failure::NotAuthorized, None),
                    }
                }
                let Ok(got) = B64.decode(c) else {
                    return Step::Failure(Failure::IncorrectEncoding, None);
                };
                if !bool::from(got.ct_eq(&expect)) {
                    return Step::Failure(Failure::NotAuthorized, Some("Channel binding didn't match."));
                }
                let Ok(proof) = B64.decode(proof) else {
                    return Step::Failure(Failure::IncorrectEncoding, None);
                };
                let auth_message = format!("{client_first_bare},{server_first},{without_proof}");
                let client_sig = hash.hmac(&cred.stored_key, auth_message.as_bytes());
                if proof.len() != client_sig.len() {
                    return Step::Failure(Failure::NotAuthorized, None);
                }
                let client_key: Vec<u8> = proof.iter().zip(&client_sig).map(|(a, b)| a ^ b).collect();
                let ok = bool::from(hash.hash(&client_key).ct_eq(&cred.stored_key));
                if !ok || !known {
                    return Step::Failure(Failure::NotAuthorized, None);
                }
                if !enabled {
                    return Step::Failure(Failure::AccountDisabled, None);
                }
                let server_sig = hash.hmac(&cred.server_key, auth_message.as_bytes());
                Step::Success { user, data: Some(format!("v={}", B64.encode(server_sig)).into_bytes()), token: None }
            }
            State::Done => Step::Failure(Failure::MalformedRequest, None),
        }
    }
}

async fn plain(ctx: &Context<'_>, initial: &[u8]) -> Step {
    let mut parts = initial.split(|b| *b == 0);
    let (Some(authzid), Some(authcid), Some(pass), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Step::Failure(Failure::MalformedRequest, None);
    };
    let (Ok(authzid), Ok(authcid), Ok(pass)) = (std::str::from_utf8(authzid), std::str::from_utf8(authcid), std::str::from_utf8(pass))
    else {
        return Step::Failure(Failure::IncorrectEncoding, None);
    };
    let Some(user) = localpart(authcid, ctx.host) else {
        return Step::Failure(Failure::NotAuthorized, None);
    };
    if !authzid.is_empty() && localpart(authzid, ctx.host).as_deref() != Some(user.as_str()) {
        return Step::Failure(Failure::InvalidAuthzid, None);
    }
    // The password first: saying "disabled" to anyone would tell them the account exists (and
    // is disabled) without knowing its password. SCRAM checks the proof first the same way.
    // An unknown name is hashed too, so the answer takes as long as for a wrong password.
    match ctx.accounts.check_sign_in(ctx.host, &user, pass).await {
        Ok(Some(true)) => Step::Success { user, data: None, token: None },
        Ok(Some(false)) => Step::Failure(Failure::AccountDisabled, None),
        Ok(None) => Step::Failure(Failure::NotAuthorized, None),
        Err(_) => Step::Failure(Failure::TemporaryAuthFailure, None),
    }
}

/// FAST (XEP-0484): `username \0 HMAC(token, "Initiator" || cb-data)`.
async fn fast(ctx: &Context<'_>, mechanism: &str, initial: &[u8]) -> Step {
    let Some(tokens) = ctx.tokens else {
        return Step::Failure(Failure::InvalidMechanism, None);
    };
    let Some(i) = initial.iter().position(|b| *b == 0) else {
        return Step::Failure(Failure::MalformedRequest, None);
    };
    let Ok(name) = std::str::from_utf8(&initial[..i]) else {
        return Step::Failure(Failure::IncorrectEncoding, None);
    };
    let Some(user) = localpart(name, ctx.host) else {
        return Step::Failure(Failure::NotAuthorized, None);
    };
    let cb: &[u8] = match mechanism {
        "HT-SHA-256-NONE" => &[],
        "HT-SHA-256-ENDP" => match ctx.cb.server_end_point.as_deref() {
            Some(d) => d,
            None => return Step::Failure(Failure::InvalidMechanism, None),
        },
        "HT-SHA-256-EXPR" => match ctx.cb.exporter.as_deref() {
            Some(d) => d,
            None => return Step::Failure(Failure::InvalidMechanism, None),
        },
        _ => return Step::Failure(Failure::InvalidMechanism, None),
    };
    let given = &initial[i + 1..];
    let mut msg = b"Initiator".to_vec();
    msg.extend_from_slice(cb);
    for token in tokens.tokens(ctx.host, &user, mechanism).await {
        let expect = ScramHash::Sha256.hmac(&token.secret, &msg);
        if bool::from(expect.ct_eq(given)) {
            if token.newest {
                tokens.used(ctx.host, &user, &token.secret).await;
            }
            let mut resp = b"Responder".to_vec();
            resp.extend_from_slice(cb);
            return Step::Success { user, data: Some(ScramHash::Sha256.hmac(&token.secret, &resp)), token: Some(token.secret) };
        }
    }
    // XEP-0484 §4.2: a token we don't (or no longer) trust; the client falls back to its password.
    Step::Failure(Failure::CredentialsExpired, None)
}

/// The localpart of an authcid: a bare username, or `user@host` for this host.
fn localpart(s: &str, host: &str) -> Option<String> {
    let j = match s.split_once('@') {
        Some((u, h)) => quark_core::Jid::from_parts(Some(u), h, None).ok().filter(|j| j.domain() == host)?,
        None => quark_core::Jid::from_parts(Some(s), host, None).ok()?,
    };
    j.node().map(str::to_string)
}

async fn scram_first(ctx: &Context<'_>, hash: ScramHash, plus: bool, initial: &[u8]) -> Result<(State, Vec<u8>), Failure> {
    let msg = std::str::from_utf8(initial).map_err(|_| Failure::IncorrectEncoding)?;
    let ClientFirst { flag, authz, bare, user: raw_user, cnonce } = ClientFirst::parse(msg)?;
    let cb_kind = match flag {
        "n" if !plus => None,
        // The client could bind but thinks we can't: someone stripped -PLUS from our list.
        "y" if !plus && ctx.plus_offered => return Err(Failure::NotAuthorized),
        "y" if !plus => None,
        f if plus => Some(f.strip_prefix("p=").filter(|k| ctx.cb.get(k).is_some()).ok_or(Failure::NotAuthorized)?.to_string()),
        _ => return Err(Failure::MalformedRequest),
    };
    let gs2 = format!("{flag},{authz},");
    let user = localpart(&crate::accounts::saslprep(&raw_user), ctx.host).ok_or(Failure::NotAuthorized)?;
    if let Some(a) = authz.strip_prefix("a=") {
        if localpart(a, ctx.host).as_deref() != Some(user.as_str()) {
            return Err(Failure::InvalidAuthzid);
        }
    }
    let (cred, known, enabled) = match ctx.accounts.scram(ctx.host, &user, hash).await {
        Ok(Some((Some(c), en))) => (c, true, en),
        // An imported account without keys for this hash. Its proof can't be checked, so it
        // fails like an unknown name: answering anything else (`credentials-expired`) would
        // tell anyone which names exist, whatever password they sent. The log tells admins.
        Ok(Some((None, _))) => {
            tracing::info!(
                host = ctx.host,
                %user,
                mechanism = hash.mechanism(),
                "refused a sign-in with a SCRAM hash this imported account has no keys for; one sign-in with its password (the dashboard, or PLAIN) adds them"
            );
            (decoy(hash, ctx.host, &user), false, true)
        }
        Ok(None) => (decoy(hash, ctx.host, &user), false, true),
        Err(_) => return Err(Failure::TemporaryAuthFailure),
    };
    let mut sn = [0u8; 18];
    rand::rng().fill_bytes(&mut sn);
    let nonce = format!("{cnonce}{}", B64.encode(sn));
    let server_first = format!("r={nonce},s={},i={}", B64.encode(&cred.salt), cred.iterations);
    let out = server_first.clone().into_bytes();
    Ok((State::Scram { hash, client_first_bare: bare.to_string(), gs2, cb_kind, server_first, nonce, user, cred, known, enabled }, out))
}

/// Made-up but stable credentials for an unknown user, so a sign-in attempt doesn't reveal which
/// usernames exist.
fn decoy(hash: ScramHash, host: &str, user: &str) -> ScramCredentials {
    let seed = decoy_key();
    let salt = ScramHash::Sha256.hmac(seed, format!("{host}\0{user}").as_bytes())[..16].to_vec();
    let mut stored = vec![0u8; hash.hash(b"").len()];
    rand::rng().fill_bytes(&mut stored);
    ScramCredentials { salt, iterations: ITERATIONS, stored_key: stored.clone(), server_key: stored }
}

fn decoy_key() -> &'static [u8] {
    static KEY: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    KEY.get_or_init(|| {
        let mut k = [0u8; 32];
        rand::rng().fill_bytes(&mut k);
        k
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::Role;
    use crate::db::Db;

    async fn accounts() -> Accounts {
        let db = Db::memory().unwrap();
        db.migrate(&[&crate::accounts::MIGRATION]).unwrap();
        let a = Accounts::new(db);
        a.create("a.test", "user", "pencil-pencil", Role::Member).await.unwrap();
        a
    }

    fn ctx<'a>(a: &'a Accounts, cb: &'a ChannelBindings) -> Context<'a> {
        Context { host: "a.test", accounts: a, cb, secure: true, plus_offered: cb.any(), tokens: None }
    }

    /// A minimal SCRAM client, to drive the server through a full exchange.
    fn client_final(hash: ScramHash, password: &str, client_first_bare: &str, server_first: &str, gs2_cb: &[u8]) -> (String, Vec<u8>) {
        let mut salt = None;
        let mut iters = 0;
        let mut nonce = "";
        for p in server_first.split(',') {
            if let Some(v) = p.strip_prefix("s=") {
                salt = Some(B64.decode(v).unwrap());
            } else if let Some(v) = p.strip_prefix("i=") {
                iters = v.parse().unwrap();
            } else if let Some(v) = p.strip_prefix("r=") {
                nonce = v;
            }
        }
        let salted = hash.salted_password(password.as_bytes(), &salt.unwrap(), iters);
        let client_key = hash.hmac(&salted, b"Client Key");
        let stored = hash.hash(&client_key);
        let without = format!("c={},r={nonce}", B64.encode(gs2_cb));
        let auth = format!("{client_first_bare},{server_first},{without}");
        let sig = hash.hmac(&stored, auth.as_bytes());
        let proof: Vec<u8> = client_key.iter().zip(&sig).map(|(a, b)| a ^ b).collect();
        let server_key = hash.hmac(&salted, b"Server Key");
        (format!("{without},p={}", B64.encode(proof)), hash.hmac(&server_key, auth.as_bytes()))
    }

    #[tokio::test]
    async fn scram_sha256_succeeds_and_proves_server() {
        let a = accounts().await;
        let cb = ChannelBindings::default();
        let c = ctx(&a, &cb);
        let bare = "n=user,r=abcdef";
        let (s, step) = Sasl::start(&c, "SCRAM-SHA-256", Some(format!("n,,{bare}").as_bytes())).await;
        let Step::Challenge(sf) = step else { panic!("{step:?}") };
        let sf = String::from_utf8(sf).unwrap();
        let (fin, server_sig) = client_final(ScramHash::Sha256, "pencil-pencil", bare, &sf, b"n,,");
        match s.unwrap().step(&c, fin.as_bytes()).await {
            Step::Success { user, data, .. } => {
                assert_eq!(user, "user");
                assert_eq!(data.unwrap(), format!("v={}", B64.encode(server_sig)).into_bytes());
            }
            s => panic!("{s:?}"),
        }
    }

    #[tokio::test]
    async fn scram_wrong_password_fails() {
        let a = accounts().await;
        let cb = ChannelBindings::default();
        let c = ctx(&a, &cb);
        let bare = "n=user,r=abcdef";
        let (s, Step::Challenge(sf)) = Sasl::start(&c, "SCRAM-SHA-1", Some(format!("n,,{bare}").as_bytes())).await else { panic!() };
        let (fin, _) = client_final(ScramHash::Sha1, "wrong", bare, &String::from_utf8(sf).unwrap(), b"n,,");
        assert!(matches!(s.unwrap().step(&c, fin.as_bytes()).await, Step::Failure(Failure::NotAuthorized, _)));
    }

    #[tokio::test]
    async fn scram_plus_checks_binding() {
        let a = accounts().await;
        let cb = ChannelBindings { exporter: Some(vec![7; 32]), server_end_point: None };
        let c = ctx(&a, &cb);
        let bare = "n=user,r=xyz";
        let (s, Step::Challenge(sf)) = Sasl::start(&c, "SCRAM-SHA-256-PLUS", Some(format!("p=tls-exporter,,{bare}").as_bytes())).await
        else {
            panic!()
        };
        let sf = String::from_utf8(sf).unwrap();
        let mut good = b"p=tls-exporter,,".to_vec();
        good.extend_from_slice(&[7; 32]);
        let (fin, _) = client_final(ScramHash::Sha256, "pencil-pencil", bare, &sf, &good);
        assert!(matches!(s.unwrap().step(&c, fin.as_bytes()).await, Step::Success { .. }));
    }

    #[tokio::test]
    async fn downgrade_is_detected() {
        let a = accounts().await;
        let cb = ChannelBindings { exporter: Some(vec![1; 32]), server_end_point: None };
        let c = ctx(&a, &cb);
        let (_, step) = Sasl::start(&c, "SCRAM-SHA-256", Some(b"y,,n=user,r=abc")).await;
        assert!(matches!(step, Step::Failure(Failure::NotAuthorized, _)));
    }

    #[tokio::test]
    async fn unknown_user_gets_a_challenge_then_fails() {
        let a = accounts().await;
        let cb = ChannelBindings::default();
        let c = ctx(&a, &cb);
        let bare = "n=nobody,r=abc";
        let (s, Step::Challenge(sf)) = Sasl::start(&c, "SCRAM-SHA-256", Some(format!("n,,{bare}").as_bytes())).await else { panic!() };
        let (fin, _) = client_final(ScramHash::Sha256, "x", bare, &String::from_utf8(sf).unwrap(), b"n,,");
        assert!(matches!(s.unwrap().step(&c, fin.as_bytes()).await, Step::Failure(Failure::NotAuthorized, _)));
    }

    #[tokio::test]
    async fn an_account_without_keys_for_the_hash_fails_like_an_unknown_one() {
        let a = accounts().await;
        let mut k = crate::accounts::keys_for("pencil-pencil");
        k.keys[2] = None;
        let facts = crate::accounts::Imported { role: Role::Member, enabled: true, created: None };
        a.create_with_keys("a.test", "kim", &k, &facts).await.unwrap();
        let cb = ChannelBindings::default();
        let c = ctx(&a, &cb);
        let bare = "n=kim,r=abc";
        let (s, Step::Challenge(sf)) = Sasl::start(&c, "SCRAM-SHA-512", Some(format!("n,,{bare}").as_bytes())).await else { panic!() };
        let (fin, _) = client_final(ScramHash::Sha512, "pencil-pencil", bare, &String::from_utf8(sf).unwrap(), b"n,,");
        assert!(matches!(s.unwrap().step(&c, fin.as_bytes()).await, Step::Failure(Failure::NotAuthorized, None)));
    }

    #[tokio::test]
    async fn a_second_username_or_nonce_is_malformed() {
        let a = accounts().await;
        let cb = ChannelBindings::default();
        let c = ctx(&a, &cb);
        for msg in ["n,,n=decoy,r=abc,n=user", "n,,n=user,r=abc,r=def", "n,,n=user,n=user,r=abc"] {
            let (s, step) = Sasl::start(&c, "SCRAM-SHA-256", Some(msg.as_bytes())).await;
            assert!(s.is_none() && matches!(step, Step::Failure(Failure::MalformedRequest, _)), "{msg}: {step:?}");
            assert_eq!(username("SCRAM-SHA-256", msg.as_bytes(), "a.test"), None, "{msg} is counted under no name");
        }
    }

    #[tokio::test]
    async fn the_name_counted_is_the_name_scram_checks() {
        let a = accounts().await;
        let cb = ChannelBindings::default();
        let c = ctx(&a, &cb);
        for msg in [
            "n,,n=user,r=abc",
            "n,,r=abc,n=User",
            "n,a=user,n=user@a.test,r=abc,x=ext",
            "n,,n=decoy,r=abc,n=user",
            "n,,n=u=2Cser,r=abc",
            "n,,r=abc",
            "n,,n=user",
        ] {
            let counted = username("SCRAM-SHA-256", msg.as_bytes(), "a.test");
            match Sasl::start(&c, "SCRAM-SHA-256", Some(msg.as_bytes())).await {
                (Some(Sasl { state: State::Scram { user, .. }, .. }), Step::Challenge(_)) => {
                    assert_eq!(counted.as_deref(), Some(user.as_str()), "{msg}");
                }
                (_, Step::Failure(Failure::MalformedRequest, _)) => assert_eq!(counted, None, "{msg}"),
                (_, step) => panic!("{msg}: {step:?}"),
            }
        }
    }

    #[test]
    fn usernames_come_out_of_initial_responses_as_each_mechanism_reads_them() {
        let u = |m: &str, i: &[u8]| username(m, i, "a.test");
        assert_eq!(u("PLAIN", b"\0Sam\0pw").as_deref(), Some("sam"));
        assert_eq!(u("PLAIN", b"sam@a.test").as_deref(), None);
        assert_eq!(u("SCRAM-SHA-256", b"n,,n=sam@a.test,r=abc").as_deref(), Some("sam"));
        assert_eq!(u("SCRAM-SHA-1-PLUS", b"p=tls-exporter,a=sam,n=s=2Cm,r=abc").as_deref(), Some("s,m"), "escaped as RFC 5802 says");
        assert_eq!(u("SCRAM-SHA-512", b"y,,r=abc").as_deref(), None);
        assert_eq!(u("HT-SHA-256-EXPR", b"sam\0\xff\x00\xfe").as_deref(), Some("sam"));
        assert_eq!(u("SCRAM-SHA-256", b"n,,n=sam@elsewhere.test,r=abc").as_deref(), None);
    }

    #[tokio::test]
    async fn missing_initial_response_gets_an_empty_challenge() {
        let a = accounts().await;
        let cb = ChannelBindings::default();
        let c = ctx(&a, &cb);
        let (s, step) = Sasl::start(&c, "PLAIN", None).await;
        assert!(matches!(step, Step::Challenge(ref d) if d.is_empty()));
        assert!(matches!(s.unwrap().step(&c, b"\0user\0pencil-pencil").await, Step::Success { .. }));
    }

    #[tokio::test]
    async fn plain_works_only_when_secure() {
        let a = accounts().await;
        let cb = ChannelBindings::default();
        let mut c = ctx(&a, &cb);
        assert!(matches!(Sasl::start(&c, "PLAIN", Some(b"\0user\0pencil-pencil")).await.1, Step::Success { .. }));
        assert!(matches!(Sasl::start(&c, "PLAIN", Some(b"\0user\0nope")).await.1, Step::Failure(Failure::NotAuthorized, _)));
        c.secure = false;
        assert!(matches!(Sasl::start(&c, "PLAIN", Some(b"\0user\0pencil-pencil")).await.1, Step::Failure(Failure::EncryptionRequired, _)));
    }

    #[tokio::test]
    async fn plain_hashes_for_unknown_accounts_too() {
        let db = Db::memory().unwrap();
        db.migrate(&[&crate::accounts::MIGRATION]).unwrap();
        // No hashing slots: anything that hashes waits forever, so an answer means it didn't.
        let a = Accounts::with_slots(db, 0);
        let cb = ChannelBindings::default();
        let c = ctx(&a, &cb);
        let wait = std::time::Duration::from_millis(300);
        let check = Sasl::start(&c, "PLAIN", Some(b"\0nobody\0guess-guess"));
        assert!(tokio::time::timeout(wait, check).await.is_err());
    }

    #[tokio::test]
    async fn plain_says_disabled_only_with_the_right_password() {
        let a = accounts().await;
        a.set_enabled("a.test", "user", false).await.unwrap();
        let cb = ChannelBindings::default();
        let c = ctx(&a, &cb);
        assert!(matches!(Sasl::start(&c, "PLAIN", Some(b"\0user\0guess")).await.1, Step::Failure(Failure::NotAuthorized, _)));
        assert!(matches!(Sasl::start(&c, "PLAIN", Some(b"\0user\0pencil-pencil")).await.1, Step::Failure(Failure::AccountDisabled, _)));
    }
}
