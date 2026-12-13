//! Windows setup artifacts. Downloading never registers a WSL distribution.
use crate::release;
use std::{
    error::Error,
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
pub const IMAGE_VERSION: &str = "2611.7.3";
pub const IMAGE_REPOSITORY: &str = "https://github.com/nix-community/NixOS-WSL";
const IMAGE_URL: &str =
    "https://github.com/nix-community/NixOS-WSL/releases/download/2611.7.3/nixos.wsl";
// Upstream images exceed the small configuration/CLI download limit.
const IMAGE_LIMIT: u64 = 2 * 1024 * 1024 * 1024;
const BUNDLE_LIMIT: u64 = 256 * 1024 * 1024;

pub struct Downloads {
    pub image: PathBuf,
    pub bundle: PathBuf,
}

pub fn bundle_url(version: &str) -> Result<String> {
    release::validate_version(version)?;
    Ok(format!(
        "{}/releases/download/bundle%2F{version}/builderkit-wsl-{version}.tar.gz",
        release::REPOSITORY_URL
    ))
}

pub fn prepare(root: &Path, version: &str) -> Result<Downloads> {
    prepare_with(root, version, release::download_with_limit)
}

fn prepare_with(
    root: &Path,
    version: &str,
    mut fetch: impl FnMut(&str, &Path, u64) -> Result<()>,
) -> Result<Downloads> {
    let url = bundle_url(version)?;
    // Validate the small bundle first, avoiding an unnecessary large image transfer
    // if that release has no WSL artifact yet.
    println!(
        "Downloading Builder Kit WSL bundle {version} from {}",
        release::REPOSITORY_URL
    );
    let bundle = retain_download(
        root,
        &root.join("releases").join(version).join("wsl.tar.gz"),
        &url,
        BUNDLE_LIMIT,
        &mut fetch,
        |path| {
            release::read_payload(path)?;
            Ok(())
        },
    )?;
    println!("Downloading NixOS-WSL {IMAGE_VERSION} from {IMAGE_REPOSITORY}");
    let image = retain_download(
        root,
        &root
            .join("installer")
            .join(format!("nixos-wsl-{IMAGE_VERSION}-x86_64.wsl")),
        IMAGE_URL,
        IMAGE_LIMIT,
        &mut fetch,
        validate_image,
    )?;
    Ok(Downloads { image, bundle })
}

fn retain_download(
    root: &Path,
    destination: &Path,
    url: &str,
    limit: u64,
    fetch: &mut impl FnMut(&str, &Path, u64) -> Result<()>,
    validate: impl FnOnce(&Path) -> Result<()>,
) -> Result<PathBuf> {
    fs::create_dir_all(root)?;
    let temporary = NamedTempFile::new_in(root)?;
    fetch(url, temporary.path(), limit)?;
    let size = fs::metadata(temporary.path())?.len();
    if size == 0 || size > limit {
        return Err("download is empty or exceeds its size limit".into());
    }
    validate(temporary.path())?;
    fs::create_dir_all(destination.parent().ok_or("download path has no parent")?)?;
    temporary.persist(destination)?;
    Ok(destination.to_owned())
}

fn validate_image(path: &Path) -> Result<()> {
    // The pinned upstream .wsl is a gzip-compressed root filesystem tar archive.
    // Inspect the first entry only: don't unpack a large filesystem on Windows.
    // WSL will validate/install the complete image during the subsequent stage.
    let decoder = flate2::read::GzDecoder::new(fs::File::open(path)?).take(1024 * 1024);
    let mut archive = tar::Archive::new(decoder);
    let entry = archive
        .entries()?
        .next()
        .ok_or("upstream image tar archive is empty")??;
    entry.path()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut tar = tar::Builder::new(gzip);
        for (name, bytes) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            header.set_size(bytes.len() as u64);
            header.set_cksum();
            tar.append_data(&mut header, name, *bytes).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }
    fn bundle() -> Vec<u8> {
        archive(&[
        ("flake.nix", b"# BEGIN BUILDER-KIT USER SETTINGS\n# END BUILDER-KIT USER SETTINGS\n# BEGIN BUILDER-KIT MANAGED IMPLEMENTATION"),
        ("flake.lock", b"{}"),
    ])
    }
    #[test]
    fn urls_are_explicit_and_platform_specific() {
        assert!(bundle_url("latest").is_err());
        assert!(bundle_url("../2026.09.0").is_err());
        assert!(
            bundle_url("2026.09.0")
                .unwrap()
                .ends_with("bundle%2F2026.09.0/builderkit-wsl-2026.09.0.tar.gz")
        );
        assert!(IMAGE_URL.contains(IMAGE_VERSION));
    }
    #[test]
    fn retains_downloads_only_without_installation_state() {
        let root = tempfile::tempdir().unwrap();
        let result = prepare_with(root.path(), "2026.09.0", |url, path, limit| {
            let bytes = if url == IMAGE_URL {
                assert_eq!(limit, IMAGE_LIMIT);
                archive(&[("etc/os-release", b"ID=nixos")])
            } else {
                bundle()
            };
            fs::write(path, bytes)?;
            Ok(())
        })
        .unwrap();
        assert!(result.image.is_file());
        assert!(result.bundle.is_file());
        assert!(!root.path().join("installation.yaml").exists());
        assert!(!root.path().join("wsl").exists());
        assert!(!root.path().join("nix").exists());
    }
    #[test]
    fn missing_bundle_stops_before_image_download() {
        let root = tempfile::tempdir().unwrap();
        let result = prepare_with(root.path(), "2026.09.0", |url, _, _| {
            assert_ne!(url, IMAGE_URL);
            Err("release not found".into())
        });
        assert!(result.is_err());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
    #[test]
    fn failed_image_does_not_replace_retained_image() {
        let root = tempfile::tempdir().unwrap();
        let image_dir = root.path().join("installer");
        fs::create_dir(&image_dir).unwrap();
        let old_image = image_dir.join(format!("nixos-wsl-{IMAGE_VERSION}-x86_64.wsl"));
        fs::write(&old_image, b"old image").unwrap();
        assert!(
            prepare_with(root.path(), "2026.09.0", |url, path, _| {
                fs::write(
                    path,
                    if url == IMAGE_URL {
                        b"not an image".to_vec()
                    } else {
                        bundle()
                    },
                )?;
                Ok(())
            })
            .is_err()
        );
        assert_eq!(fs::read(old_image).unwrap(), b"old image");
    }
}
