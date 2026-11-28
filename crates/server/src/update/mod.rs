//! Update checks and self-updates (docs/dashboard.md#updates).
//!
//! Quark asks GitHub every six hours or so (`[update] auto`) for the newest build on its track:
//! the newest tagged release (stable), or the build of the newest commit on main that CI keeps
//! in the rolling `edge` pre-release (edge). With `auto = "install"`, or an admin's
//! `update.install`, it downloads the archive for this platform, checks it against the build's
//! SHA-256 checksums, makes sure the new binary runs, is the build it should be and accepts the
//! config, swaps it in with a rename (keeping the previous one), and restarts by re-executing
//! itself in place. If the new binary then fails to start, the previous one is put back.
//!
//! Where the binary goes depends on the install ([`Mode`]): next to the running binary, or in
//! the official image, on the data volume, where the entrypoint picks it up on the next start
//! unless a different image has been deployed since ([`select`]).
//!
//! The checksums come from the same release as the archive, so they prove the download is
//! intact, not who made it: someone who can publish releases on the repository can ship
//! anything.

pub mod github;
pub mod install;
pub mod select;
pub mod stamp;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;

pub use github::{archive_name, Asset, Release};
pub use install::Target;
pub use stamp::Build;

use crate::config::{AutoUpdate, UpdateChannel};
use crate::server::Server;

/// The target this binary was built for, as release archives name it.
pub const TARGET: &str = env!("QUARK_TARGET");
/// Targets releases are built for (.github/workflows/build.yml).
pub const RELEASED_TARGETS: &[&str] = &["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"];

const INTERVAL: Duration = Duration::from_secs(6 * 3600);
/// Spread over this much either way, so servers don't all ask at once.
const JITTER: Duration = Duration::from_secs(30 * 60);
const FIRST_CHECK_MIN: Duration = Duration::from_secs(2 * 60);
/// After a failed check, the next comes this soon, then twice as late each time, up to
/// [`INTERVAL`].
const RETRY_MIN: Duration = Duration::from_secs(15 * 60);
/// A check this recent answers `update.check` without asking GitHub again.
const FRESH: Duration = Duration::from_secs(5 * 60);
/// A forced check this recent is shared by whoever forces another (two admins at once).
const SHARED: Duration = Duration::from_secs(5);

/// Where the official image keeps updates (on the data volume) and its own binary.
pub const VOLUME_DIR: &str = "/var/lib/quark/bin";
pub const IMAGE_BINARY: &str = "/usr/local/bin/quark";

/// How Quark was installed, which decides where an update goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// A binary on a host: updates replace it.
    Binary,
    /// A container that is only updated with its image (`QUARK_INSTALL=container`).
    Container,
    /// The official image: updates go onto the data volume (`QUARK_INSTALL=volume`).
    Volume,
}

