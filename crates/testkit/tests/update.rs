//! Updates from a stand-in GitHub: finding the edge build, installing it the way the official
//! image does (onto the data volume), keeping the previous build, refusing bad builds and
//! rolling back (docs/dashboard.md#updates).

use crate::common;

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use common::*;
use quark::config::UpdateChannel;
use quark::update::install::{self, image_id_path, previous_path, Target};
use quark::update::stamp::{Build, Channel};
use quark::update::{find, select, UpdateError};
use quark_testkit::{Options, TestServer};
use serde_json::{json, Value};
use sha2::Digest as _;

const TRIPLE: &str = quark::update::TARGET;

/// GitHub as Quark reads it: the releases list, the `edge` release, compare, and downloads.
#[derive(Clone, Default)]
struct FakeGitHub {
    edge: Arc<Mutex<Option<Value>>>,
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    base: Arc<Mutex<String>>,
}

impl FakeGitHub {
    async fn start() -> anyhow::Result<(FakeGitHub, String)> {
        use axum::extract::{Path as P, State};
        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        let gh = FakeGitHub::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
        *gh.base.lock().expect("not poisoned") = base.clone();
        let app = axum::Router::new()
            .route("/releases", axum::routing::get(|| async { axum::Json(json!([])) }))
            .route(
                "/releases/tags/edge",
                axum::routing::get(|State(g): State<FakeGitHub>| async move {
                    match g.edge.lock().expect("not poisoned").clone() {
                        Some(v) => axum::Json(v).into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }),
            )
            .route(
                "/compare/{spec}",
                axum::routing::get(|P(spec): P<String>| async move {
                    let head = spec.split("...").nth(1).unwrap_or_default().to_string();
                    axum::Json(json!({ "html_url": "https://github.com/slukedev/quark/compare", "total_commits": 1,
                        "commits": [{ "sha": head, "html_url": "https://github.com/c", "commit": { "message": "Make it faster\n\nbody" } }] }))
                }),
            )
            .route(
                "/dl/{name}",
                axum::routing::get(|State(g): State<FakeGitHub>, P(name): P<String>| async move {
                    match g.files.lock().expect("not poisoned").get(&name).cloned() {
                        Some(b) => b.into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }),
            )
            .with_state(gh.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok((gh, format!("{base}/releases")))
    }

    /// Publishes `binary` as the edge build of `commit`, the way edge.yml does. With `tamper`,
    /// the archive served isn't the one the checksums describe.
    fn publish(&self, version: &str, commit: &str, time: i64, binary: &[u8], tamper: bool) {
        let short = &commit[..7];
        let name = format!("quark-edge-{short}-{TRIPLE}.tar.gz");
        let sums = format!("SHA256SUMS-edge-{short}");
        let mut tgz = archive(&format!("quark-edge-{short}-{TRIPLE}"), binary);
        let sum = hex::encode(sha2::Sha256::digest(&tgz));
        if tamper {
            let n = tgz.len() - 1;
            tgz[n] ^= 1;
        }
        let manifest = json!({ "commit": commit, "version": version, "time": time, "archives": { TRIPLE: name }, "sums": sums });
        let base = self.base.lock().expect("not poisoned").clone();
        let mut files = self.files.lock().expect("not poisoned");
        files.insert(sums.clone(), format!("{sum}  {name}\n").into_bytes());
        files.insert(name.clone(), tgz);
        *self.edge.lock().expect("not poisoned") = Some(json!({
            "tag_name": "edge", "prerelease": true, "html_url": "https://github.com/slukedev/quark/releases/tag/edge",
            "body": format!("Built from {short}.\n\n<!-- quark-edge {manifest} -->\n"),
            "assets": [
                { "name": name, "browser_download_url": format!("{base}/dl/{name}"), "size": 0 },
                { "name": sums, "browser_download_url": format!("{base}/dl/{sums}"), "size": 0 },
            ]
        }));
    }
}

fn archive(dir: &str, binary: &[u8]) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut b = tar::Builder::new(gz);
    for (name, data, mode) in [(format!("{dir}/README.md"), &b"readme"[..], 0o644), (format!("{dir}/quark"), binary, 0o755)] {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(mode);
        h.set_cksum();
        b.append_data(&mut h, name, data).expect("test setup");
    }
    b.into_inner().expect("test setup").finish().expect("test setup")
}

/// A stand-in `quark` that answers the update's test run as `version` built from `commit`.
fn fake_quark(version: &str, commit: &str, time: i64, accepts_config: bool) -> Vec<u8> {
    let info = format!(r#"{{"version":"{version}","commit":"{commit}","time":{time},"channel":"edge"}}"#);
    let config = if accepts_config { "exit 0" } else { "echo 'unknown key' >&2; exit 1" };
    format!(
        "#!/bin/sh\ncase \"$1\" in\n  --version) echo 'quark {version}';;\n  build-info) echo '{info}';;\n  --config) {config};;\nesac\nexit 0\n"
    )
    .into_bytes()
}

fn commit(c: char) -> String {
    c.to_string().repeat(40)
}

fn build(version: &str, c: char, time: i64) -> Build {
    Build { version: version.parse().expect("test setup"), commit: Some(commit(c)), time: Some(time), channel: Channel::Edge }
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .expect("test setup")
        .map(|e| e.expect("test setup").file_name().into_string().expect("test setup"))
        .collect();
    v.sort();
    v
}

async fn install_edge(url: &str, me: &Build, t: &Target, config: &Path) -> Result<Build, UpdateError> {
    let (r, compare) = find(url, UpdateChannel::Edge, me).await?;
    let r = r.ok_or_else(|| UpdateError::Refused("nothing newer".into()))?;
    assert!(compare.is_some_and(|c| c.commits[0].sha == r.build.commit.clone().expect("test setup")), "the commits between come along");
    let c = quark::update::github::client(url)?;
    install::install_release(&c, &r, t, TRIPLE, config, url, &()).await?;
    Ok(r.build)
}

#[tokio::test]
async fn edge_builds_install_onto_the_volume_keep_one_previous_and_roll_back() -> anyhow::Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (gh, url) = FakeGitHub::start().await?;
    let d = tempfile::tempdir()?;
    let image = d.path().join("image-quark");
    std::fs::write(&image, fake_quark("0.3.0", &commit('a'), 100, true))?;
    std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o755))?;
    let dir = d.path().join("bin");
    std::fs::create_dir(&dir)?;
    let config = d.path().join("quark.toml");
    std::fs::write(&config, "")?;
    let t = Target { exe: dir.join("quark"), image: Some(image.clone()) };
    let on_image = build("0.3.0", 'a', 100);

