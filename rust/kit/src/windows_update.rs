//! Bundle updates in the existing WSL distribution; never downloads an image.
use crate::{
    Confirmation, HostPlatform, Plan, UpdateArgs,
    installation::{Installation, WslStage},
    windows::{self, HostRunner, Runner},
    windows_download,
    windows_provision::{
        command, install_files, live_command, rebuild, restore_files_from, transfer,
        validate_target, verify_student,
    },
};
use std::{
    error::Error,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const UPDATE_ROOT: &str = "/etc/nixos.builderkit-updates";
const FINAL: &str = "path:/etc/nixos#x86_64-linux";
const IDENTITY: &str = "c: { uid = c.users.users.${c.wsl.defaultUser}.uid; home = c.users.users.${c.wsl.defaultUser}.home; }";

pub fn run(args: &UpdateArgs) -> Result<()> {
    windows::qualify_host()?;
    run_with(
        &HostRunner,
        &windows::kit_root()?,
        args,
        windows_download::download_bundle,
        |version| crate::release::check_url_available(&windows_download::bundle_url(version)?),
        crate::confirm_standard,
    )
}

fn run_with(
    runner: &impl Runner,
    root: &Path,
    args: &UpdateArgs,
    mut download: impl FnMut(&Path, &str) -> Result<PathBuf>,
    mut check: impl FnMut(&str) -> Result<()>,
    mut confirm: impl FnMut() -> Result<bool>,
) -> Result<()> {
    crate::release::validate_version(&args.version)?;
    let original = fs::read(Installation::path(root))?;
    let manifest = Installation::parse(std::str::from_utf8(&original)?)?;
    validate_manifest(&manifest)?;
    let installed = manifest
        .status
        .bundle_version
        .as_deref()
        .ok_or("missing installed bundle version")?;
    if args.version != installed && !crate::calver_gt(&args.version, installed) {
        return Err("requested bundle is not newer than the installed version; Windows downgrades are not supported".into());
    }
    windows::ensure_ready(runner)?;
    windows::verify_owned_distribution(runner, root)?;
    verify_identity(runner, &manifest)?;
    print!("{}", plan(args, installed).render());
    if args.dry_run {
        return Ok(());
    }
    if args.version == installed {
        println!("Builder Kit {} is already installed.", args.version);
        return Ok(());
    }
    if args.check {
        check(&args.version)?;
        println!("Builder Kit WSL bundle {} is available.", args.version);
        return Ok(());
    }
    if !args.yes && !confirm()? {
        return Err("update cancelled; nothing was changed".into());
    }
    let _lock = UpdateLock::acquire(root)?;
    if fs::read(Installation::path(root))? != original {
        return Err("installation manifest changed while reviewing the plan; rerun update".into());
    }
    let bundle = download(root, &args.version)?;
    let payload = crate::release::read_payload(&bundle)?;
    let candidate = Files {
        flake: crate::replace_user_settings_block(&payload.flake, &manifest.render_settings()?)?
            .into_bytes(),
        lock: payload.lock.into_bytes(),
    };
    apply(runner, root, args, manifest, &original, &candidate)
}

fn validate_manifest(manifest: &Installation) -> Result<()> {
    if manifest.spec.platform != "windows"
        || !manifest.status.managed
        || manifest.status.bundle_version.is_none()
        || !manifest
            .status
            .wsl
            .as_ref()
            .is_some_and(|w| w.distribution == windows::DISTRO && w.stage == WslStage::Complete)
    {
        return Err("Windows updates require a completed, managed Builder Kit installation".into());
    }
    Ok(())
}
fn verify_identity(runner: &impl Runner, manifest: &Installation) -> Result<()> {
    let (name, user) = manifest
        .spec
        .users
        .first_key_value()
        .ok_or("missing student account")?;
    verify_student(runner, name, user.home_directory.to_str().ok_or("invalid Linux home")?)
        .map_err(|error| format!("student account does not match the manifest; username/home migrations are not supported: {error}").into())
}

fn plan(args: &UpdateArgs, installed: &str) -> Plan {
    let lines = if args.version == installed {
        vec![format!(
            "Bundle {installed} is already installed; no update is needed."
        )]
    } else if args.check {
        vec![format!(
            "Check availability of WSL bundle {} without downloading or changing files.",
            args.version
        )]
    } else {
        let mut lines = vec![
            format!("Update the existing builderkit distribution from bundle {installed} to {}.", args.version),
            "Download only the flake bundle, not the base image; regenerate preferences from installation.yaml.".into(),
            "Back up the Windows and Linux flake files and manifest under unique per-update paths.".into(),
            "Stage and evaluate the final configuration with its supplied lockfile. Username/home changes are not supported.".into(),
        ];
        if args.no_activate {
            lines.push(
                "Stop after validation; leave active files and installed bundle status unchanged."
                    .into(),
            );
        } else {
            lines.push("Activate the final target, verify normal student launch, and then record the installed version. Save your work before proceeding.".into());
            if !args.no_gc {
                lines.push("Run Nix garbage collection after successful activation; retain previous system generations.".into());
            }
            lines.push("Do not recreate or automatically terminate WSL. Boot-time changes may need a later restart of builderkit only.".into());
        }
        lines
    };
    Plan {
        title: "Builder Kit Windows update plan",
        platform: HostPlatform::Windows,
        lines,
        confirmation: if args.yes || args.check || args.dry_run || args.version == installed {
            Confirmation::NotRequired
        } else {
            Confirmation::Standard
        },
    }
}

#[derive(PartialEq, Eq)]
struct Files {
    flake: Vec<u8>,
    lock: Vec<u8>,
}
impl Files {
    fn read_host(directory: &Path) -> Result<Self> {
        Ok(Self {
            flake: fs::read(directory.join("flake.nix"))?,
            lock: fs::read(directory.join("flake.lock"))?,
        })
    }
    fn read_linux(runner: &impl Runner, directory: &str) -> Result<Self> {
        Ok(Self {
            flake: command(
                runner,
                "/run/current-system/sw/bin/cat",
                &[&format!("{directory}/flake.nix")],
            )?
            .stdout,
            lock: command(
                runner,
                "/run/current-system/sw/bin/cat",
                &[&format!("{directory}/flake.lock")],
            )?
            .stdout,
        })
    }
    fn write_host(&self, directory: &Path) -> Result<()> {
        crate::write_atomically(&directory.join("flake.nix"), &self.flake)?;
        crate::write_atomically(&directory.join("flake.lock"), &self.lock)
    }
    fn transfer(&self, runner: &impl Runner, directory: &str) -> Result<()> {
        transfer(runner, &format!("{directory}/flake.nix"), &self.flake)?;
        transfer(runner, &format!("{directory}/flake.lock"), &self.lock)
    }
}

struct Snapshot {
    host: Files,
    linux: Files,
}
struct Transaction {
    host: PathBuf,
    linux: String,
}
impl Transaction {
    fn create(root: &Path) -> Result<Self> {
        let backups = root.join("backups");
        fs::create_dir_all(&backups)?;
        let directory = tempfile::Builder::new()
            .prefix("update-")
            .tempdir_in(backups)?
            .keep();
        let name = directory
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("invalid update directory name")?;
        let linux = format!("{UPDATE_ROOT}/{name}");
        Ok(Self {
            host: directory,
            linux,
        })
    }
    fn stage(
        &self,
        runner: &impl Runner,
        snapshot: &Snapshot,
        original: &[u8],
        candidate: &Files,
    ) -> Result<()> {
        for name in ["host", "linux", "candidate"] {
            fs::create_dir(self.host.join(name))?;
        }
        snapshot.host.write_host(&self.host.join("host"))?;
        snapshot.linux.write_host(&self.host.join("linux"))?;
        fs::write(self.host.join("installation.yaml"), original)?;
        candidate.write_host(&self.host.join("candidate"))?;
        command(
            runner,
            "/run/current-system/sw/bin/install",
            &["-d", "-m", "0700", UPDATE_ROOT],
        )?;
        command(
            runner,
            "/run/current-system/sw/bin/mkdir",
            &[
                "--mode=0700",
                &self.linux,
                &self.backup(),
                &self.candidate(),
            ],
        )?;
        for name in ["flake.nix", "flake.lock"] {
            command(
                runner,
                "/run/current-system/sw/bin/cp",
                &[
                    "-a",
                    &format!("/etc/nixos/{name}"),
                    &format!("{}/{name}", self.backup()),
                ],
            )?;
        }
        if Files::read_linux(runner, &self.backup())? != snapshot.linux {
            return Err(
                "Linux configuration changed during backup; active files were not replaced".into(),
            );
        }
        candidate.transfer(runner, &self.candidate())
    }
    fn backup(&self) -> String {
        format!("{}/backup", self.linux)
    }
    fn candidate(&self) -> String {
        format!("{}/candidate", self.linux)
    }
}

fn apply(
    runner: &impl Runner,
    root: &Path,
    args: &UpdateArgs,
    mut manifest: Installation,
    original: &[u8],
    candidate: &Files,
) -> Result<()> {
    // Downloads may take a while: recheck ownership and preferences before any
    // Linux staging writes, not just immediately before activation.
    windows::verify_owned_distribution(runner, root)?;
    verify_identity(runner, &manifest)?;
    if fs::read(Installation::path(root))? != original {
        return Err("preferences changed during download; rerun update".into());
    }
    let snapshot = Snapshot {
        host: Files::read_host(&root.join("nix"))?,
        linux: Files::read_linux(runner, "/etc/nixos")?,
    };
    let transaction = Transaction::create(root)?;
    let staged = transaction
        .stage(runner, &snapshot, original, candidate)
        .and_then(|()| validate_candidate(runner, &transaction.candidate(), &manifest));
    if let Err(error) = staged {
        return Err(format!("candidate staging/validation failed: {error}. Active files were not replaced. Backups/candidate: {} and {}", transaction.host.display(), transaction.linux).into());
    }
    if args.no_activate {
        println!(
            "Update validated without activation; active files and installed version are unchanged. Candidate: {} and {}",
            transaction.host.join("candidate").display(),
            transaction.candidate()
        );
        return Ok(());
    }
    windows::verify_owned_distribution(runner, root)?;
    verify_identity(runner, &manifest)?;
    if fs::read(Installation::path(root))? != original
        || Files::read_host(&root.join("nix"))? != snapshot.host
        || Files::read_linux(runner, "/etc/nixos")? != snapshot.linux
    {
        return Err("configuration or manifest changed during validation; refusing to overwrite concurrent changes".into());
    }
    let mut status_write_attempted = false;
    let activation = (|| -> Result<()> {
        install_files(runner, &transaction.candidate())?;
        rebuild(runner, "switch", FINAL)?;
        verify_identity(runner, &manifest)?;
        if fs::read(Installation::path(root))? != original
            || Files::read_host(&root.join("nix"))? != snapshot.host
        {
            return Err("host configuration or preferences changed during activation; refusing to overwrite them".into());
        }
        candidate.write_host(&root.join("nix"))?;
        manifest.status.bundle_version = Some(args.version.clone());
        if fs::read(Installation::path(root))? != original {
            return Err(
                "preferences changed before status commit; refusing to overwrite them".into(),
            );
        }
        status_write_attempted = true;
        manifest.save(root)
    })();
    if let Err(error) = activation {
        let restoration = restore(
            runner,
            root,
            &transaction,
            &snapshot,
            original,
            candidate,
            status_write_attempted.then_some(&manifest),
        );
        return Err(format!("update failed: {error}. {} Backups: {} and {}. File restoration is not system rollback; activation may be partial. Root recovery: wsl.exe --distribution builderkit --user root. Inspect NixOS generations before considering nixos-rebuild switch --rollback.",
            match restoration { Ok(()) => "Previous configuration files and manifest restored.".to_owned(), Err(error) => format!("Restoration also failed: {error}. Inspect backups before retrying.") },
            transaction.host.display(), transaction.linux).into());
    }
    if !args.no_gc
        && let Err(error) = live_command(runner, "/run/current-system/sw/bin/nix-store", &["--gc"])
    {
        eprintln!("warning: garbage collection failed after successful update: {error}");
    }
    println!(
        "Builder Kit updated to {}. Backups: {} and {}.",
        args.version,
        transaction.host.display(),
        transaction.linux
    );
    println!(
        "For boot-time changes, save your work and restart only builderkit when convenient. kit did not terminate any distributions."
    );
    Ok(())
}

#[derive(serde::Deserialize)]
struct Identity {
    uid: u32,
    home: String,
}

fn validate_candidate(
    runner: &impl Runner,
    directory: &str,
    manifest: &Installation,
) -> Result<()> {
    let (name, user) = manifest
        .spec
        .users
        .first_key_value()
        .ok_or("missing student")?;
    let target = format!("path:{directory}#nixosConfigurations.x86_64-linux");
    validate_target(runner, &target, name)?;
    let identity = command(
        runner,
        "/run/current-system/sw/bin/nix",
        &[
            "--extra-experimental-features",
            "nix-command flakes",
            "eval",
            "--no-update-lock-file",
            "--json",
            &format!("{target}.config"),
            "--apply",
            IDENTITY,
        ],
    )?;
    let identity: Identity = serde_json::from_slice(&identity.stdout)?;
    if identity.uid != 1001 || Some(identity.home.as_str()) != user.home_directory.to_str() {
        return Err(
            "candidate changes the student UID/home; account migrations are not supported".into(),
        );
    }
    Ok(())
}

fn restore(
    runner: &impl Runner,
    root: &Path,
    transaction: &Transaction,
    snapshot: &Snapshot,
    original: &[u8],
    candidate: &Files,
    attempted_status: Option<&Installation>,
) -> Result<()> {
    let mut errors = Vec::new();
    if let Err(error) = restore_files_from(runner, &transaction.backup()) {
        errors.push(error.to_string());
    }
    let status = attempted_status.map(serde_yaml_ng::to_string).transpose()?;
    for (path, original, proposed) in [
        (
            root.join("nix/flake.nix"),
            snapshot.host.flake.as_slice(),
            Some(candidate.flake.as_slice()),
        ),
        (
            root.join("nix/flake.lock"),
            snapshot.host.lock.as_slice(),
            Some(candidate.lock.as_slice()),
        ),
        (
            Installation::path(root),
            original,
            status.as_deref().map(str::as_bytes),
        ),
    ] {
        match fs::read(&path) {
            Ok(contents) if contents == original => (),
            Ok(contents) if proposed == Some(contents.as_slice()) => {
                if let Err(error) = crate::write_atomically(&path, original) {
                    errors.push(format!("{}: {error}", path.display()));
                }
            }
            _ => errors.push(format!(
                "{} changed outside this update; concurrent edits were retained",
                path.display()
            )),
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; ").into())
    }
}

struct UpdateLock {
    path: PathBuf,
    file: Option<fs::File>,
}
impl UpdateLock {
    fn acquire(root: &Path) -> Result<Self> {
        let path = root.join("update.lock");
        let file = fs::OpenOptions::new().write(true).create_new(true).open(&path)
            .map_err(|error| format!("cannot acquire update lock {}: {error}. Another update may be running; a crashed update may require manual lock recovery", path.display()))?;
        let mut lock = Self {
            path,
            file: Some(file),
        };
        writeln!(
            lock.file.as_mut().ok_or("missing lock handle")?,
            "{}",
            std::process::id()
        )?;
        Ok(lock)
    }
}
#[cfg(test)]
#[path = "windows_update_tests.rs"]
mod tests;

impl Drop for UpdateLock {
    fn drop(&mut self) {
        drop(self.file.take());
        if let Err(error) = fs::remove_file(&self.path) {
            eprintln!(
                "warning: could not release update lock {}: {error}",
                self.path.display()
            );
        }
    }
}