/// `QUARK_INSTALL` when set (the image sets `volume`); otherwise a container when the runtime
/// leaves its usual marks, which an image other than the official one can't update itself.
pub fn detect_mode(env: impl Fn(&str) -> Option<String>, exists: impl Fn(&Path) -> bool) -> Mode {
    match env("QUARK_INSTALL").as_deref().map(str::trim) {
        Some("container") => return Mode::Container,
        Some("binary") => return Mode::Binary,
        Some("volume") => return Mode::Volume,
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

fn env_path(key: &str, default: &str) -> PathBuf {
    std::env::var_os(key).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(default))
}

/// Where the image's entrypoint looks for an update (`QUARK_UPDATE_DIR`).
pub fn volume_dir() -> PathBuf {
    env_path("QUARK_UPDATE_DIR", VOLUME_DIR)
}

/// The image's own binary (`QUARK_IMAGE_BINARY`).
pub fn image_binary() -> PathBuf {
    env_path("QUARK_IMAGE_BINARY", IMAGE_BINARY)
}

/// Where an update would go in `mode`.
pub fn target(mode: Mode) -> Option<Target> {
    match mode {
        Mode::Container => None,
        Mode::Binary => std::env::current_exe().ok().map(|exe| Target { exe, image: None }),
        Mode::Volume => Some(Target { exe: volume_dir().join("quark"), image: Some(image_binary()) }),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("Couldn't reach GitHub to check for updates: {0}")]
    Network(String),
    #[error("GitHub doesn't have that.")]
    NotFound,
    #[error("{0}")]
    Refused(String),
    #[error("The update failed: {0}")]
    Failed(String),
}

fn failed(e: impl std::fmt::Display) -> UpdateError {
    UpdateError::Failed(e.to_string())
}

/// Whether some folder above `dir` (or `dir`) is mounted on its own, as a volume is.
/// `mountinfo` is `/proc/self/mountinfo`.
pub fn on_a_mount(dir: &Path, mountinfo: &str) -> bool {
    let points: Vec<PathBuf> = mountinfo
        .lines()
        .filter_map(|l| l.split(' ').nth(4))
        .map(|p| PathBuf::from(p.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\")))
        .filter(|p| p != Path::new("/"))
        .collect();
    dir.ancestors().any(|a| points.iter().any(|p| p == a))
}

fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".quark-write-check.{}", std::process::id()));
    let ok = std::fs::File::create(&probe).is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Why this install can't update itself, or None when it can. Blocking: it touches the disk.
pub fn install_blocked(mode: Mode) -> Option<String> {
    if !RELEASED_TARGETS.contains(&TARGET) {
        return Some(format!("There are no release builds for {TARGET}."));
    }
    match mode {
        Mode::Container => Some("This container is updated with its image.".into()),
        Mode::Binary => {
            let exe = std::env::current_exe().ok()?;
            let dir = exe.parent()?;
            (!writable(dir)).then(|| format!("Quark can't write to {}, where its binary is.", dir.display()))
        }
        Mode::Volume => {
            let dir = volume_dir();
            if !image_binary().is_file() {
                return Some("This container doesn't start Quark the way the official image does.".into());
            }
            let data = dir.parent().unwrap_or(&dir).to_path_buf();
            if std::fs::create_dir_all(&dir).is_err() || !writable(&dir) {
                return Some(format!("{} is read-only, so updates come with the image.", data.display()));
            }
            let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
            (!on_a_mount(&dir, &mounts)).then(|| format!("{} isn't a volume, so an update would be gone after a restart.", data.display()))
        }
    }
}

async fn blocked() -> Option<String> {
    tokio::task::spawn_blocking(|| install_blocked(mode())).await.unwrap_or_else(|_| Some("Couldn't check the install.".into()))
}

/// A build as the dashboard shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildView {
    pub version: String,
    pub commit: Option<String>,
    /// The commit's time, ms since the epoch.
    pub time: Option<i64>,
    pub channel: stamp::Channel,
}

impl From<&Build> for BuildView {
    fn from(b: &Build) -> Self {
        BuildView { version: b.version.to_string(), commit: b.commit.clone(), time: b.time.map(|t| t * 1000), channel: b.channel }
    }
}

/// What `update.check` answers.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub current: String,
    pub build: BuildView,
    /// The track followed, `[update] channel`.
    pub channel: UpdateChannel,
    /// The newer build's version, or null when this is the newest.
    pub latest: Option<String>,
    pub latest_build: Option<BuildView>,
    pub notes: Option<String>,
    pub url: Option<String>,
    pub published: Option<i64>,
    /// On edge: the commits between this build and the newer one, newest first.
    pub commits: Option<Vec<github::Commit>>,
    pub total_commits: Option<u32>,
    pub compare_url: Option<String>,
    /// The repository's page, for links to commits.
    pub repo_url: Option<String>,
    pub mode: Mode,
    pub can_install: bool,
    /// Why this install can't update itself, as one sentence.
    pub install_blocked: Option<String>,
    pub auto: AutoUpdate,
    pub checked_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[default]
    Idle,
    Checking,
    Downloading,
    Verifying,
    Installing,
    Restarting,
    Failed,
}

/// What `update.status` answers: how an install is going.
#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub phase: Phase,
    pub received: u64,
    pub total: Option<u64>,
    pub target: Option<BuildView>,
    pub error: Option<String>,
}

#[derive(Clone)]
struct Checked {
    at: Instant,
    at_ms: i64,
    channel: UpdateChannel,
    release: Option<Release>,
    compare: Option<github::Comparison>,
}

#[derive(Default)]
pub struct State {
    last: Mutex<Option<Checked>>,
    checking: tokio::sync::Mutex<()>,
    cache: github::Cache,
    installing: AtomicBool,
    progress: Mutex<Progress>,
    /// Set once a new binary is in place: the path to re-execute after shutting down.
    restart: Mutex<Option<PathBuf>>,
    restart_now: tokio::sync::Notify,
    client: Mutex<Option<(String, reqwest::Client)>>,
}

impl State {
    fn client(&self, url: &str) -> Result<reqwest::Client, UpdateError> {
        let mut c = self.client.lock();
        if let Some((_, c)) = c.as_ref().filter(|(u, _)| u == url) {
            return Ok(c.clone());
        }
        let new = github::client(url)?;
        *c = Some((url.to_string(), new.clone()));
        Ok(new)
    }