    assert!(find(&url, UpdateChannel::Edge, &on_image).await?.0.is_none(), "no edge build yet, and no releases");

    gh.publish("0.3.0", &commit('b'), 200, &fake_quark("0.3.0", &commit('b'), 200, true), false);
    let b = install_edge(&url, &on_image, &t, &config).await?;
    assert!(b.is_commit(&commit('b')));
    assert_eq!(names(&dir), [".quark-update.json", "image", "quark"], "the image is what came before");
    assert_eq!(std::fs::read_to_string(image_id_path(&t.exe))?, install::sha256_file(&image)?);
    assert_eq!(select::choose(&dir, &image, &on_image, &config).await, (t.exe.clone(), None), "the entrypoint starts the update");
    install::started(&t.exe, &b);

    gh.publish("0.3.0", &commit('c'), 300, &fake_quark("0.3.0", &commit('c'), 300, true), false);
    let c = install_edge(&url, &b, &t, &config).await?;
    assert_eq!(std::fs::read(previous_path(&t.exe))?, fake_quark("0.3.0", &commit('b'), 200, true), "the build before is kept");
    assert_eq!(names(&dir), [".quark-update.json", "image", "quark", "quark.old"]);

    // A build that doesn't accept the config is refused before anything changes.
    gh.publish("0.3.0", &commit('d'), 400, &fake_quark("0.3.0", &commit('d'), 400, false), false);
    let e = install_edge(&url, &c, &t, &config).await.unwrap_err();
    assert!(e.to_string().contains("unknown key"), "{e}");
    // A tampered download is refused too.
    gh.publish("0.3.0", &commit('e'), 500, &fake_quark("0.3.0", &commit('e'), 500, true), true);
    let e = install_edge(&url, &c, &t, &config).await.unwrap_err();
    assert!(e.to_string().contains("checksum"), "{e}");
    // A binary that isn't the build it claims to be.
    gh.publish("0.3.0", &commit('f'), 600, &fake_quark("0.3.0", &commit('9'), 600, true), false);
    let e = install_edge(&url, &c, &t, &config).await.unwrap_err();
    assert!(e.to_string().contains("isn't the build of ffffff"), "{e}");
    assert_eq!(std::fs::read(&t.exe)?, fake_quark("0.3.0", &commit('c'), 300, true), "still the last good build");
    assert_eq!(names(&dir), [".quark-update.json", "image", "quark", "quark.old"], "nothing half-downloaded stays");

    // Never back to an older commit, whatever the edge release says.
    gh.publish("0.3.0", &commit('0'), 250, &fake_quark("0.3.0", &commit('0'), 250, true), false);
    assert!(find(&url, UpdateChannel::Edge, &c).await?.0.is_none());

    // The new build fails to start: the one before comes back.
    assert_eq!(install::roll_back(&t, &c)?, Some(t.exe.clone()));
    assert_eq!(std::fs::read(&t.exe)?, fake_quark("0.3.0", &commit('b'), 200, true));
    assert!(!previous_path(&t.exe).exists());
    Ok(())
}

#[tokio::test]
async fn admins_see_the_edge_build_and_the_commits_before_it() -> anyhow::Result<()> {
    let (gh, url) = FakeGitHub::start().await?;
    let me = quark::update::stamp::this();
    let next = format!("{:040x}", 0xfeed_u128);
    let time = me.time.unwrap_or(0) + 1000;
    gh.publish(&me.version.to_string(), &next, time, &fake_quark("x", &next, time, true), false);
    let cfg = format!("[update]\nauto = \"off\"\nchannel = \"edge\"\nreleases_url = \"{url}\"\n");
    let s = TestServer::start_with(Options { extra_config: cfg, ..Default::default() }).await?;
    let v = admin_ok(&s, json!({ "cmd": "update.check" })).await;
    assert_eq!(v["channel"], "edge");
    assert_eq!(v["latestBuild"]["commit"], json!(next));
    assert_eq!(v["latestBuild"]["time"], json!(time * 1000), "milliseconds, like every time in the API");
    if me.commit.is_some() {
        assert_eq!(v["commits"][0]["title"], "Make it faster");
    }
    assert!(v["installBlocked"].is_null() || v["installBlocked"].is_string());

    let p = admin_ok(&s, json!({ "cmd": "update.status" })).await;
    assert_eq!(p["phase"], "idle");
    assert_eq!(p["build"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(p["startedAt"].as_i64().is_some());
    Ok(())
}
