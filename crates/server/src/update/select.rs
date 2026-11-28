//! `quark select-binary`: which binary the image's entrypoint (docker/entrypoint.sh) starts,
//! the image's own or an update installed on the data volume. The volume's runs only when it
//! was installed over this very image, runs, accepts the config, and isn't older. Anything
//! else, the image's runs: deploying another image always decides the version.

use std::path::{Path, PathBuf};

use super::install::{self, image_id_path, marker_path, previous_path};
use super::stamp::{self, Build};

/// The binary to run and, when it is the image's although the volume holds one, why.
pub async fn choose(dir: &Path, image: &Path, image_build: &Build, config: &Path) -> (PathBuf, Option<String>) {
    let vol = dir.join("quark");
    if !vol.exists() {
        return (image.to_path_buf(), None);
    }
    match usable(&vol, image, image_build, config).await {
        Ok(()) => (vol, None),
        Err((why, remove)) => {
            if remove {
                for p in [vol.clone(), previous_path(&vol), image_id_path(&vol), marker_path(&vol)] {
                    let _ = std::fs::remove_file(p);
                }
            }
            (image.to_path_buf(), Some(why))
        }
    }
}

/// Why the volume's binary can't run, and whether it should go.
async fn usable(vol: &Path, image: &Path, image_build: &Build, config: &Path) -> Result<(), (String, bool)> {
    let (img, idp) = (image.to_path_buf(), image_id_path(vol));
    let same_image = tokio::task::spawn_blocking(move || {
        let installed_over = std::fs::read_to_string(idp).ok()?;
        Some(install::sha256_file(&img).ok()? == installed_over.trim())
    })
    .await
    .ok()
    .flatten()
    .unwrap_or(false);
    if !same_image {
        return Err(("a different image was deployed, so it runs instead of the update on the volume".into(), true));
    }
    let Some(b) = install::build_of(vol).await else {
        return Err(("the update on the volume doesn't run".into(), false));
    };
    if stamp::newer(image_build, &b) {
        return Err((format!("the image ({}) is newer than the update on the volume ({})", image_build.label(), b.label()), true));
    }
    if let Err(e) = install::check_binary(vol, &b, config).await {
        return Err((format!("the update on the volume failed its check: {e}"), false));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(p: &Path, version: &str, commit: char, time: i64) {
        let info = format!(r#"{{"version":"{version}","commit":"{}","time":{time},"channel":"edge"}}"#, commit.to_string().repeat(40));
        let body = format!("#!/bin/sh\ncase \"$1\" in --version) echo 'quark {version}';; build-info) echo '{info}';; esac\nexit 0\n");
        std::fs::write(p, body).unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn build(v: &str, c: char, t: i64) -> Build {
        Build { version: v.parse().unwrap(), commit: Some(c.to_string().repeat(40)), time: Some(t), channel: stamp::Channel::Edge }
    }

    #[tokio::test]
    async fn the_volume_runs_only_over_its_own_image_and_never_when_older() {
        let d = tempfile::tempdir().unwrap();
        let image = d.path().join("image");
        std::fs::write(&image, b"image v1").unwrap();
        let dir = d.path().join("bin");
        std::fs::create_dir(&dir).unwrap();
        let cfg = Path::new("");
        let img_build = build("0.3.0", 'a', 100);

        assert_eq!(choose(&dir, &image, &img_build, cfg).await, (image.clone(), None), "nothing installed");

        let vol = dir.join("quark");
        script(&vol, "0.3.0", 'b', 200);
        std::fs::write(image_id_path(&vol), install::sha256_file(&image).unwrap()).unwrap();
        assert_eq!(choose(&dir, &image, &img_build, cfg).await, (vol.clone(), None), "a newer commit over this image");

        let (bin, why) = choose(&dir, &image, &build("0.3.0", 'c', 300), cfg).await;
        assert_eq!(bin, image);
        assert!(why.unwrap().contains("newer than the update"));
        assert!(!vol.exists(), "an older update is cleared away");

        script(&vol, "0.3.0", 'b', 200);
        std::fs::write(image_id_path(&vol), install::sha256_file(&image).unwrap()).unwrap();
        std::fs::write(&image, b"image v2").unwrap();
        let (bin, why) = choose(&dir, &image, &img_build, cfg).await;
        assert_eq!(bin, image);
        assert!(why.unwrap().contains("different image"), "a redeploy wins");
        assert!(!vol.exists());

        std::fs::write(&vol, b"not a program").unwrap();
        std::fs::set_permissions(&vol, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(image_id_path(&vol), install::sha256_file(&image).unwrap()).unwrap();
        let (bin, why) = choose(&dir, &image, &img_build, cfg).await;
        assert_eq!(bin, image);
        assert!(why.unwrap().contains("doesn't run"));
    }
}
