//! Putting a new binary in place: download, check, test-run, swap, and undo when it fails to
//! start. Every step either finishes or leaves the running binary as it was.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::github::{self, Release};
use super::stamp::{self, Build};
use super::{failed, UpdateError};

const SUMS_MAX: u64 = 64 << 10;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const ARCHIVE_MAX: u64 = 256 << 20;
const BINARY_MAX: u64 = 256 << 20;
const RUN_CHECK_TIMEOUT: Duration = Duration::from_secs(20);
/// Room an update needs on top of the archive: the unpacked binary, and some to spare.
pub const SPARE: u64 = 64 << 20;

const DOWNLOAD_PREFIX: &str = ".quark-download.";
const NEW_PREFIX: &str = ".quark-new.";

/// Where an update goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The path the new binary takes.
    pub exe: PathBuf,
    /// In an image: the image's own binary, which runs when the volume holds none.
    pub image: Option<PathBuf>,
}

impl Target {
    pub fn dir(&self) -> &Path {
        self.exe.parent().unwrap_or(Path::new("."))
    }
}

/// Where the previous binary is kept.
pub fn previous_path(exe: &Path) -> PathBuf {
    exe.with_file_name("quark.old")
}

pub fn marker_path(exe: &Path) -> PathBuf {
    exe.with_file_name(".quark-update.json")
}

/// Which image binary the updates in a folder were installed over (its SHA-256).
pub fn image_id_path(exe: &Path) -> PathBuf {
    exe.with_file_name("image")
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Marker {
    from: String,
    to: String,
    #[serde(default)]
    commit: Option<String>,
}

impl Marker {
    fn names(&self, b: &Build) -> bool {
        self.to == b.version.to_string() && self.commit.as_deref().is_none_or(|c| b.is_commit(c))
    }
}

/// Checks `sha256` (lowercase hex) against `name`'s line in a `sha256sum` listing.
pub fn verify_checksum(sums: &str, name: &str, sha256: &str) -> Result<(), UpdateError> {
    let listed = sums.lines().find_map(|l| {
        let (hash, file) = l.trim().split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name).then(|| hash.trim().to_ascii_lowercase())
    });
    match listed {
        None => Err(UpdateError::Refused(format!("The checksums don't list {name}, so the download can't be checked."))),
        Some(h) if h.len() == 64 && bool::from(subtle::ConstantTimeEq::ct_eq(h.as_bytes(), sha256.as_bytes())) => Ok(()),
        Some(_) => Err(UpdateError::Refused("The download doesn't match its checksum; nothing was changed.".into())),
    }
}

pub fn sha256_file(p: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h)?;
    Ok(hex::encode(h.finalize()))
}

/// Bytes free for this user in `dir`'s file system.
pub fn free_space(dir: &Path) -> Option<u64> {
    let s = rustix::fs::statvfs(dir).ok()?;
    Some(s.f_bavail.saturating_mul(s.f_frsize))
}