    fn set(&self, f: impl FnOnce(&mut Progress)) {
        f(&mut self.progress.lock());
    }
}

/// `https://github.com/<owner>/<repo>` for the GitHub API's releases URL.
fn repo_url(releases_url: &str) -> Option<String> {
    let rest = releases_url.strip_prefix("https://api.github.com/repos/")?.strip_suffix("/releases")?;
    Some(format!("https://github.com/{rest}"))
}

/// The newest build on `channel` that is newer than `me`, and on edge the commits between.
pub async fn find(
    releases_url: &str,
    channel: UpdateChannel,
    me: &Build,
) -> Result<(Option<Release>, Option<github::Comparison>), UpdateError> {
    fetch(&State::default(), releases_url, channel, me).await
}

async fn fetch(
    st: &State,
    releases_url: &str,
    channel: UpdateChannel,
    me: &Build,
) -> Result<(Option<Release>, Option<github::Comparison>), UpdateError> {
    let c = st.client(releases_url)?;
    if channel == UpdateChannel::Edge {
        match st.cache.get_json(&c, &format!("{releases_url}/tags/{}", github::EDGE_TAG)).await {
            Ok(body) => {
                let r = github::parse_edge(&body)?;
                if !stamp::newer(&r.build, me) {
                    return Ok((None, None));
                }
                let compare = match (&me.commit, &r.build.commit) {
                    (Some(from), Some(to)) => {
                        let base = releases_url.strip_suffix("/releases").unwrap_or(releases_url);
                        st.cache.get_json(&c, &format!("{base}/compare/{from}...{to}")).await.ok().and_then(|b| github::parse_compare(&b))
                    }
                    _ => None,
                };
                return Ok((Some(r), compare));
            }
            // No edge build yet: the newest release is the newest build there is.
            Err(UpdateError::NotFound) => {}
            Err(e) => return Err(e),
        }
    }
    let body = st.cache.get_json(&c, &format!("{releases_url}?per_page=30")).await.map_err(|e| match e {
        UpdateError::NotFound => UpdateError::Network("the releases list isn't there".into()),
        e => e,
    })?;
    let releases = github::parse_releases(&body)?;
    Ok((github::newest(&releases).filter(|r| stamp::newer(&r.build, me)).cloned(), None))
}

async fn checked(srv: &Arc<Server>, force: bool) -> Result<Checked, UpdateError> {
    let st = srv.ext::<State>();
    let cfg = srv.config();
    let channel = cfg.update.channel;
    let usable = |c: &Checked, within: Duration| c.channel == channel && c.at.elapsed() < within;
    if let Some(c) = st.last.lock().clone().filter(|c| !force && usable(c, FRESH)) {
        return Ok(c);
    }
    let _one = st.checking.lock().await;
    if let Some(c) = st.last.lock().clone().filter(|c| usable(c, if force { SHARED } else { FRESH })) {
        return Ok(c);
    }
    let (release, compare) = fetch(&st, &cfg.update.releases_url, channel, stamp::this()).await?;
    let c = Checked { at: Instant::now(), at_ms: quark_core::time::now_ms(), channel, release, compare };
    *st.last.lock() = Some(c.clone());
    Ok(c)
}

/// Checks for a newer build (or uses a check from the last few minutes unless `force`).
pub async fn check(srv: &Arc<Server>, force: bool) -> Result<Status, UpdateError> {
    let c = checked(srv, force).await?;
    let cfg = srv.config();
    let why = blocked().await;
    let r = c.release.as_ref();
    let missing = r.and_then(|r| r.missing(TARGET));
    Ok(Status {
        current: env!("CARGO_PKG_VERSION").into(),
        build: stamp::this().into(),
        channel: c.channel,
        latest: r.map(|r| r.version().to_string()),
        latest_build: r.map(|r| (&r.build).into()),
        notes: r.and_then(|r| r.notes.clone()),
        url: r.and_then(|r| r.url.clone()),
        published: r.and_then(|r| r.published),
        commits: c.compare.as_ref().map(|x| x.commits.clone()),
        total_commits: c.compare.as_ref().map(|x| x.total),
        compare_url: c.compare.as_ref().and_then(|x| x.url.clone()),
        repo_url: repo_url(&cfg.update.releases_url),
        mode: mode(),
        can_install: r.is_some() && why.is_none() && missing.is_none(),
        install_blocked: why.or(missing),
        auto: cfg.update.auto,
        checked_at: Some(c.at_ms),
    })
}

/// How an install is going (`update.status`).
pub fn progress(srv: &Server) -> Progress {
    srv.ext::<State>().progress.lock().clone()
}

