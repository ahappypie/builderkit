//! Independent CLI updates. Never invokes Nix or executes the downloaded binary.
use crate::{Confirmation, HostPlatform, Plan, installation::Installation, release};
use semver::Version;
use std::{
    error::Error,
    fs,
    io::{Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(clap::Args, Debug)]
pub struct Args {
    /// Exact kit `SemVer` release (for example 0.0.5). No latest resolution.
    #[arg(long, value_parser = validate_version)]
    version: String,
    /// Check release availability without downloading or changing files.
    #[arg(long, conflicts_with = "dry_run")]
    check: bool,
    /// Print the plan without downloads or changes.
    #[arg(long)]
    dry_run: bool,
    /// Accept Builder Kit's confirmation prompt.
    #[arg(long)]
    yes: bool,
}

fn validate_version(value: &str) -> std::result::Result<String, String> {
    Version::parse(value)
        .map_err(|_| "expected an explicit kit SemVer, such as 0.0.5 (not latest)".to_owned())?;
    Ok(value.to_owned())
}

fn binary_url(version: &str) -> Result<String> {
    validate_version(version)?;
    // SemVer permits '+' in build metadata; encode it as a URL path component.
    let version = version.replace('+', "%2B");
    Ok(format!(
        "{}/releases/download/kit%2F{version}/kit-darwin-aarch64",
        release::REPOSITORY_URL
    ))
}

pub fn run(platform: HostPlatform, args: &Args) -> Result<()> {
    if platform != HostPlatform::Macos {
        return Err("self-update currently supports only macOS ARM64".into());
    }
    crate::ensure_macos_architecture(std::env::consts::ARCH)?;
    let home = crate::home_dir()?;
    let root = home.join(".kit");
    let destination = home.join(".local/bin/kit");
    let mut manifest = Installation::load(&root)?
        .ok_or("expected ~/.kit/installation.yaml; complete setup before self-update")?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let requested = Version::parse(&args.version)?;
    let plan = Plan {
        title: "Builder Kit self-update plan",
        platform,
        lines: vec![
            format!("Running kit version: {current}; requested kit version: {requested}."),
            format!("Use kit releases from {}.", release::REPOSITORY_URL),
            if args.check {
                "Check release availability without downloading or changing files.".to_owned()
            } else {
                format!("Back up and atomically replace {}.", destination.display())
            },
            "Leave the configuration bundle and user preferences unchanged.".to_owned(),
            if args.check {
                "Leave the installation manifest unchanged.".to_owned()
            } else {
                "Record the installed CLI version in ~/.kit/installation.yaml after replacement."
                    .to_owned()
            },
        ],
        confirmation: if args.yes || args.check || args.dry_run {
            Confirmation::NotRequired
        } else {
            Confirmation::Standard
        },
    };
    print!("{}", plan.render());
    if args.dry_run {
        return Ok(());
    }
    ensure_not_downgrade(&requested, &current, manifest.status.cli_version.as_deref())?;
    // A downloaded bootstrap executable may be newer than the installed copy.
    if requested == current && manifest.status.cli_version.as_deref() == Some(args.version.as_str())
    {
        println!("kit {} is already installed.", args.version);
        return Ok(());
    }
    let url = binary_url(&args.version)?;
    if args.check {
        release::check_url_available(&url)?;
        println!("kit {} is available.", args.version);
        return Ok(());
    }
    if !args.yes && !crate::confirm_standard()? {
        return Err("self-update cancelled".into());
    }

    let old_status = manifest.status.cli_version.clone();
    let backup = replace_binary(&destination, &root, &url, release::download, || {
        manifest.status.cli_version = Some(args.version.clone());
        let result = manifest.save(&root);
        if result.is_err() {
            manifest.status.cli_version = old_status;
        }
        result
    })?;
    println!(
        "kit {} installed at {}. The next invocation uses the new binary.",
        args.version,
        destination.display()
    );
    println!(
        "Previous executable and manifest saved in {}.",
        backup.display()
    );
    Ok(())
}

fn ensure_not_downgrade(
    requested: &Version,
    running: &Version,
    installed: Option<&str>,
) -> Result<()> {
    if requested.cmp_precedence(running).is_lt()
        || installed
            .map(Version::parse)
            .transpose()?
            .is_some_and(|version| requested.cmp_precedence(&version).is_lt())
    {
        return Err("CLI downgrades are not supported".into());
    }
    Ok(())
}

fn replace_binary(
    destination: &Path,
    root: &Path,
    url: &str,
    fetch: impl FnOnce(&str, &Path) -> Result<()>,
    save_status: impl FnOnce() -> Result<()>,
) -> Result<std::path::PathBuf> {
    // Refuse symlinks: never replace a Nix-managed or otherwise redirected CLI.
    if !fs::symlink_metadata(destination)?.file_type().is_file() {
        return Err("installed kit must be a regular file, not a symlink".into());
    }
    let parent = destination
        .parent()
        .ok_or("kit destination has no parent")?;
    let mut staged = NamedTempFile::new_in(parent)?;
    fetch(url, staged.path())?;
    validate_binary(staged.path())?;
    crate::prepare_local_executable(staged.path())?;
    staged.as_file_mut().flush()?;
    staged.as_file().sync_all()?;

    let backups = root.join("backups");
    fs::create_dir_all(&backups)?;
    let backup = tempfile::Builder::new()
        .prefix("self-update-")
        .tempdir_in(backups)?;
    fs::copy(destination, backup.path().join("kit"))?;
    fs::copy(
        Installation::path(root),
        backup.path().join("installation.yaml"),
    )?;
    // Keep recovery files even if replacement or state persistence fails.
    let backup = backup.keep();
    staged.persist(destination)?;
    if let Err(error) = save_status() {
        let restore = (|| -> Result<()> {
            let mut old = NamedTempFile::new_in(parent)?;
            fs::copy(backup.join("kit"), old.path())?;
            old.as_file_mut().flush()?;
            old.as_file().sync_all()?;
            old.persist(destination)?;
            Ok(())
        })();
        return match restore {
            Ok(()) => Err(format!("could not record CLI version; restored previous executable: {error}").into()),
            Err(restore_error) => Err(format!("could not record CLI version: {error}; could not restore executable: {restore_error}; backup: {}", backup.display()).into()),
        };
    }
    Ok(backup)
}

fn validate_binary(path: &Path) -> Result<()> {
    // Sanity-check native Mach-O header; this is not signature verification.
    let mut header = [0_u8; 32];
    fs::File::open(path)?.read_exact(&mut header)?;
    if header[..4] != [0xcf, 0xfa, 0xed, 0xfe]
        || u32::from_le_bytes(header[4..8].try_into()?) != 0x0100_000c
        || u32::from_le_bytes(header[12..16].try_into()?) != 2
    {
        return Err("download is not an ARM64 macOS Mach-O executable".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    fn binary() -> Vec<u8> {
        let mut bytes = vec![0_u8; 64];
        bytes[..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
        bytes[4..8].copy_from_slice(&0x0100_000c_u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&2_u32.to_le_bytes());
        bytes
    }
    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("kit"), b"old binary").unwrap();
        fs::write(Installation::path(dir.path()), b"old manifest").unwrap();
        dir
    }
    #[test]
    fn explicit_semver_urls_and_cli() {
        for bad in ["latest", "../0.0.5", "kit/0.0.5", "1.2", "01.2.3"] {
            assert!(validate_version(bad).is_err());
        }
        assert!(
            binary_url("1.2.3-rc.1+build.2")
                .unwrap()
                .ends_with("kit%2F1.2.3-rc.1%2Bbuild.2/kit-darwin-aarch64")
        );
        assert!(
            crate::Cli::try_parse_from(["kit", "self-update", "--version", "0.0.5", "--dry-run"])
                .is_ok()
        );
        assert!(crate::Cli::try_parse_from(["kit", "self-update"]).is_err());
        assert!(
            crate::Cli::try_parse_from([
                "kit",
                "self-update",
                "--version",
                "0.0.5",
                "--check",
                "--dry-run"
            ])
            .is_err()
        );
    }
    #[test]
    fn prevents_downgrading_running_or_installed_binary() {
        let requested = Version::parse("0.0.5").unwrap();
        let old = Version::parse("0.0.4").unwrap();
        let newer = Version::parse("0.0.6").unwrap();
        assert!(ensure_not_downgrade(&requested, &old, Some("0.0.4")).is_ok());
        assert!(ensure_not_downgrade(&requested, &newer, Some("0.0.4")).is_err());
        assert!(ensure_not_downgrade(&requested, &old, Some("0.0.6")).is_err());
    }

    #[test]
    fn successful_replacement_retains_backup_without_touching_bundle() {
        let dir = fixture();
        fs::write(dir.path().join("flake.nix"), b"unchanged").unwrap();
        let backup = replace_binary(
            &dir.path().join("kit"),
            dir.path(),
            "unused",
            |_, path| {
                fs::write(path, binary())?;
                Ok(())
            },
            || Ok(()),
        )
        .unwrap();
        assert_eq!(fs::read(dir.path().join("kit")).unwrap(), binary());
        assert_eq!(fs::read(backup.join("kit")).unwrap(), b"old binary");
        assert_eq!(
            fs::read(backup.join("installation.yaml")).unwrap(),
            b"old manifest"
        );
        assert_eq!(
            fs::read(dir.path().join("flake.nix")).unwrap(),
            b"unchanged"
        );
    }
    #[test]
    fn download_and_validation_failure_leave_old_binary() {
        let dir = fixture();
        for failed_download in [false, true] {
            let result = replace_binary(
                &dir.path().join("kit"),
                dir.path(),
                "unused",
                |_, path| {
                    fs::write(path, b"invalid download")?;
                    if failed_download {
                        Err("interrupted".into())
                    } else {
                        Ok(())
                    }
                },
                || panic!("must not save status"),
            );
            assert!(result.is_err());
            assert_eq!(fs::read(dir.path().join("kit")).unwrap(), b"old binary");
        }
    }
    #[test]
    fn status_failure_restores_binary() {
        let dir = fixture();
        assert!(
            replace_binary(
                &dir.path().join("kit"),
                dir.path(),
                "unused",
                |_, path| {
                    fs::write(path, binary())?;
                    Ok(())
                },
                || Err("state write failed".into())
            )
            .is_err()
        );
        assert_eq!(fs::read(dir.path().join("kit")).unwrap(), b"old binary");
    }
    #[cfg(unix)]
    #[test]
    fn refuses_symlink_destination() {
        let dir = fixture();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path().join("kit"), &link).unwrap();
        assert!(
            replace_binary(
                &link,
                dir.path(),
                "unused",
                |_, _| panic!("no download"),
                || Ok(())
            )
            .is_err()
        );
    }
}
