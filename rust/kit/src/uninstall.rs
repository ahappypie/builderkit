//! Explicit, destructive environment removal. Never removes the running kit binary.
use crate::{
    Confirmation, HostPlatform, Plan,
    installation::{Installation, WslStage},
    windows::{DISTRO, HostRunner, Runner, decode_output},
};
use std::{
    env,
    error::Error,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const RECEIPT: &str = "/nix/receipt.json";
const CURRENT_SYSTEM: &str = "/run/current-system";

#[derive(clap::Args, Debug)]
pub struct Args {
    /// Inspect and print removal steps without changing the machine.
    #[arg(long)]
    pub dry_run: bool,
    /// Skip Builder Kit's destructive confirmation, not the Nix installer's prompts.
    #[arg(long)]
    pub yes: bool,
}

struct Removal {
    program: String,
    arguments: Vec<String>,
    manifest: Installation,
    receipt: Option<PathBuf>,
    darwin: Option<DarwinCleanup>,
}

struct DarwinCleanup {
    uninstaller: String,
    current_system: PathBuf,
}

pub fn run(platform: HostPlatform, args: &Args) -> Result<()> {
    let variable = match platform {
        HostPlatform::Macos => {
            crate::ensure_macos_architecture(env::consts::ARCH)?;
            "HOME"
        }
        HostPlatform::Windows => "USERPROFILE",
        HostPlatform::Unsupported => {
            return Err("uninstall is supported only on macOS and Windows".into());
        }
    };
    let home = env::var_os(variable)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or("home directory is not set")?;
    if !home.is_absolute() {
        return Err("home directory must be absolute".into());
    }
    let root = home.join(".kit");
    let runner = HostRunner;
    let removal = prepare(&runner, platform, &root, Path::new(RECEIPT))?;
    print!("{}", plan(platform, args).render());
    if args.dry_run {
        return Ok(());
    }
    if !args.yes {
        io::stdout().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if !confirmed(&answer) {
            return Err("uninstall cancelled; nothing was removed".into());
        }
    }
    let binary = env::current_exe()?;
    execute(&runner, removal, &root)?;
    println!("{}", binary_removal(platform, &binary)?);
    println!(
        "Host-side .kit configuration, cached downloads, and installation manifest were retained."
    );
    Ok(())
}

fn prepare(
    runner: &impl Runner,
    platform: HostPlatform,
    root: &Path,
    receipt: &Path,
) -> Result<Removal> {
    prepare_with_current_system(runner, platform, root, receipt, Path::new(CURRENT_SYSTEM))
}

fn prepare_with_current_system(
    runner: &impl Runner,
    platform: HostPlatform,
    root: &Path,
    receipt: &Path,
    current_system: &Path,
) -> Result<Removal> {
    let manifest = Installation::load(root)?
        .ok_or("no Builder Kit installation manifest found; refusing environment removal")?;
    let mut darwin = None;
    let (program, arguments) = match platform {
        HostPlatform::Macos => {
            if manifest.spec.platform != "darwin" {
                return Err("installation manifest is not for Darwin".into());
            }
            let installer = cached_installer(root, receipt)?;
            darwin = darwin_cleanup(current_system)?;
            (
                "/usr/bin/sudo".into(),
                vec![
                    path_text(&installer)?,
                    "uninstall".into(),
                    path_text(receipt)?,
                ],
            )
        }
        HostPlatform::Windows => {
            if manifest.spec.platform != "windows" || manifest.status.wsl.is_none() {
                return Err(
                    "installation manifest does not identify a Builder Kit WSL installation".into(),
                );
            }
            crate::windows::verify_owned_distribution(runner, root)?;
            ("wsl.exe".into(), vec!["--unregister".into(), DISTRO.into()])
        }
        HostPlatform::Unsupported => return Err("unsupported uninstall platform".into()),
    };
    Ok(Removal {
        program,
        arguments,
        manifest,
        receipt: (platform == HostPlatform::Macos).then(|| receipt.to_owned()),
        darwin,
    })
}

fn path_present(path: &Path) -> Result<bool> {
    // Unlike exists(), count a dangling system symlink as an incomplete teardown.
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn darwin_cleanup(current_system: &Path) -> Result<Option<DarwinCleanup>> {
    if !path_present(current_system)? {
        // Nix-only/partial setup, or a previous attempt already removed Darwin.
        return Ok(None);
    }
    let uninstaller = current_system.join("sw/bin/darwin-uninstaller");
    let resolved = uninstaller.canonicalize().map_err(|error| format!(
        "nix-darwin appears installed but its local uninstaller is unavailable at {}: {error}; refusing to remove Nix first. See https://github.com/nix-darwin/nix-darwin#uninstalling",
        uninstaller.display()
    ))?;
    executable_file(&resolved, "local nix-darwin uninstaller")?;
    // Resolve the executable before it removes /run/current-system itself.
    Ok(Some(DarwinCleanup {
        uninstaller: path_text(&resolved)?,
        current_system: current_system.to_owned(),
    }))
}

fn executable_file(path: &Path, description: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(format!("{description} must be a regular file, not a symlink").into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(format!("{description} is not executable; refusing uninstall").into());
        }
    }
    Ok(())
}

fn cached_installer(root: &Path, receipt: &Path) -> Result<PathBuf> {
    // Select the retained version that created this installation, not whatever
    // installer version happens to be pinned by the current kit executable.
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(receipt).map_err(|error| {
            format!("cannot read Nix installer receipt: {error}; refusing uninstall")
        })?)?;
    let version = receipt
        .get("version")
        .and_then(serde_json::Value::as_str)
        .ok_or("Nix receipt has no installer version")?;
    semver::Version::parse(version).map_err(|_| "invalid installer version in Nix receipt")?;
    let installer = root
        .join("installer")
        .join(format!("nix-installer-{version}-aarch64-darwin"));
    let metadata = fs::symlink_metadata(&installer)
        .map_err(|error| format!("matching cached Nix installer is unavailable at {}: {error}; no download or fallback will be attempted", installer.display()))?;
    if !metadata.file_type().is_file() {
        return Err("cached Nix installer must be a regular file, not a symlink".into());
    }
    executable_file(&installer, "cached Nix installer")?;
    Ok(installer)
}