fn shutting_down(srv: &Server) -> bool {
    *srv.shutdown_signal().borrow()
}

/// Starts installing the newest build in the background. Refused when this install can't
/// update itself, when there's nothing newer, while shutting down, or while an install is
/// already running.
pub async fn start_install(srv: &Arc<Server>) -> Result<(), UpdateError> {
    if shutting_down(srv) {
        return Err(UpdateError::Refused("Quark is shutting down.".into()));
    }
    if let Some(why) = blocked().await {
        return Err(UpdateError::Refused(why));
    }
    let st = srv.ext::<State>();
    if st.installing.swap(true, Ordering::SeqCst) {
        return Err(UpdateError::Refused("An update is already being installed.".into()));
    }
    st.set(|p| *p = Progress { phase: Phase::Checking, ..Default::default() });
    let release = match checked(srv, true).await {
        Ok(Checked { release: Some(r), .. }) => match r.missing(TARGET) {
            None => Ok(r),
            Some(why) => Err(UpdateError::Refused(why)),
        },
        Ok(_) => Err(UpdateError::Refused("Quark is up to date.".into())),
        Err(e) => Err(e),
    };
    let release = match release {
        Ok(r) => r,
        Err(e) => {
            st.set(|p| *p = Progress::default());
            st.installing.store(false, Ordering::SeqCst);
            return Err(e);
        }
    };
    st.set(|p| *p = Progress { phase: Phase::Downloading, target: Some((&release.build).into()), ..Default::default() });
    let srv = srv.clone();
    tokio::spawn(async move {
        let st = srv.ext::<State>();
        match install(&srv, &release).await {
            Ok(exe) => {
                tracing::info!(target: "quark::audit", from = %stamp::this().label(), to = %release.build.label(), "update installed; restarting");
                st.set(|p| p.phase = Phase::Restarting);
                *st.restart.lock() = Some(exe);
                st.restart_now.notify_one();
            }
            Err(e) => {
                tracing::warn!(error = %e, to = %release.build.label(), "update failed; still running {}", stamp::this().label());
                let msg = match &e {
                    UpdateError::Network(m) => format!("The download failed: {m}."),
                    e => e.to_string(),
                };
                st.set(|p| {
                    p.phase = Phase::Failed;
                    p.error = Some(msg);
                });
                st.installing.store(false, Ordering::SeqCst);
            }
        }
    });
    Ok(())
}

/// A new binary in place: the path to re-execute.
async fn install(srv: &Arc<Server>, release: &Release) -> Result<PathBuf, UpdateError> {
    let me = stamp::this();
    if !stamp::newer(&release.build, me) {
        return Err(UpdateError::Refused(format!("{} isn't newer than {}; not installing it.", release.build.label(), me.label())));
    }
    let target = target(mode()).ok_or_else(|| UpdateError::Refused("This container is updated with its image.".into()))?;
    let dir = target.dir().to_path_buf();
    let need = release.archive_name(TARGET).and_then(|n| release.asset(&n)).map_or(0, |a| a.size) * 4 + install::SPARE;
    let d = dir.clone();
    let free = tokio::task::spawn_blocking(move || {
        install::clean_leftovers(&d);
        install::free_space(&d)
    })
    .await
    .map_err(failed)?;
    if free.is_some_and(|f| f < need) {
        return Err(UpdateError::Refused(format!("There isn't enough free space in {} ({} MB needed).", dir.display(), need >> 20)));
    }
    let cfg = srv.config();
    let st = srv.ext::<State>();
    let c = st.client(&cfg.update.releases_url)?;
    struct R(Arc<State>, Arc<Server>);
    impl install::Report for R {
        fn progress(&self, received: u64, total: Option<u64>) {
            self.0.set(|p| {
                p.received = received;
                p.total = total;
            })
        }
        fn verifying(&self) {
            self.0.set(|p| p.phase = Phase::Verifying);
        }
        fn installing(&self) {
            self.0.set(|p| p.phase = Phase::Installing);
        }
        fn stop(&self) -> bool {
            shutting_down(&self.1)
        }
    }
    let report = R(st, srv.clone());
    install::install_release(&c, release, &target, TARGET, &cfg.path, &cfg.update.releases_url, &report).await?;
    Ok(target.exe)
}

fn running_target() -> Option<Target> {
    let exe = std::env::current_exe().ok()?;
    Some(Target { exe, image: (mode() == Mode::Volume).then(image_binary) })
}

/// After a successful start: an update that brought us here is done.
pub fn started() {
    if let Some(t) = running_target() {
        install::started(&t.exe, stamp::this());
    }
}

