//! Release checks and self-updates (docs/dashboard.md).
//!
//! Quark asks GitHub for its releases every six hours or so (`[update] auto`). In a container it
//! only reports: the image is updated by whoever runs it (Gluon). A binary install with
//! `auto = "install"`, or an admin's `update.install`, downloads the release archive for this
//! platform, checks it against the release's SHA256SUMS, makes sure the new binary runs and
//! accepts the config, swaps it in with a rename (the old one stays as `quark.old`), and
//! restarts by re-executing itself in place. If the new binary then fails to start, it puts the
//! old one back and runs that.
//!
//! SHA256SUMS comes from the same release as the archive, so it proves the download is intact,
//! not who made it: someone who can publish releases on the repository can ship anything.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{AutoUpdate, UpdateChannel};
use crate::server::Server;

/// The target this binary was built for, as release archives name it.
pub const TARGET: &str = env!("QUARK_TARGET");
/// Targets releases are built for (.github/workflows/release.yml).
pub const RELEASED_TARGETS: &[&str] = &["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"];

const INTERVAL: Duration = Duration::from_secs(6 * 3600);
/// Spread over this much either way, so servers don't all ask at once.
const JITTER: Duration = Duration::from_secs(30 * 60);
const FIRST_CHECK_MIN: Duration = Duration::from_secs(2 * 60);
/// A check this recent answers `update.check` without asking GitHub again (60 requests an hour
/// per address is all GitHub allows without a token).
const FRESH: Duration = Duration::from_secs(5 * 60);

const API_TIMEOUT: Duration = Duration::from_secs(20);
const API_MAX: u64 = 4 << 20;
const SUMS_MAX: u64 = 64 << 10;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const ARCHIVE_MAX: u64 = 256 << 20;
const BINARY_MAX: u64 = 256 << 20;
const RUN_CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const NOTES_MAX: usize = 20_000;

/// How Quark was installed, which decides whether it may replace itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Binary,
    Container,
}

/// Container when the image says so (`QUARK_INSTALL=container`, set by the Dockerfile) or the
/// runtime leaves its usual marks.
pub fn detect_mode(env: impl Fn(&str) -> Option<String>, exists: impl Fn(&Path) -> bool) -> Mode {
    match env("QUARK_INSTALL").as_deref().map(str::trim) {
        Some("container") => return Mode::Container,
        Some("binary") => return Mode::Binary,
        _ => {}
    }
    if exists(Path::new("/.dockerenv")) || exists(Path::new("/run/.containerenv")) || env("container").is_some_and(|c| !c.is_empty()) {
        Mode::Container
    } else {
        Mode::Binary
    }
}

pub fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| detect_mode(|k| std::env::var(k).ok(), Path::exists))
}

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("Couldn't reach GitHub to check for updates: {0}")]
    Network(String),
    #[error("{0}")]
    Refused(String),
    #[error("The update failed: {0}")]
    Failed(String),
}

fn failed(e: impl std::fmt::Display) -> UpdateError {
    UpdateError::Failed(e.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub version: Version,
    pub prerelease: bool,
    pub notes: Option<String>,
    pub url: Option<String>,
    pub published: Option<i64>,
    pub assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// The releases in a GitHub API answer, without drafts and tags that aren't versions.
pub fn parse_releases(json: &[u8]) -> Result<Vec<Release>, UpdateError> {
    let list: Vec<GhRelease> = serde_json::from_slice(json).map_err(|e| UpdateError::Network(format!("unexpected answer ({e})")))?;
    Ok(list
        .into_iter()
        .filter(|r| !r.draft)
        .filter_map(|r| {
            let version = Version::parse(r.tag_name.trim().trim_start_matches('v')).ok()?;
            Some(Release {
                prerelease: r.prerelease || !version.pre.is_empty(),
                version,
                tag: r.tag_name,
                notes: r.body.map(|b| b.chars().take(NOTES_MAX).collect()),
                url: r.html_url.filter(|u| u.starts_with("https://")),
                published: r.published_at.as_deref().and_then(parse_rfc3339),
                assets: r.assets.into_iter().map(|a| Asset { name: a.name, url: a.browser_download_url, size: a.size }).collect(),
            })
        })
        .collect())
}

/// The newest release above `current` on `channel`, if any. Never an older one.
pub fn pick<'a>(releases: &'a [Release], current: &Version, channel: UpdateChannel) -> Option<&'a Release> {
    releases
        .iter()
        .filter(|r| channel == UpdateChannel::Edge || !r.prerelease)
        .filter(|r| r.version > *current)
        .max_by(|a, b| a.version.cmp(&b.version))
}