/// Leftovers of a download cut short (a crash, a full disk, a restart).
pub fn clean_leftovers(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(DOWNLOAD_PREFIX) || name.starts_with(NEW_PREFIX) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

async fn get(c: &reqwest::Client, url: &str, releases_url: &str, timeout: Duration) -> Result<reqwest::Response, UpdateError> {
    if !github::allowed_url(url, releases_url) {
        return Err(UpdateError::Refused("The download isn't on GitHub, so it wasn't fetched.".into()));
    }
    let r = c
        .get(url)
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .timeout(timeout)
        .send()
        .await
        .map_err(|e| UpdateError::Network(github::chain(&e.without_url())))?;
    if !r.status().is_success() {
        return Err(UpdateError::Network(format!("the download answered {}", r.status())));
    }
    Ok(r)
}

/// Downloads and checks the archive for `target`, then unpacks its `quark` binary into `dir`.
/// Returns the unpacked binary's path. `progress` hears bytes so far and the total, if known.
pub async fn download(
    c: &reqwest::Client,
    release: &Release,
    target: &str,
    dir: &Path,
    releases_url: &str,
    progress: &(dyn Fn(u64, Option<u64>) + Send + Sync),
) -> Result<PathBuf, UpdateError> {
    if let Some(why) = release.missing(target) {
        return Err(UpdateError::Refused(why));
    }
    let name = release.archive_name(target).unwrap_or_default();
    let (Some(archive), Some(sums)) = (release.asset(&name), release.asset(&release.sums)) else {
        return Err(UpdateError::Refused(format!("This build has nothing for {target} yet.")));
    };
    let text = github::read_limited(get(c, &sums.url, releases_url, github::API_TIMEOUT).await?, SUMS_MAX).await?;
    let text = String::from_utf8(text).map_err(|_| UpdateError::Refused("The checksums file isn't text.".into()))?;

    let tmp = dir.join(format!("{DOWNLOAD_PREFIX}{}", std::process::id()));
    let result = async {
        let mut file = tokio::fs::File::create(&tmp).await.map_err(failed)?;
        let mut hasher = Sha256::new();
        let r = get(c, &archive.url, releases_url, DOWNLOAD_TIMEOUT).await?;
        let fetch = tokio::time::timeout(DOWNLOAD_TIMEOUT, async {
            let mut r = r;
            let total = r.content_length().or((archive.size > 0).then_some(archive.size));
            if total.is_some_and(|n| n > ARCHIVE_MAX) {
                return Err(UpdateError::Refused(format!("The download is larger than {} MB.", ARCHIVE_MAX >> 20)));
            }
            let mut pending: Vec<u8> = Vec::with_capacity(1 << 16);
            let mut n = 0u64;
            progress(0, total);
            while let Some(chunk) = r.chunk().await.map_err(|e| UpdateError::Network(github::chain(&e)))? {
                n += chunk.len() as u64;
                if n > ARCHIVE_MAX {
                    return Err(UpdateError::Refused(format!("The download is larger than {} MB.", ARCHIVE_MAX >> 20)));
                }
                hasher.update(&chunk);
                pending.extend_from_slice(&chunk);
                if pending.len() >= 1 << 16 {
                    tokio::io::AsyncWriteExt::write_all(&mut file, &pending).await.map_err(failed)?;
                    pending.clear();
                    progress(n, total);
                }
            }
            tokio::io::AsyncWriteExt::write_all(&mut file, &pending).await.map_err(failed)?;
            file.sync_all().await.map_err(failed)?;
            progress(n, total.or(Some(n)));
            Ok(())
        })
        .await;
        match fetch {
            Ok(r) => r?,
            Err(_) => return Err(UpdateError::Network("the download took too long".into())),
        }
        verify_checksum(&text, &name, &hex::encode(hasher.finalize()))?;
        let (src, dest) = (tmp.clone(), dir.join(format!("{NEW_PREFIX}{}", std::process::id())));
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
        let _ = std::fs::remove_file(dest);
        let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o755).open(dest).map_err(failed)?;
        let copied = std::io::copy(&mut entry.take(BINARY_MAX + 1), &mut out).map_err(failed)?;
        if copied > BINARY_MAX {
            let _ = std::fs::remove_file(dest);
            return Err(UpdateError::Refused("The binary in the archive is implausibly large.".into()));
        }
        out.sync_all().map_err(failed)?;
        return Ok(());
    }
    Err(UpdateError::Refused("The archive has no quark binary in it.".into()))
}

async fn run_check(bin: &Path, args: &[&std::ffi::OsStr]) -> Result<std::process::Output, UpdateError> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
    match tokio::time::timeout(RUN_CHECK_TIMEOUT, cmd.output()).await {
        Ok(Ok(o)) => Ok(o),
        Ok(Err(e)) => Err(UpdateError::Refused(format!("The new binary doesn't run here ({e}); nothing was changed."))),
        Err(_) => Err(UpdateError::Refused("The new binary didn't answer in time; nothing was changed.".into())),
    }
}

/// What `bin build-info` says, when it says it.
pub async fn build_of(bin: &Path) -> Option<Build> {
    let out = run_check(bin, &["build-info".as_ref()]).await.ok()?;
    out.status.success().then(|| stamp::parse_info(&String::from_utf8_lossy(&out.stdout))).flatten()
}