fn path_text(path: &Path) -> Result<String> {
    Ok(path
        .to_str()
        .ok_or("uninstall paths must be Unicode")?
        .to_owned())
}

fn execute(runner: &impl Runner, mut removal: Removal, root: &Path) -> Result<()> {
    if let Some(darwin) = &removal.darwin {
        let output = runner.live("/usr/bin/sudo", &[&darwin.uninstaller])?;
        check_success("remove nix-darwin before uninstalling Nix", &output)?;
        if path_present(&darwin.current_system)? {
            return Err("nix-darwin current-system path remains; refusing to remove Nix. Installation status was not changed".into());
        }
    }
    let args = removal
        .arguments
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let result = runner.live(&removal.program, &args)?;
    check_success("remove development environment", &result)?;
    if let Some(receipt) = &removal.receipt {
        // The upstream installer may exit successfully when its user declines.
        // Do not claim removal merely because its exit status was zero.
        if receipt.try_exists()? {
            return Err("Nix installer receipt still exists (uninstall may have been cancelled); installation status was not changed".into());
        }
    } else {
        let list = runner.output("wsl.exe", &["--list", "--quiet"])?;
        check_success("verify WSL removal", &list)?;
        if decode_output(&list.stdout)?
            .lines()
            .any(|name| name.trim().eq_ignore_ascii_case(DISTRO))
        {
            return Err(
                "builderkit remains registered; installation status was not changed".into(),
            );
        }
    }
    removal.manifest.status.managed = false;
    removal.manifest.status.bundle_version = None;
    if let Some(wsl) = &mut removal.manifest.status.wsl {
        wsl.stage = WslStage::Uninstalled;
    }
    removal.manifest.save(root).map_err(|error| format!("environment removal succeeded, but installation status could not be saved: {error}. The kit binary and host-side files remain").into())
}

fn check_success(operation: &str, output: &crate::windows::Output) -> Result<()> {
    if output.code != 0 {
        return Err(format!("could not {operation} (exit {}): {} {}. Installation status was not changed; removal may be partial", output.code, decode_output(&output.stdout)?, decode_output(&output.stderr)?).into());
    }
    Ok(())
}

fn confirmed(answer: &str) -> bool {
    answer.trim() == "UNINSTALL"
}

fn plan(platform: HostPlatform, args: &Args) -> Plan {
    let mut lines = match platform {
        HostPlatform::Macos => vec![
            "Remove nix-darwin first using its locally installed uninstaller, if /run/current-system is present. This cleans up nix-darwin-managed system files and services.".into(),
            "Then remove the entire Nix installation and store. Does not remove any work outside the nix-store.".into(),
            "Run the matching cached nix-installer via sudo with its receipt. Upstream confirmations remain enabled.".into(),
            "Leave the existing macOS account and personal project files intact.".into(),
        ],
        HostPlatform::Windows => vec![
            "Permanently delete builderkit and ALL files inside it, including your home directories. Export/back up your work first.".into(),
            "Unregister only the builderkit WSL instance, after checking its manifest and registered storage location.".into(),
            "Does not disable or remove WSL, change its optional features, or remove other distributions.".into(),
        ],
        HostPlatform::Unsupported => Vec::new(),
    };
    lines.push("Retain kit, host-side .kit files, and the manifest; mark the environment unmanaged after successful removal.".into());
    lines.push("Print a separate command for you to remove the kit executable.".into());
    Plan {
        title: "Builder Kit uninstall plan",
        platform,
        lines,
        confirmation: if args.yes || args.dry_run {
            Confirmation::NotRequired
        } else {
            Confirmation::Uninstall
        },
    }
}