/// `2026-01-31T12:00:00Z` (what GitHub sends) as ms since the epoch.
fn parse_rfc3339(s: &str) -> Option<i64> {
    let s = s.trim().strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(str::parse::<i64>);
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let time = time.split('.').next()?;
    let mut t = time.split(':').map(str::parse::<i64>);
    let (hh, mm, ss) = (t.next()?.ok()?, t.next()?.ok()?, t.next()?.ok()?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // Days from civil (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 86_400) + hh * 3600 + mm * 60 + ss) * 1000)
}

/// The archive name for `tag` and `target` (.github/workflows/release.yml).
pub fn archive_name(tag: &str, target: &str) -> String {
    format!("quark-{tag}-{target}.tar.gz")
}

/// Checks `sha256` (lowercase hex) against `name`'s line in a `sha256sum` listing.
pub fn verify_checksum(sums: &str, name: &str, sha256: &str) -> Result<(), UpdateError> {
    let listed = sums.lines().find_map(|l| {
        let (hash, file) = l.trim().split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name).then(|| hash.trim().to_ascii_lowercase())
    });
    match listed {
        None => Err(UpdateError::Refused(format!("SHA256SUMS doesn't list {name}, so the download can't be checked."))),
        Some(h) if h.len() == 64 && bool::from(subtle::ConstantTimeEq::ct_eq(h.as_bytes(), sha256.as_bytes())) => Ok(()),
        Some(_) => Err(UpdateError::Refused(format!("{name} doesn't match its SHA256SUMS entry; nothing was changed."))),
    }
}

/// What `update.check` answers.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub current: String,
    pub latest: Option<String>,
    pub notes: Option<String>,
    pub url: Option<String>,
    pub published: Option<i64>,
    pub mode: Mode,
    pub can_install: bool,
    pub auto: AutoUpdate,
    pub checked_at: Option<i64>,
}

#[derive(Default)]
pub struct State {
    last: Mutex<Option<(std::time::Instant, i64, Option<Release>)>>,
    installing: AtomicBool,
    /// Set once a new binary is in place: the path to re-execute after shutting down.
    restart: Mutex<Option<PathBuf>>,
    restart_now: tokio::sync::Notify,
    client: OnceLock<reqwest::Client>,
}

fn current() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| Version::new(0, 0, 0))
}

fn client(st: &State, url: &str) -> Result<reqwest::Client, UpdateError> {
    if let Some(c) = st.client.get() {
        return Ok(c.clone());
    }
    let local = url.starts_with("http://127.0.0.1");
    let c = reqwest::Client::builder()
        .user_agent(concat!("quark/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .https_only(!local)
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(failed)?;
    Ok(st.client.get_or_init(|| c).clone())
}

/// Reads a response body up to `max` bytes, refusing anything bigger.
async fn body_limited(
    mut r: reqwest::Response,
    max: u64,
    mut sink: impl FnMut(&[u8]) -> Result<(), UpdateError>,
) -> Result<u64, UpdateError> {
    if r.content_length().is_some_and(|n| n > max) {
        return Err(UpdateError::Refused(format!("The download is larger than {} MB.", max >> 20)));
    }
    let mut n = 0u64;
    while let Some(chunk) = r.chunk().await.map_err(|e| UpdateError::Network(chain(&e)))? {
        n += chunk.len() as u64;
        if n > max {
            return Err(UpdateError::Refused(format!("The download is larger than {} MB.", max >> 20)));
        }
        sink(&chunk)?;
    }
    Ok(n)
}

/// An error with its causes ("error sending request: ... invalid peer certificate").
fn chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        out.push_str(": ");
        out.push_str(&c.to_string());
        cur = c.source();
    }
    out
}

