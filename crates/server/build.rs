//! Embeds the dashboard UI (`web/dist`, built with `npm ci && npm run build` in `web/`) into the
//! binary, gzipped once here so serving it costs nothing. Without a build, the dashboard serves a
//! short page saying so; `cargo build` never needs node. After building the UI for the first
//! time, `touch crates/server/build.rs` (or set `QUARK_WEB_DIST`) so Cargo picks it up.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

const MAX_FILES: usize = 4_000;
const MAX_TOTAL: u64 = 64 << 20;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=QUARK_WEB_DIST");
    let target = std::env::var("TARGET").unwrap_or_default();
    println!("cargo:rustc-env=QUARK_TARGET={target}");

    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    stamp(&manifest);
    let dist = std::env::var_os("QUARK_WEB_DIST").map(PathBuf::from).unwrap_or_else(|| manifest.join("../../web/dist"));
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default());
    let mut files = Vec::new();
    if dist.join("index.html").is_file() {
        println!("cargo:rerun-if-changed={}", dist.display());
        collect(&dist, &dist, &mut files);
        files.sort();
    }
    let total: u64 = files.iter().filter_map(|(_, p)| std::fs::metadata(p).ok()).map(|m| m.len()).sum();
    if files.len() > MAX_FILES || total > MAX_TOTAL {
        panic!("web/dist has {} files, {total} bytes: more than a dashboard should be", files.len());
    }

    let gz_dir = out.join("dashboard-gz");
    let _ = std::fs::create_dir_all(&gz_dir);
    let mut code = String::from("pub(crate) static FILES: &[Asset] = &[\n");
    for (i, (rel, path)) in files.iter().enumerate() {
        let data = std::fs::read(path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
        let crc = crc32fast::hash(&data);
        let etag = format!("\"{crc:08x}-{:x}\"", data.len());
        let gz = gzip(&data, crc);
        let gz_ref = if compressible(rel) && gz.len() + 64 < data.len() {
            let p = gz_dir.join(format!("{i}.gz"));
            std::fs::write(&p, &gz).unwrap_or_else(|e| panic!("writing {}: {e}", p.display()));
            format!("Some(include_bytes!({:?}))", p.display().to_string())
        } else {
            "None".into()
        };
        let _ = writeln!(
            code,
            "    Asset {{ path: {rel:?}, body: include_bytes!({:?}), gzip: {gz_ref}, mime: {:?}, etag: {etag:?} }},",
            path.display().to_string(),
            mime(rel)
        );
    }
    code.push_str("];\n");
    let dest = out.join("dashboard_assets.rs");
    let mut f = std::fs::File::create(&dest).unwrap_or_else(|e| panic!("writing {}: {e}", dest.display()));
    f.write_all(code.as_bytes()).unwrap_or_else(|e| panic!("writing {}: {e}", dest.display()));
}

/// What the binary knows about its own build (`quark build-info`, crates/server/src/update):
/// the commit, its time and the track it was built for. CI sets `QUARK_COMMIT`,
/// `QUARK_COMMIT_TIME` and `QUARK_BUILD_CHANNEL`; a local build asks git, and is a `dev` build.
fn stamp(manifest: &Path) {
    for k in ["QUARK_COMMIT", "QUARK_COMMIT_TIME", "QUARK_BUILD_CHANNEL"] {
        println!("cargo:rerun-if-env-changed={k}");
    }
    let env = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let root = manifest.join("../..");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").arg("-C").arg(&root).args(args).output().ok()?;
        let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
        (out.status.success() && !s.is_empty()).then_some(s)
    };
    let from_ci = env("QUARK_COMMIT").is_some();
    let commit =
        env("QUARK_COMMIT").or_else(|| git(&["rev-parse", "HEAD"])).filter(|c| c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit()));
    let time = if from_ci { env("QUARK_COMMIT_TIME") } else { commit.as_ref().and_then(|_| git(&["show", "-s", "--format=%ct", "HEAD"])) }
        .filter(|t| t.parse::<u64>().is_ok());
    let channel = env("QUARK_BUILD_CHANNEL").filter(|c| matches!(c.as_str(), "stable" | "edge")).unwrap_or_else(|| "dev".into());
    if !from_ci {
        // A missing path would rerun this on every build, so only files that exist are named.
        let branch = git(&["symbolic-ref", "-q", "HEAD"]);
        for name in std::iter::once("HEAD".to_string()).chain(branch) {
            if let Some(p) = git(&["rev-parse", "--git-path", &name]) {
                let p = if Path::new(&p).is_absolute() { PathBuf::from(p) } else { root.join(p) };
                if p.is_file() {
                    println!("cargo:rerun-if-changed={}", p.display());
                }
            }
        }
    }
    println!("cargo:rustc-env=QUARK_COMMIT={}", commit.map(|c| c.to_ascii_lowercase()).unwrap_or_default());
    println!("cargo:rustc-env=QUARK_COMMIT_TIME={}", time.unwrap_or_default());
    println!("cargo:rustc-env=QUARK_BUILD_CHANNEL={channel}");
}

/// Regular files under `dir`, as (path relative to `root` with `/`, full path). Hidden files and
/// symlinks are left out.
fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(ft) = e.file_type() else { continue };
        if name.starts_with('.') || ft.is_symlink() {
            continue;
        }
        let path = e.path();
        if ft.is_dir() {
            collect(root, &path, out);
        } else if ft.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if rel.chars().all(|c| !c.is_control()) {
                out.push((rel, path));
            }
        }
    }
}

fn ext(rel: &str) -> &str {
    rel.rsplit_once('.').map_or("", |(_, e)| e)
}

fn mime(rel: &str) -> &'static str {
    match ext(rel).to_ascii_lowercase().as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn compressible(rel: &str) -> bool {
    matches!(
        ext(rel).to_ascii_lowercase().as_str(),
        "html" | "js" | "mjs" | "css" | "json" | "map" | "webmanifest" | "svg" | "txt" | "ico" | "wasm" | "ttf" | "otf"
    )
}

/// RFC 1952: a fixed header, the deflate stream, then CRC-32 and size.
fn gzip(data: &[u8], crc: u32) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 2, 3];
    out.extend(miniz_oxide::deflate::compress_to_vec(data, 10));
    out.extend(crc.to_le_bytes());
    out.extend((data.len() as u32).to_le_bytes());
    out
}