/// After a failed start: if this binary was just installed by an update, the one before is
/// put back and run instead. Returns only when there's nothing to roll back (or it failed).
pub fn roll_back_failed_start() {
    let Some(t) = running_target() else { return };
    match install::roll_back(&t, stamp::this()) {
        Ok(Some(exe)) => {
            eprintln!("quark: this build didn't start after an update; running the one before it again");
            install::reexec(&exe);
        }
        Ok(None) => {}
        Err(e) => eprintln!("quark: {e}"),
    }
}

pub use install::reexec;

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

/// The periodic check, following `[update] auto` as it is at each check (it reloads live).
pub fn spawn(srv: &Arc<Server>) {
    let srv = srv.clone();
    tokio::spawn(async move {
        let mut shutdown = srv.shutdown_signal();
        let mut wait = FIRST_CHECK_MIN + jitter(FIRST_CHECK_MIN * 4);
        let mut fails = 0u32;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = shutdown.changed() => return,
            }
            let auto = srv.config().update.auto;
            wait = INTERVAL - JITTER + jitter(JITTER * 2);
            if auto == AutoUpdate::Off {
                continue;
            }
            match check(&srv, true).await {
                Ok(s) => {
                    fails = 0;
                    if let Some(v) = &s.latest_build {
                        tracing::info!(current = %stamp::this().label(), latest = %v.version, commit = ?v.commit, "a newer Quark build is out");
                        if auto == AutoUpdate::Install && s.can_install {
                            if let Err(e) = start_install(&srv).await {
                                tracing::warn!(error = %e, "couldn't install the update");
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::debug!(error = %e, "update check failed");
                    wait = srv
                        .ext::<State>()
                        .cache
                        .waiting()
                        .unwrap_or_default()
                        .max(RETRY_MIN.saturating_mul(1 << fails.min(5)))
                        .min(INTERVAL);
                    fails += 1;
                }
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

    #[test]
    fn the_install_mode_comes_from_the_image_or_the_runtime() {
        let no_env = |_: &str| None;
        let install = |v: &'static str| move |k: &str| (k == "QUARK_INSTALL").then(|| v.to_string());
        assert_eq!(detect_mode(install("container"), |_| false), Mode::Container);
        assert_eq!(detect_mode(install("volume"), |_| true), Mode::Volume, "the official image");
        assert_eq!(detect_mode(no_env, |p| p == Path::new("/.dockerenv")), Mode::Container, "another image");
        assert_eq!(detect_mode(no_env, |p| p == Path::new("/run/.containerenv")), Mode::Container);
        assert_eq!(detect_mode(|k| (k == "container").then(|| "podman".into()), |_| false), Mode::Container);
        assert_eq!(detect_mode(no_env, |_| false), Mode::Binary);
        assert_eq!(detect_mode(install("binary"), |_| true), Mode::Binary);
    }

    #[test]
    fn updates_only_go_where_a_volume_keeps_them() {
        let info = "22 1 0:21 / / rw - overlay overlay rw\n\
                    30 22 8:1 / /var/lib/quark rw,relatime - ext4 /dev/vdb rw\n\
                    31 22 8:2 / /srv/my\\040data rw - ext4 /dev/vdc rw\n";
        assert!(on_a_mount(Path::new("/var/lib/quark/bin"), info));
        assert!(on_a_mount(Path::new("/srv/my data/bin"), info), "escaped spaces");
        assert!(!on_a_mount(Path::new("/var/lib/other/bin"), info), "the image's own file system doesn't count");
        assert!(!on_a_mount(Path::new("/var/lib/quarkish/bin"), info));
    }

    #[test]
    fn the_repository_page_comes_from_the_api_url() {
        assert_eq!(repo_url(crate::config::RELEASES_URL).as_deref(), Some("https://github.com/slukedev/quark"));
        assert_eq!(repo_url("https://mirror.test/releases"), None);
    }

    #[tokio::test]
    async fn only_one_install_runs_at_a_time() {
        let d = tempfile::tempdir().unwrap();
        let srv = crate::run::test_server(d.path(), "[update]\nauto = \"off\"\nreleases_url = \"http://127.0.0.1:9/releases\"\n");
        let st = srv.ext::<State>();
        st.installing.store(true, Ordering::SeqCst);
        if blocked().await.is_none() {
            let e = start_install(&srv).await.unwrap_err();
            assert!(e.to_string().contains("already being installed"), "{e}");
        }
        st.installing.store(false, Ordering::SeqCst);
        srv.shut_down();
        let e = start_install(&srv).await.unwrap_err();
        assert!(e.to_string().contains("shutting down"), "{e}");
        assert!(!st.installing.load(Ordering::SeqCst));
    }
}