fn binary_removal(platform: HostPlatform, executable: &Path) -> Result<String> {
    Ok(match platform {
        HostPlatform::Macos => format!(
            "To remove the kit binary, run:\n  rm -- '{}'",
            path_text(executable)?.replace('\'', "'\"'\"'")
        ),
        HostPlatform::Windows => {
            "To remove the kit binary through Scoop, run:\n  scoop uninstall builderkit".into()
        }
        HostPlatform::Unsupported => return Err("unsupported platform".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        installation::{User, WslStatus},
        windows::Output,
    };
    use std::{cell::RefCell, collections::VecDeque};
    struct Mock {
        calls: RefCell<Vec<(String, Vec<String>)>>,
        results: RefCell<VecDeque<Output>>,
        remove_darwin_system: Option<PathBuf>,
    }
    impl Mock {
        fn new(results: Vec<Output>) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                results: RefCell::new(results.into()),
                remove_darwin_system: None,
            }
        }
    }
    impl Runner for Mock {
        fn output(&self, program: &str, args: &[&str]) -> io::Result<Output> {
            self.calls
                .borrow_mut()
                .push((program.into(), args.iter().map(|s| (*s).into()).collect()));
            let result = self
                .results
                .borrow_mut()
                .pop_front()
                .expect("unexpected command");
            if result.code == 0
                && args.len() == 1
                && args[0].ends_with("darwin-uninstaller")
                && let Some(path) = &self.remove_darwin_system
            {
                // Simulate upstream teardown of our temporary fixture only.
                fs::remove_dir_all(path)?;
            }
            Ok(result)
        }
    }
    // Keep all test discovery under the temporary fixture; never inspect the
    // development host's real /run/current-system.
    fn prepare(
        runner: &impl Runner,
        platform: HostPlatform,
        root: &Path,
        receipt: &Path,
    ) -> Result<Removal> {
        prepare_with_current_system(
            runner,
            platform,
            root,
            receipt,
            &root.join("current-system"),
        )
    }

    fn output(code: i32, text: &str) -> Output {
        Output {
            code,
            stdout: text.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }
    fn fixture(windows: bool) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let user = User {
            full_name: "Student".into(),
            email: "s@example.com".into(),
            home_directory: if windows {
                "/home/student".into()
            } else {
                "/Users/student".into()
            },
        };
        let mut manifest = if windows {
            Installation::new_windows("student".into(), user)
        } else {
            Installation::new("student".into(), user)
        };
        manifest.status.managed = true;
        manifest.status.bundle_version = Some("2026.09.0".into());
        manifest.status.cli_version = Some("0.1.0".into());
        if windows {
            manifest.status.wsl = Some(WslStatus {
                distribution: DISTRO.into(),
                image_version: "2611.7.3".into(),
                requested_bundle_version: "2026.09.0".into(),
                stage: WslStage::Complete,
            });
            fs::create_dir(root.path().join("wsl")).unwrap();
        }
        manifest.save(root.path()).unwrap();
        root
    }
    fn installer_fixture(root: &Path) -> PathBuf {
        fs::create_dir(root.join("installer")).unwrap();
        let path = root.join("installer/nix-installer-2.35.4-aarch64-darwin");
        fs::write(&path, b"mock, never executed").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let receipt = root.join("receipt.json");
        fs::write(&receipt, br#"{"version":"2.35.4"}"#).unwrap();
        receipt
    }
    fn darwin_fixture(root: &Path) -> PathBuf {
        let path = root.join("current-system/sw/bin/darwin-uninstaller");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"mock, never executed").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        path.canonicalize().unwrap()
    }

    #[test]
    fn darwin_cleanup_precedes_nix_removal() {
        let root = fixture(false);
        let receipt = installer_fixture(root.path());
        let uninstaller = darwin_fixture(root.path());
        let mut runner = Mock::new(vec![output(0, ""), output(0, "")]);
        runner.remove_darwin_system = Some(root.path().join("current-system"));
        let removal = prepare(&runner, HostPlatform::Macos, root.path(), &receipt).unwrap();
        fs::remove_file(&receipt).unwrap(); // Simulate final Nix removal.
        execute(&runner, removal, root.path()).unwrap();
        let calls = runner.calls.borrow();
        assert_eq!(
            calls[0],
            (
                "/usr/bin/sudo".into(),
                vec![uninstaller.to_str().unwrap().into()]
            )
        );
        assert_eq!(calls[1].0, "/usr/bin/sudo");
        assert_eq!(calls[1].1[1], "uninstall");
        assert_eq!(calls.len(), 2);
    }

    #[test]
    fn failed_or_incomplete_darwin_cleanup_never_removes_nix() {
        for code in [0, 3] {
            let root = fixture(false);
            let receipt = installer_fixture(root.path());
            darwin_fixture(root.path());
            let before = fs::read(Installation::path(root.path())).unwrap();
            let runner = Mock::new(vec![output(code, "cancelled or incomplete")]);
            let removal = prepare(&runner, HostPlatform::Macos, root.path(), &receipt).unwrap();
            assert!(execute(&runner, removal, root.path()).is_err());
            assert!(receipt.exists());
            assert_eq!(fs::read(Installation::path(root.path())).unwrap(), before);
            assert_eq!(runner.calls.borrow().len(), 1);
        }
    }

    #[test]
    fn missing_darwin_uninstaller_blocks_teardown_during_preflight() {
        let root = fixture(false);
        let receipt = installer_fixture(root.path());
        fs::create_dir(root.path().join("current-system")).unwrap();
        let runner = Mock::new(vec![]);
        assert!(prepare(&runner, HostPlatform::Macos, root.path(), &receipt).is_err());
        assert!(runner.calls.borrow().is_empty());
    }

    #[test]
    fn missing_cached_nix_installer_blocks_darwin_teardown_too() {
        let root = fixture(false);
        let receipt = installer_fixture(root.path());
        darwin_fixture(root.path());
        fs::remove_file(
            root.path()
                .join("installer/nix-installer-2.35.4-aarch64-darwin"),
        )
        .unwrap();
        let runner = Mock::new(vec![]);
        assert!(prepare(&runner, HostPlatform::Macos, root.path(), &receipt).is_err());
        assert!(runner.calls.borrow().is_empty());
    }

    #[test]
    fn darwin_uses_cached_receipt_version_and_leaves_binary_and_cache() {
        let root = fixture(false);
        let receipt = installer_fixture(root.path());
        let runner = Mock::new(vec![output(0, "")]);
        let removal = prepare(&runner, HostPlatform::Macos, root.path(), &receipt).unwrap();
        assert_eq!(removal.program, "/usr/bin/sudo");
        assert_eq!(removal.arguments[1], "uninstall");
        assert!(!removal.arguments.iter().any(|s| s == "--no-confirm"));
        // Simulate the receipt disappearing after successful upstream removal.
        fs::remove_file(&receipt).unwrap();
        execute(&runner, removal, root.path()).unwrap();
        let state = Installation::load(root.path()).unwrap().unwrap();
        assert!(!state.status.managed);
        assert!(state.status.bundle_version.is_none());
        assert_eq!(state.status.cli_version.as_deref(), Some("0.1.0"));
        assert!(
            root.path()
                .join("installer/nix-installer-2.35.4-aarch64-darwin")
                .is_file()
        );
        assert_eq!(runner.calls.borrow().len(), 1);
    }
    #[test]
    fn windows_unregisters_only_verified_distribution_without_disabling_wsl() {
        let root = fixture(true);
        let location = serde_json::to_string(root.path().join("wsl").to_str().unwrap()).unwrap();
        let runner = Mock::new(vec![
            output(0, "Ubuntu\r\nBUILDERKIT\r\n"),
            output(0, &location),
            output(0, ""),
            output(0, "Ubuntu\r\n"),
        ]);
        let removal = prepare(
            &runner,
            HostPlatform::Windows,
            root.path(),
            Path::new("unused"),
        )
        .unwrap();
        execute(&runner, removal, root.path()).unwrap();
        assert_eq!(
            runner.calls.borrow()[2],
            (
                "wsl.exe".into(),
                vec!["--unregister".into(), "builderkit".into()]
            )
        );
        let state = Installation::load(root.path()).unwrap().unwrap();
        assert_eq!(state.status.wsl.unwrap().stage, WslStage::Uninstalled);
        assert!(!state.status.managed);
        assert_eq!(runner.calls.borrow().len(), 4);
    }
    #[test]
    fn successful_exit_with_remaining_receipt_does_not_claim_uninstall() {
        let root = fixture(false);
        let receipt = installer_fixture(root.path());
        let before = fs::read(Installation::path(root.path())).unwrap();
        let runner = Mock::new(vec![output(0, "cancelled")]);
        let removal = prepare(&runner, HostPlatform::Macos, root.path(), &receipt).unwrap();
        assert!(execute(&runner, removal, root.path()).is_err());
        assert_eq!(fs::read(Installation::path(root.path())).unwrap(), before);
    }

    #[test]
    fn failures_preserve_manifest_and_do_not_run_cleanup() {
        let root = fixture(false);
        let receipt = installer_fixture(root.path());
        let before = fs::read(Installation::path(root.path())).unwrap();
        let runner = Mock::new(vec![output(1, "failed")]);
        let removal = prepare(&runner, HostPlatform::Macos, root.path(), &receipt).unwrap();
        assert!(execute(&runner, removal, root.path()).is_err());
        assert_eq!(fs::read(Installation::path(root.path())).unwrap(), before);
        assert_eq!(runner.calls.borrow().len(), 1);
    }
    #[test]
    fn missing_installer_receipt_and_manifest_are_refused_without_commands() {
        let root = fixture(false);
        let receipt = installer_fixture(root.path());
        fs::remove_file(
            root.path()
                .join("installer/nix-installer-2.35.4-aarch64-darwin"),
        )
        .unwrap();
        let runner = Mock::new(vec![]);
        assert!(prepare(&runner, HostPlatform::Macos, root.path(), &receipt).is_err());
        fs::remove_file(&receipt).unwrap();
        assert!(prepare(&runner, HostPlatform::Macos, root.path(), &receipt).is_err());
        fs::remove_file(Installation::path(root.path())).unwrap();
        assert!(prepare(&runner, HostPlatform::Windows, root.path(), &receipt).is_err());
        assert!(runner.calls.borrow().is_empty());
    }
    #[test]
    fn wsl_failure_or_remaining_registration_never_advances_status() {
        for code in [0, 1] {
            let root = fixture(true);
            let location =
                serde_json::to_string(root.path().join("wsl").to_str().unwrap()).unwrap();
            let before = fs::read(Installation::path(root.path())).unwrap();
            let mut results = vec![
                output(0, "builderkit"),
                output(0, &location),
                output(code, ""),
            ];
            if code == 0 {
                results.push(output(0, "builderkit"));
            }
            let runner = Mock::new(results);
            let removal = prepare(
                &runner,
                HostPlatform::Windows,
                root.path(),
                Path::new("unused"),
            )
            .unwrap();
            assert!(execute(&runner, removal, root.path()).is_err());
            assert_eq!(fs::read(Installation::path(root.path())).unwrap(), before);
        }
    }

    #[test]
    fn foreign_distro_storage_is_not_adopted_even_with_matching_name() {
        let root = fixture(true);
        let foreign = tempfile::tempdir().unwrap();
        let location = serde_json::to_string(foreign.path().to_str().unwrap()).unwrap();
        let runner = Mock::new(vec![output(0, "builderkit"), output(0, &location)]);
        assert!(
            prepare(
                &runner,
                HostPlatform::Windows,
                root.path(),
                Path::new("unused")
            )
            .is_err()
        );
        assert_eq!(runner.calls.borrow().len(), 2);
    }
    #[test]
    fn destructive_confirmation_cli_and_printed_commands() {
        use clap::Parser;
        assert!(confirmed("UNINSTALL\n"));
        for answer in ["yes", "y", "uninstall", "", "EJECT"] {
            assert!(!confirmed(answer));
        }
        let cli = crate::Cli::try_parse_from(["kit", "uninstall", "--dry-run", "--yes"]).unwrap();
        let crate::Command::Uninstall(args) = cli.command else {
            panic!("expected uninstall");
        };
        let rendered = plan(HostPlatform::Windows, &args).render();
        assert!(rendered.contains("ALL files"));
        assert!(!rendered.contains("Type UNINSTALL"));
        assert!(
            plan(
                HostPlatform::Macos,
                &Args {
                    yes: false,
                    dry_run: false
                }
            )
            .render()
            .contains("Type UNINSTALL")
        );
        assert_eq!(
            binary_removal(HostPlatform::Windows, Path::new("unused")).unwrap(),
            "To remove the kit binary through Scoop, run:\n  scoop uninstall builderkit"
        );
        assert!(
            binary_removal(HostPlatform::Macos, Path::new("/Users/O'Brien/kit binary"))
                .unwrap()
                .contains("rm -- '/Users/O'\"'\"'Brien/kit binary'")
        );
    }
}