/// Runs the new binary before anything changes: it must say it is `expected` (version, and
/// commit when there is one) and accept the config this server runs with.
pub async fn check_binary(new: &Path, expected: &Build, config: &Path) -> Result<(), UpdateError> {
    let out = run_check(new, &["--version".as_ref()]).await?;
    let said = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || said.trim() != format!("quark {}", expected.version) {
        return Err(UpdateError::Refused(format!(
            "The new binary says it is \"{}\", not quark {}; nothing was changed.",
            said.trim().chars().take(80).collect::<String>(),
            expected.version
        )));
    }
    if let Some(commit) = &expected.commit {
        if !build_of(new).await.is_some_and(|b| b.is_commit(commit)) {
            return Err(UpdateError::Refused(format!("The new binary isn't the build of {}; nothing was changed.", &commit[..7])));
        }
    }
    if !config.as_os_str().is_empty() {
        let out = run_check(new, &["--config".as_ref(), config.as_os_str(), "check-config".as_ref()]).await?;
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

/// Puts `new` at `target.exe`, keeping the binary there as `quark.old` (only the current and the
/// previous are kept). Each step is a rename or hard link, so `target.exe` is always a whole,
/// runnable binary, or absent when the image's binary runs.
pub fn swap(target: &Target, new: &Path, from: &str, to: &Build) -> Result<(), UpdateError> {
    let exe = &target.exe;
    let old = previous_path(exe);
    if exe.exists() {
        let _ = std::fs::remove_file(&old);
        std::fs::hard_link(exe, &old).or_else(|_| std::fs::copy(exe, &old).map(|_| ())).map_err(failed)?;
    } else {
        // Over the image's binary: what came before is the image, and that one stays.
        let _ = std::fs::remove_file(&old);
    }
    if let Some(image) = &target.image {
        let id = sha256_file(image).map_err(|e| failed(format!("couldn't read the image's binary: {e}")))?;
        crate::admin::write_private(&image_id_path(exe), id.as_bytes()).map_err(failed)?;
    }
    let marker =
        serde_json::to_vec(&Marker { from: from.into(), to: to.version.to_string(), commit: to.commit.clone() }).map_err(failed)?;
    crate::admin::write_private(&marker_path(exe), &marker).map_err(failed)?;
    if let Err(e) = std::fs::rename(new, exe) {
        let _ = std::fs::remove_file(marker_path(exe));
        let _ = std::fs::remove_file(new);
        return Err(failed(e));
    }
    if let Ok(d) = std::fs::File::open(target.dir()) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// What an install reports as it goes.
pub trait Report: Send + Sync {
    fn progress(&self, _received: u64, _total: Option<u64>) {}
    fn verifying(&self) {}
    fn installing(&self) {}
    /// True to stop before anything changes (a shutdown began).
    fn stop(&self) -> bool {
        false
    }
}

impl Report for () {}

/// Downloads `release` for `triple`, checks it and puts it at `target`, the running build
/// becoming the previous one.
pub async fn install_release(
    c: &reqwest::Client,
    release: &Release,
    target: &Target,
    triple: &str,
    config: &Path,
    releases_url: &str,
    report: &dyn Report,
) -> Result<(), UpdateError> {
    let dir = target.dir().to_path_buf();
    let new = download(c, release, triple, &dir, releases_url, &|n, t| report.progress(n, t)).await?;
    report.verifying();
    let checked = check_binary(&new, &release.build, config).await;
    if checked.is_err() || report.stop() {
        let _ = tokio::fs::remove_file(&new).await;
        checked?;
        return Err(UpdateError::Refused("Quark is shutting down; the update will wait.".into()));
    }
    report.installing();
    let (t, n, b, f) = (target.clone(), new, release.build.clone(), stamp::this().label());
    tokio::task::spawn_blocking(move || swap(&t, &n, &f, &b)).await.map_err(failed)?
}

/// After a successful start: an update that brought us here is done.
pub fn started(exe: &Path, me: &Build) {
    let marker = marker_path(exe);
    let Ok(text) = std::fs::read(&marker) else { return };
    if let Ok(m) = serde_json::from_slice::<Marker>(&text) {
        if m.names(me) {
            tracing::info!(target: "quark::audit", from = %m.from, to = %me.label(), "updated");
        }
    }
    let _ = std::fs::remove_file(marker);
}

/// Undoes the update that installed `me` at `target.exe`, when the marker says it just did:
/// puts `quark.old` back, or with none, removes the volume's binary so the image's runs.
/// Returns the binary to run instead, or None when there was nothing to undo.
pub fn roll_back(target: &Target, me: &Build) -> Result<Option<PathBuf>, UpdateError> {
    let exe = &target.exe;
    let marker = marker_path(exe);
    let Ok(text) = std::fs::read(&marker) else { return Ok(None) };
    let pending = serde_json::from_slice::<Marker>(&text).ok().filter(|m| m.names(me));
    let _ = std::fs::remove_file(&marker);
    if pending.is_none() {
        return Ok(None);
    }
    let old = previous_path(exe);
    if old.exists() {
        std::fs::rename(&old, exe).map_err(|e| failed(format!("couldn't put the previous binary back: {e}")))?;
        return Ok(Some(exe.clone()));
    }
    match &target.image {
        Some(image) => {
            std::fs::remove_file(exe).map_err(|e| failed(format!("couldn't remove the failed binary: {e}")))?;
            let _ = std::fs::remove_file(image_id_path(exe));
            Ok(Some(image.clone()))
        }
        None => Err(failed("there's no previous binary to go back to")),
    }
}

/// Replaces this process with `exe`, same arguments and environment. Returns only if that
/// fails.
pub fn reexec(exe: &Path) {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec();
    eprintln!("quark: couldn't restart as {}: {err}", exe.display());
}

#[cfg(test)]
mod tests {
    use super::*;
    use semver::Version;

    fn build(v: &str, commit: Option<char>) -> Build {
        Build {
            version: Version::parse(v).unwrap(),
            commit: commit.map(|c| c.to_string().repeat(40)),
            time: commit.map(|_| 1),
            channel: stamp::Channel::Edge,
        }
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

    pub(crate) fn archive(dir: &Path, entries: &[(&str, &[u8])]) -> PathBuf {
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
        let t = Target { exe: d.path().join("quark"), image: None };
        std::fs::write(&t.exe, b"old").unwrap();
        let new = d.path().join(".quark-new");
        std::fs::write(&new, b"new").unwrap();
        swap(&t, &new, "0.2.0", &build("0.3.0", None)).unwrap();
        assert_eq!(std::fs::read(&t.exe).unwrap(), b"new");
        assert_eq!(std::fs::read(previous_path(&t.exe)).unwrap(), b"old");
        assert!(!new.exists());
        // A different build starting doesn't undo anything.
        assert_eq!(roll_back(&t, &build("0.9.9", None)).unwrap(), None);
        assert_eq!(std::fs::read(&t.exe).unwrap(), b"new");
        assert!(!marker_path(&t.exe).exists(), "the marker is spent");
        std::fs::write(&new, b"newer").unwrap();
        swap(&t, &new, "0.3.0", &build("0.3.0", Some('b'))).unwrap();
        assert_eq!(roll_back(&t, &build("0.3.0", Some('c'))).unwrap(), None, "another commit of the version isn't the one installed");
        std::fs::write(&new, b"newest").unwrap();
        swap(&t, &new, "0.3.0", &build("0.3.0", Some('b'))).unwrap();
        assert_eq!(roll_back(&t, &build("0.3.0", Some('b'))).unwrap(), Some(t.exe.clone()));
        assert_eq!(std::fs::read(&t.exe).unwrap(), b"newer", "the build before is back");
        assert!(!previous_path(&t.exe).exists(), "only the current and the previous are ever kept");
    }

    #[test]
    fn the_first_update_in_a_volume_falls_back_to_the_image() {
        let d = tempfile::tempdir().unwrap();
        let image = d.path().join("image-quark");
        std::fs::write(&image, b"image").unwrap();
        let bin = d.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let t = Target { exe: bin.join("quark"), image: Some(image.clone()) };
        let new = bin.join(".quark-new.1");
        std::fs::write(&new, b"edge").unwrap();
        swap(&t, &new, "0.3.0", &build("0.3.0", Some('e'))).unwrap();
        assert_eq!(std::fs::read_to_string(image_id_path(&t.exe)).unwrap(), sha256_file(&image).unwrap());
        assert!(!previous_path(&t.exe).exists(), "the image is the previous binary");
        assert_eq!(roll_back(&t, &build("0.3.0", Some('e'))).unwrap(), Some(image));
        assert!(!t.exe.exists() && !image_id_path(&t.exe).exists());
    }

    #[test]
    fn leftovers_of_a_cut_download_are_cleared() {
        let d = tempfile::tempdir().unwrap();
        for n in [".quark-download.7", ".quark-new.7", "quark", "quark.old"] {
            std::fs::write(d.path().join(n), b"x").unwrap();
        }
        clean_leftovers(d.path());
        let mut left: Vec<_> = std::fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["quark", "quark.old"]);
        assert!(free_space(d.path()).is_some_and(|n| n > 0));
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
        let name = github::archive_name(tag, target);
        Release {
            tag: tag.into(),
            build: build(tag.trim_start_matches('v'), None),
            notes: None,
            url: None,
            published: None,
            assets: vec![
                github::Asset { url: format!("{base}/{name}"), name, size: 0 },
                github::Asset { name: "SHA256SUMS".into(), url: format!("{base}/SHA256SUMS"), size: 0 },
            ],
            archives: None,
            sums: "SHA256SUMS".into(),
        }
    }

    #[tokio::test]
    async fn downloads_are_checked_against_sha256sums_before_anything_is_unpacked() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let d = tempfile::tempdir().unwrap();
        let tgz = std::fs::read(archive(d.path(), &[("quark-v9.0.0-t/quark", b"new binary")])).unwrap();
        let name = github::archive_name("v9.0.0", "t");
        let good = format!("{}  {name}\n", hex::encode(Sha256::digest(&tgz)));
        let mut tampered = tgz.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        let c = reqwest::Client::builder().build().unwrap();
        let none = |_: u64, _: Option<u64>| {};

        let base = serve(vec![("quark-v9.0.0-t.tar.gz", tgz.clone()), ("SHA256SUMS", good.clone().into_bytes())]).await;
        let releases = format!("{base}/releases");
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let s = seen.clone();
        let track = move |n: u64, _: Option<u64>| s.store(n, std::sync::atomic::Ordering::Relaxed);
        let out = download(&c, &with_assets(&base, "v9.0.0", "t"), "t", d.path(), &releases, &track).await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"new binary");
        assert_eq!(seen.load(std::sync::atomic::Ordering::Relaxed), tgz.len() as u64, "progress reaches the whole archive");

        let base = serve(vec![("quark-v9.0.0-t.tar.gz", tampered), ("SHA256SUMS", good.into_bytes())]).await;
        let releases = format!("{base}/releases");
        let dir = tempfile::tempdir().unwrap();
        let e = download(&c, &with_assets(&base, "v9.0.0", "t"), "t", dir.path(), &releases, &none).await.unwrap_err();
        assert!(matches!(e, UpdateError::Refused(_)), "{e}");
        assert!(e.to_string().contains("checksum"), "{e}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "nothing is left behind");

        let e = download(&c, &with_assets(&base, "v9.0.0", "t"), "other-target", dir.path(), &releases, &none).await.unwrap_err();
        assert!(e.to_string().contains("nothing for other-target"), "{e}");

        let e = download(&c, &with_assets(&base, "v9.0.0", "t"), "t", dir.path(), "https://api.github.com/repos/x/y/releases", &none)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("isn't on GitHub"), "{e}");
    }

    #[tokio::test]
    async fn a_binary_that_lies_about_its_build_is_refused() {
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
        check_binary(&good, &build("1.2.3", None), &cfg).await.unwrap();
        assert!(check_binary(&good, &build("1.2.4", None), &cfg).await.is_err());
        let picky = script("picky", "[ \"$1\" = --version ] && { echo 'quark 1.2.3'; exit 0; }; echo 'bad key' >&2; exit 1");
        let e = check_binary(&picky, &build("1.2.3", None), &cfg).await.unwrap_err();
        assert!(e.to_string().contains("bad key"), "{e}");
        assert!(check_binary(&d.path().join("missing"), &build("1.2.3", None), &cfg).await.is_err());

        let info = |c: char| format!(r#"{{"version":"1.2.3","commit":"{}","time":1,"channel":"edge"}}"#, c.to_string().repeat(40));
        let edge =
            script("edge", &format!("case \"$1\" in --version) echo 'quark 1.2.3';; build-info) echo '{}';; esac; exit 0", info('a')));
        check_binary(&edge, &build("1.2.3", Some('a')), &cfg).await.unwrap();
        let e = check_binary(&edge, &build("1.2.3", Some('b')), &cfg).await.unwrap_err();
        assert!(e.to_string().contains("isn't the build of bbbbbbb"), "{e}");
    }
}
