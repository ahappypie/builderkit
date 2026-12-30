//! Independent Windows bundle and base-image downloads. Neither changes installation state.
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

pub fn download_bundle(root: &Path, version: &str) -> Result<PathBuf> {
    download_bundle_with(root, version, release::download_with_limit)
}

pub fn download_image(root: &Path) -> Result<PathBuf> {
    download_image_with(root, release::download_with_limit)
}

fn download_bundle_with(
    root: &Path,
    version: &str,
    mut fetch: impl FnMut(&str, &Path, u64) -> Result<()>,
) -> Result<PathBuf> {
    let url = bundle_url(version)?;
    println!(
        "Downloading Builder Kit WSL bundle {version} from {}",
        release::REPOSITORY_URL
    );
    retain_download(
        root,
        &root.join("releases").join(version).join("wsl.tar.gz"),
        &url,
        BUNDLE_LIMIT,
        &mut fetch,
        |path| {
            release::read_payload(path)?;
            Ok(())
        },
    )
}

fn download_image_with(
    root: &Path,
    mut fetch: impl FnMut(&str, &Path, u64) -> Result<()>,
) -> Result<PathBuf> {
    println!("Downloading NixOS-WSL {IMAGE_VERSION} from {IMAGE_REPOSITORY}");
    retain_download(
        root,
        &root
            .join("installer")
            .join(format!("nixos-wsl-{IMAGE_VERSION}-x86_64.wsl")),
        IMAGE_URL,
        IMAGE_LIMIT,
        &mut fetch,
        validate_image,
    )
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
        let mut fetch = |url: &str, path: &Path, limit: u64| -> Result<()> {
            let bytes = if url == IMAGE_URL {
                assert_eq!(limit, IMAGE_LIMIT);
                archive(&[("etc/os-release", b"ID=nixos")])
            } else {
                bundle()
            };
            fs::write(path, bytes)?;
            Ok(())
        };
        let bundle = download_bundle_with(root.path(), "2026.09.0", &mut fetch).unwrap();
        let image = download_image_with(root.path(), &mut fetch).unwrap();
        assert!(image.is_file());
        assert!(bundle.is_file());
        assert!(!root.path().join("installation.yaml").exists());
        assert!(!root.path().join("wsl").exists());
        assert!(!root.path().join("nix").exists());
    }
    #[test]
    fn missing_bundle_stops_before_image_download() {
        let root = tempfile::tempdir().unwrap();
        let result = download_bundle_with(root.path(), "2026.09.0", |url, _, _| {
            assert_ne!(url, IMAGE_URL);
            Err("release not found".into())
        });
        assert!(result.is_err());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
    #[test]
    fn bundle_and_base_image_downloads_are_independent() {
        let bundle_root = tempfile::tempdir().unwrap();
        let image_root = tempfile::tempdir().unwrap();
        let mut bundle_calls = 0;
        download_bundle_with(bundle_root.path(), "2026.09.0", |url, path, limit| {
            bundle_calls += 1;
            assert_eq!(url, bundle_url("2026.09.0").unwrap());
            assert_eq!(limit, BUNDLE_LIMIT);
            fs::write(path, bundle())?;
            Ok(())
        })
        .unwrap();
        assert_eq!(bundle_calls, 1);
        assert!(!bundle_root.path().join("installer").exists());
        let mut image_calls = 0;
        download_image_with(image_root.path(), |url, path, limit| {
            image_calls += 1;
            assert_eq!(url, IMAGE_URL);
            assert_eq!(limit, IMAGE_LIMIT);
            fs::write(path, archive(&[("etc/os-release", b"ID=nixos")]))?;
            Ok(())
        })
        .unwrap();
        assert_eq!(image_calls, 1);
        assert!(!image_root.path().join("releases").exists());
    }

    #[test]
    fn invalid_bundle_does_not_replace_retained_archive() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("releases/2026.09.0");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("wsl.tar.gz"), b"retained archive").unwrap();
        assert!(
            download_bundle_with(root.path(), "2026.09.0", |_, path, _| {
                fs::write(path, b"invalid gzip/tar")?;
                Ok(())
            })
            .is_err()
        );
        assert_eq!(
            fs::read(directory.join("wsl.tar.gz")).unwrap(),
            b"retained archive"
        );
    }

    #[test]
    fn failed_image_does_not_replace_retained_image() {
        let root = tempfile::tempdir().unwrap();
        let image_dir = root.path().join("installer");
        fs::create_dir(&image_dir).unwrap();
        let old_image = image_dir.join(format!("nixos-wsl-{IMAGE_VERSION}-x86_64.wsl"));
        fs::write(&old_image, b"old image").unwrap();
        assert!(
            download_image_with(root.path(), |url, path, _| {
                assert_eq!(url, IMAGE_URL);
                fs::write(path, b"not an image")?;
                Ok(())
            })
            .is_err()
        );
        assert_eq!(fs::read(old_image).unwrap(), b"old image");
    }
}