async fn get(c: &reqwest::Client, url: &str, timeout: Duration) -> Result<reqwest::Response, UpdateError> {
    let r = c
        .get(url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json, application/octet-stream;q=0.9, */*;q=0.5")
        .timeout(timeout)
        .send()
        .await
        .map_err(|e| UpdateError::Network(chain(&e.without_url())))?;
    if !r.status().is_success() {
        return Err(UpdateError::Network(format!("{url} answered {}", r.status())));
    }
    Ok(r)
}

async fn fetch_releases(srv: &Server) -> Result<Vec<Release>, UpdateError> {
    let url = srv.config().update.releases_url.clone();
    let c = client(&srv.ext::<State>(), &url)?;
    let r = get(&c, &format!("{url}?per_page=30"), API_TIMEOUT).await?;
    let mut buf = Vec::new();
    body_limited(r, API_MAX, |b| {
        buf.extend_from_slice(b);
        Ok(())
    })
    .await?;
    parse_releases(&buf)
}

/// Whether this process may replace its own binary: a binary install of a released target,
/// in a folder it can write.
async fn can_install() -> bool {
    if mode() != Mode::Binary || !RELEASED_TARGETS.contains(&TARGET) {
        return false;
    }
    tokio::task::spawn_blocking(|| {
        let Ok(exe) = std::env::current_exe() else { return false };
        let Some(dir) = exe.parent() else { return false };
        let probe = dir.join(format!(".quark-write-check.{}", std::process::id()));
        let ok = std::fs::File::create(&probe).is_ok();
        let _ = std::fs::remove_file(&probe);
        ok
    })
    .await
    .unwrap_or(false)
}

/// Checks for a newer release (or uses a check from the last few minutes unless `force`).
pub async fn check(srv: &Arc<Server>, force: bool) -> Result<Status, UpdateError> {
    let st = srv.ext::<State>();
    let cached = st.last.lock().clone().filter(|(at, _, _)| !force && at.elapsed() < FRESH);
    let (checked_at, latest) = match cached {
        Some((_, at, r)) => (at, r),
        None => {
            let cfg = srv.config();
            let releases = fetch_releases(srv).await?;
            let latest = pick(&releases, &current(), cfg.update.channel).cloned();
            let now = quark_core::time::now_ms();
            *st.last.lock() = Some((std::time::Instant::now(), now, latest.clone()));
            (now, latest)
        }
    };
    Ok(Status {
        current: env!("CARGO_PKG_VERSION").into(),
        latest: latest.as_ref().map(|r| r.version.to_string()),
        notes: latest.as_ref().and_then(|r| r.notes.clone()),
        url: latest.as_ref().and_then(|r| r.url.clone()),
        published: latest.as_ref().and_then(|r| r.published),
        mode: mode(),
        can_install: latest.is_some() && can_install().await,
        auto: srv.config().update.auto,
        checked_at: Some(checked_at),
    })
}

/// Starts installing the newest release in the background. Refused in a container, when
/// there's nothing newer, or while an install is already running.
pub async fn start_install(srv: &Arc<Server>) -> Result<(), UpdateError> {
    if mode() == Mode::Container {
        return Err(UpdateError::Refused("Quark runs in a container here: update the image instead (Gluon does this for you).".into()));
    }
    if !can_install().await {
        return Err(UpdateError::Refused(format!(
            "This Quark can't replace itself: its folder isn't writable by the server, or there are no release builds for {TARGET}."
        )));
    }
    let st = srv.ext::<State>();
    if st.installing.swap(true, Ordering::SeqCst) {
        return Err(UpdateError::Refused("An update is already being installed.".into()));
    }
    let release = match check(srv, true).await {
        Ok(Status { latest: Some(_), .. }) => st.last.lock().as_ref().and_then(|(_, _, r)| r.clone()),
        Ok(_) => None,
        Err(e) => {
            st.installing.store(false, Ordering::SeqCst);
            return Err(e);
        }
    };
    let Some(release) = release else {
        st.installing.store(false, Ordering::SeqCst);
        return Err(UpdateError::Refused("Quark is up to date.".into()));
    };
    let srv = srv.clone();
    tokio::spawn(async move {
        let st = srv.ext::<State>();
        match install(&srv, &release).await {
            Ok(exe) => {
                tracing::info!(target: "quark::audit", from = env!("CARGO_PKG_VERSION"), to = %release.version, "update installed; restarting");
                *st.restart.lock() = Some(exe);
                st.restart_now.notify_one();
            }
            Err(e) => {
                tracing::warn!(error = %e, version = %release.version, "update failed; still running the old version");
                st.installing.store(false, Ordering::SeqCst);
            }
        }
    });
    Ok(())
}

/// A new binary in place: the path to the running binary, to re-execute.
async fn install(srv: &Arc<Server>, release: &Release) -> Result<PathBuf, UpdateError> {
    if release.version <= current() {
        return Err(UpdateError::Refused(format!("{} isn't newer than {}; not installing it.", release.version, current())));
    }
    let exe = std::env::current_exe().map_err(failed)?;
    let dir = exe.parent().ok_or_else(|| failed("the binary has no folder"))?.to_path_buf();
    let c = client(&srv.ext::<State>(), &srv.config().update.releases_url)?;
    let new = download(&c, release, TARGET, &dir).await?;
    let config = srv.config().path.clone();
    if let Err(e) = check_binary(&new, &release.version, &config).await {
        let _ = tokio::fs::remove_file(&new).await;
        return Err(e);
    }
    let (e, n) = (exe.clone(), new.clone());
    let v = release.version.to_string();
    tokio::task::spawn_blocking(move || swap(&e, &n, env!("CARGO_PKG_VERSION"), &v)).await.map_err(failed)??;
    Ok(exe)
}

/// Downloads and checks the archive, then unpacks its `quark` binary next to the running one.
/// Returns the unpacked binary's path.
pub async fn download(c: &reqwest::Client, release: &Release, target: &str, dir: &Path) -> Result<PathBuf, UpdateError> {
    let name = archive_name(&release.tag, target);
    let archive = release
        .assets
        .iter()
        .find(|a| a.name == name)
        .ok_or_else(|| UpdateError::Refused(format!("Release {} has no build for {target}.", release.tag)))?;
    let sums = release
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS")
        .ok_or_else(|| UpdateError::Refused(format!("Release {} has no SHA256SUMS, so its download can't be checked.", release.tag)))?;
    let mut text = Vec::new();
    body_limited(get(c, &sums.url, API_TIMEOUT).await?, SUMS_MAX, |b| {
        text.extend_from_slice(b);
        Ok(())
    })
    .await?;
    let text = String::from_utf8(text).map_err(|_| UpdateError::Refused("SHA256SUMS isn't text.".into()))?;

    let tmp = dir.join(format!(".quark-download.{}", std::process::id()));
    let result = async {
        let mut file = tokio::fs::File::create(&tmp).await.map_err(failed)?;
        let mut hasher = Sha256::new();
        let mut pending: Vec<u8> = Vec::with_capacity(1 << 16);
        let r = get(c, &archive.url, DOWNLOAD_TIMEOUT).await?;
        let resp = tokio::time::timeout(DOWNLOAD_TIMEOUT, async {
            let mut r = r;
            if r.content_length().is_some_and(|n| n > ARCHIVE_MAX) {
                return Err(UpdateError::Refused(format!("The download is larger than {} MB.", ARCHIVE_MAX >> 20)));
            }
            let mut n = 0u64;
            while let Some(chunk) = r.chunk().await.map_err(|e| UpdateError::Network(chain(&e)))? {
                n += chunk.len() as u64;
                if n > ARCHIVE_MAX {
                    return Err(UpdateError::Refused(format!("The download is larger than {} MB.", ARCHIVE_MAX >> 20)));
                }
                hasher.update(&chunk);
                pending.extend_from_slice(&chunk);
                if pending.len() >= 1 << 16 {
                    tokio::io::AsyncWriteExt::write_all(&mut file, &pending).await.map_err(failed)?;
                    pending.clear();
                }
            }
            tokio::io::AsyncWriteExt::write_all(&mut file, &pending).await.map_err(failed)?;
            tokio::io::AsyncWriteExt::flush(&mut file).await.map_err(failed)?;
            Ok(())
        })
        .await;
        match resp {
            Ok(r) => r?,
            Err(_) => return Err(UpdateError::Network("the download took too long".into())),
        }
        verify_checksum(&text, &name, &hex::encode(hasher.finalize()))?;
        let (src, dest) = (tmp.clone(), dir.join(format!(".quark-new.{}", std::process::id())));
        tokio::task::spawn_blocking(move || unpack(&src, &dest).map(|()| dest)).await.map_err(failed)?
    }
    .await;
    let _ = tokio::fs::remove_file(&tmp).await;
    result
}

/// Copies the `quark` file out of a release archive (`quark-<tag>-<target>/quark`) to `dest`,
/// executable.
pub fn unpack(archive: &Path, dest: &Path) -> Result<(), UpdateError> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::File::open(archive).map_err(failed)?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(std::io::BufReader::new(f)));
    for entry in tar.entries().map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let is_binary = entry.header().entry_type().is_file()
            && entry.path().ok().is_some_and(|p| p.file_name().is_some_and(|n| n == "quark") && p.components().count() <= 2);
        if !is_binary {
            continue;
        }
        if entry.header().size().unwrap_or(u64::MAX) > BINARY_MAX {
            return Err(UpdateError::Refused("The binary in the archive is implausibly large.".into()));
        }
        let mut out = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o755).open(dest).map_err(failed)?;
        let copied = std::io::copy(&mut entry.take(BINARY_MAX + 1), &mut out).map_err(failed)?;
        if copied > BINARY_MAX {
            let _ = std::fs::remove_file(dest);
            return Err(UpdateError::Refused("The binary in the archive is implausibly large.".into()));
        }
        out.sync_all().map_err(failed)?;
        return Ok(());
    }
    Err(UpdateError::Refused("The release archive has no quark binary in it.".into()))
}

/// Runs the new binary before anything changes: it must say it is `expected` and accept the
/// config this server runs with.
pub async fn check_binary(new: &Path, expected: &Version, config: &Path) -> Result<(), UpdateError> {
    let run = |args: Vec<std::ffi::OsString>| {
        let mut cmd = tokio::process::Command::new(new);
        cmd.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
        async move {
            match tokio::time::timeout(RUN_CHECK_TIMEOUT, cmd.output()).await {
                Ok(Ok(o)) => Ok(o),
                Ok(Err(e)) => Err(UpdateError::Refused(format!("The new binary doesn't run here ({e}); nothing was changed."))),
                Err(_) => Err(UpdateError::Refused("The new binary didn't answer in time; nothing was changed.".into())),
            }
        }
    };
    let out = run(vec!["--version".into()]).await?;
    let said = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || said.trim() != format!("quark {expected}") {
        return Err(UpdateError::Refused(format!(
            "The new binary says it is \"{}\", not quark {expected}; nothing was changed.",
            said.trim().chars().take(80).collect::<String>()
        )));
    }
    if !config.as_os_str().is_empty() {
        let out = run(vec!["--config".into(), config.as_os_str().to_owned(), "check-config".into()]).await?;
        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr);
            return Err(UpdateError::Refused(format!(
                "The new version doesn't accept the config file: {}. Nothing was changed.",
                why.trim().chars().take(300).collect::<String>()
            )));
        }
    }
    Ok(())
}

/// Where the previous binary is kept.
pub fn previous_path(exe: &Path) -> PathBuf {
    exe.with_file_name("quark.old")
}

fn marker_path(exe: &Path) -> PathBuf {
    exe.with_file_name(".quark-update.json")
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Marker {
    from: String,
    to: String,
}

/// Puts `new` in place of `exe`, keeping the current binary as `quark.old`. Each step is a
/// rename or hard link, so `exe` is always a whole, runnable binary.
pub fn swap(exe: &Path, new: &Path, from: &str, to: &str) -> Result<(), UpdateError> {
    let old = previous_path(exe);
    let _ = std::fs::remove_file(&old);
    std::fs::hard_link(exe, &old).or_else(|_| std::fs::copy(exe, &old).map(|_| ())).map_err(failed)?;
    let marker = serde_json::to_vec(&Marker { from: from.into(), to: to.into() }).map_err(failed)?;
    crate::admin::write_private(&marker_path(exe), &marker).map_err(failed)?;
    if let Err(e) = std::fs::rename(new, exe) {
        let _ = std::fs::remove_file(marker_path(exe));
        let _ = std::fs::remove_file(new);
        return Err(failed(e));
    }
    if let Ok(d) = std::fs::File::open(exe.parent().unwrap_or(Path::new("."))) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// After a successful start: an update that brought us here is done.
pub fn started() {
    let Ok(exe) = std::env::current_exe() else { return };
    let marker = marker_path(&exe);
    let Ok(text) = std::fs::read(&marker) else { return };
    if let Ok(m) = serde_json::from_slice::<Marker>(&text) {
        if m.to == env!("CARGO_PKG_VERSION") {
            tracing::info!(target: "quark::audit", from = %m.from, to = %m.to, "updated");
        }
    }
    let _ = std::fs::remove_file(marker);
}

/// After a failed start: if this binary was just installed by an update, the previous one is
/// put back and run instead. Returns only when there's nothing to roll back (or it failed).
pub fn roll_back_failed_start() {
    let Ok(exe) = std::env::current_exe() else { return };
    match roll_back(&exe, env!("CARGO_PKG_VERSION")) {
        Ok(true) => {
            eprintln!("quark: this version didn't start after an update; running the previous one again");
            reexec(&exe);
        }
        Ok(false) => {}
        Err(e) => eprintln!("quark: {e}"),
    }
}

/// Restores `quark.old` over `exe` when the marker says `version` was just installed. False
/// when there was nothing to undo.
fn roll_back(exe: &Path, version: &str) -> Result<bool, UpdateError> {
    let marker = marker_path(exe);
    let Ok(text) = std::fs::read(&marker) else { return Ok(false) };
    let pending = serde_json::from_slice::<Marker>(&text).ok().filter(|m| m.to == version);
    let _ = std::fs::remove_file(&marker);
    if pending.is_none() {
        return Ok(false);
    }
    std::fs::rename(previous_path(exe), exe).map_err(|e| failed(format!("couldn't put the previous binary back: {e}")))?;
    Ok(true)
}

/// Replaces this process with `exe`, same arguments. Returns only if that fails.
pub fn reexec(exe: &Path) {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec();
    eprintln!("quark: couldn't restart as {}: {err}", exe.display());
}

/// Resolves when an installed update wants the server restarted; gives the binary to run.
pub async fn restart_requested(srv: &Server) -> PathBuf {
    let st = srv.ext::<State>();
    loop {
        if let Some(p) = st.restart.lock().clone() {
            return p;
        }
        st.restart_now.notified().await;
    }
}

/// The binary to re-execute once shut down, if an update asked for it.
pub fn pending_restart(srv: &Server) -> Option<PathBuf> {
    srv.ext::<State>().restart.lock().clone()
}

/// The periodic check, following `[update] auto` as it is at each check (it reloads live).
pub fn spawn(srv: &Arc<Server>) {
    let srv = srv.clone();
    tokio::spawn(async move {
        let mut shutdown = srv.shutdown_signal();
        let mut wait = FIRST_CHECK_MIN + jitter(FIRST_CHECK_MIN * 4);
        loop {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = shutdown.changed() => return,
            }
            wait = INTERVAL - JITTER + jitter(JITTER * 2);
            let auto = srv.config().update.auto;
            if auto == AutoUpdate::Off {
                continue;
            }
            match check(&srv, true).await {
                Ok(Status { latest: Some(v), .. }) => {
                    tracing::info!(current = env!("CARGO_PKG_VERSION"), latest = %v, "a new Quark release is out");
                    if auto == AutoUpdate::Install && mode() == Mode::Binary {
                        if let Err(e) = start_install(&srv).await {
                            tracing::warn!(error = %e, "couldn't install the update");
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => tracing::debug!(error = %e, "update check failed"),
            }
        }
    });
}

fn jitter(span: Duration) -> Duration {
    use rand::RngExt;
    Duration::from_secs(rand::rng().random_range(0..=span.as_secs().max(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, prerelease: bool) -> Release {
        let version = Version::parse(tag.trim_start_matches('v')).unwrap();
        Release {
            tag: tag.into(),
            prerelease: prerelease || !version.pre.is_empty(),
            version,
            notes: None,
            url: None,
            published: None,
            assets: Vec::new(),
        }
    }

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn the_newest_newer_release_is_picked_never_an_older_one() {
        let rs = [release("v0.2.1", false), release("v0.10.0", false), release("v0.3.0", false), release("v0.1.9", false)];
        assert_eq!(pick(&rs, &v("0.2.0"), UpdateChannel::Stable).unwrap().tag, "v0.10.0", "versions compare as numbers");
        assert!(pick(&rs, &v("0.10.0"), UpdateChannel::Stable).is_none(), "the same version is not an update");
        assert!(pick(&rs, &v("1.0.0"), UpdateChannel::Stable).is_none(), "never a downgrade");
    }

    #[test]
    fn prereleases_only_on_the_edge_channel() {
        let rs = [release("v0.3.0", false), release("v0.4.0-rc.1", false), release("v0.3.5", true)];
        assert_eq!(pick(&rs, &v("0.2.0"), UpdateChannel::Stable).unwrap().tag, "v0.3.0");
        assert_eq!(pick(&rs, &v("0.2.0"), UpdateChannel::Edge).unwrap().tag, "v0.4.0-rc.1");
        // A final release outranks its own release candidates.
        let rs = [release("v0.4.0-rc.1", false), release("v0.4.0", false)];
        assert_eq!(pick(&rs, &v("0.4.0-rc.1"), UpdateChannel::Edge).unwrap().tag, "v0.4.0");
    }

    #[test]
    fn github_answers_are_parsed_without_drafts_or_odd_tags() {
        let json = br#"[
            {"tag_name":"v0.3.0","draft":false,"prerelease":false,"html_url":"https://github.com/slukedev/quark/releases/tag/v0.3.0",
             "body":"Notes","published_at":"2026-03-01T12:30:00Z",
             "assets":[{"name":"SHA256SUMS","browser_download_url":"https://x.test/s","size":10}]},
            {"tag_name":"v0.4.0","draft":true,"prerelease":false},
            {"tag_name":"nightly","draft":false,"prerelease":true},
            {"tag_name":"0.3.1-beta.2","draft":false,"prerelease":false,"html_url":"javascript:alert(1)"}
        ]"#;
        let rs = parse_releases(json).unwrap();
        assert_eq!(rs.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(), ["v0.3.0", "0.3.1-beta.2"]);
        assert_eq!(rs[0].published, Some(1_772_368_200_000));
        assert!(rs[1].prerelease, "a pre-release version counts as one even if GitHub doesn't say so");
        assert_eq!(rs[0].url.as_deref(), Some("https://github.com/slukedev/quark/releases/tag/v0.3.0"));
        assert_eq!(rs[1].url, None, "the dashboard links to it, so only https");
        assert!(parse_releases(b"{\"message\":\"API rate limit exceeded\"}").is_err());
    }

    #[test]
    fn rfc3339_dates() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2000-03-01T00:00:01.5Z"), Some(951_868_801_000));
        assert_eq!(parse_rfc3339("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2026-01-01T00:00:00+02:00"), None);
    }

    #[test]
    fn containers_never_replace_themselves() {
        let no_env = |_: &str| None;
        assert_eq!(detect_mode(|k| (k == "QUARK_INSTALL").then(|| "container".into()), |_| false), Mode::Container);
        assert_eq!(detect_mode(no_env, |p| p == Path::new("/.dockerenv")), Mode::Container);
        assert_eq!(detect_mode(no_env, |p| p == Path::new("/run/.containerenv")), Mode::Container);
        assert_eq!(detect_mode(|k| (k == "container").then(|| "podman".into()), |_| false), Mode::Container);
        assert_eq!(detect_mode(no_env, |_| false), Mode::Binary);
        assert_eq!(detect_mode(|k| (k == "QUARK_INSTALL").then(|| "binary".into()), |_| true), Mode::Binary);
    }

    #[test]
    fn checksums_must_match_the_listed_line() {
        let good = "a".repeat(64);
        let sums = format!("{good}  quark-v1.0.0-x86_64-unknown-linux-gnu.tar.gz\n{}  other.tar.gz\n", "b".repeat(64));
        assert!(verify_checksum(&sums, "quark-v1.0.0-x86_64-unknown-linux-gnu.tar.gz", &good).is_ok());
        assert!(matches!(
            verify_checksum(&sums, "quark-v1.0.0-x86_64-unknown-linux-gnu.tar.gz", &"c".repeat(64)),
            Err(UpdateError::Refused(_))
        ));
        assert!(matches!(verify_checksum(&sums, "missing.tar.gz", &good), Err(UpdateError::Refused(_))));
        let binary_mode = format!("{good} *quark.tar.gz\n");
        assert!(verify_checksum(&binary_mode, "quark.tar.gz", &good).is_ok());
    }

    fn archive(dir: &Path, entries: &[(&str, &[u8])]) -> PathBuf {
        let path = dir.join("a.tar.gz");
        let gz = flate2::write::GzEncoder::new(std::fs::File::create(&path).unwrap(), flate2::Compression::fast());
        let mut b = tar::Builder::new(gz);
        for (name, data) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, name, *data).unwrap();
        }
        b.into_inner().unwrap().finish().unwrap();
        path
    }

    #[test]
    fn the_binary_is_unpacked_executable_and_nothing_else_is_taken() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let a = archive(d.path(), &[("quark-v1/README.md", b"readme"), ("quark-v1/sub/quark", b"nested"), ("quark-v1/quark", b"binary")]);
        let dest = d.path().join("new");
        unpack(&a, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"binary");
        assert_eq!(std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o755);
        let a = archive(d.path(), &[("quark-v1/README.md", b"readme")]);
        assert!(unpack(&a, &d.path().join("none")).is_err());
    }

    #[test]
    fn swapping_keeps_the_old_binary_and_a_failed_start_rolls_back() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("quark");
        std::fs::write(&exe, b"old").unwrap();
        let new = d.path().join(".quark-new");
        std::fs::write(&new, b"new").unwrap();
        swap(&exe, &new, "0.2.0", "0.3.0").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(previous_path(&exe)).unwrap(), b"old");
        assert!(!new.exists());
        // A different version starting doesn't undo anything.
        assert!(!roll_back(&exe, "0.9.9").unwrap());
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert!(!marker_path(&exe).exists(), "the marker is spent");
        std::fs::write(&new, b"newer").unwrap();
        swap(&exe, &new, "0.3.0", "0.4.0").unwrap();
        assert!(roll_back(&exe, "0.4.0").unwrap());
        assert_eq!(std::fs::read(&exe).unwrap(), b"new", "the version before is back");
        assert!(!previous_path(&exe).exists());
    }

    /// Serves `files` over HTTP on loopback; returns the base URL.
    async fn serve(files: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut app = axum::Router::new();
        for (name, data) in files {
            app = app.route(&format!("/{name}"), axum::routing::get(move || async move { data.clone() }));
        }
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{addr}")
    }

    fn with_assets(base: &str, tag: &str, target: &str) -> Release {
        let mut r = release(tag, false);
        let name = archive_name(tag, target);
        r.assets = vec![
            Asset { url: format!("{base}/{name}"), name, size: 0 },
            Asset { name: "SHA256SUMS".into(), url: format!("{base}/SHA256SUMS"), size: 0 },
        ];
        r
    }

    #[tokio::test]
    async fn downloads_are_checked_against_sha256sums_before_anything_is_unpacked() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let d = tempfile::tempdir().unwrap();
        let tgz = std::fs::read(archive(d.path(), &[("quark-v9.0.0-t/quark", b"new binary")])).unwrap();
        let name = archive_name("v9.0.0", "t");
        let good = format!("{}  {name}\n", hex::encode(Sha256::digest(&tgz)));
        let mut tampered = tgz.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        let c = reqwest::Client::builder().build().unwrap();

        let base = serve(vec![("quark-v9.0.0-t.tar.gz", tgz.clone()), ("SHA256SUMS", good.clone().into_bytes())]).await;
        let out = download(&c, &with_assets(&base, "v9.0.0", "t"), "t", d.path()).await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"new binary");

        let base = serve(vec![("quark-v9.0.0-t.tar.gz", tampered), ("SHA256SUMS", good.into_bytes())]).await;
        let dir = tempfile::tempdir().unwrap();
        let e = download(&c, &with_assets(&base, "v9.0.0", "t"), "t", dir.path()).await.unwrap_err();
        assert!(matches!(e, UpdateError::Refused(_)), "{e}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "nothing is left behind");

        let e = download(&c, &with_assets(&base, "v9.0.0", "t"), "other-target", dir.path()).await.unwrap_err();
        assert!(e.to_string().contains("no build for other-target"), "{e}");
    }

    #[tokio::test]
    async fn a_binary_that_lies_about_its_version_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let script = |name: &str, body: &str| {
            let p = d.path().join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let cfg = d.path().join("quark.toml");
        std::fs::write(&cfg, "").unwrap();
        let good = script("good", "[ \"$1\" = --version ] && echo 'quark 1.2.3'; exit 0");
        check_binary(&good, &v("1.2.3"), &cfg).await.unwrap();
        assert!(check_binary(&good, &v("1.2.4"), &cfg).await.is_err());
        let picky = script("picky", "[ \"$1\" = --version ] && { echo 'quark 1.2.3'; exit 0; }; echo 'bad key' >&2; exit 1");
        let e = check_binary(&picky, &v("1.2.3"), &cfg).await.unwrap_err();
        assert!(e.to_string().contains("bad key"), "{e}");
        assert!(check_binary(&d.path().join("missing"), &v("1.2.3"), &cfg).await.is_err());
    }
}
