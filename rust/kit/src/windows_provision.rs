//! Fixed root operations for an already registered Builder Kit distribution.
use crate::{
    installation::{Installation, WslStage},
    windows::{DISTRO, Output, Runner, decode_output, ensure_command_success},
};
use std::{error::Error, fs, path::Path};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const STAGING: &str = "/etc/nixos/.builderkit-staging";
const BACKUP: &str = "/etc/nixos.builderkit-backup";
const BOOTSTRAP: &str =
    "path:/etc/nixos/.builderkit-staging#nixosConfigurations.x86_64-linux-bootstrap";
const ACTIVE: &str = "path:/etc/nixos#x86_64-linux-bootstrap";
const FEATURES: &str = "nix-command flakes";

fn arguments(command: &str, args: &[&str]) -> Vec<String> {
    [
        "--distribution",
        DISTRO,
        "--user",
        "root",
        "--exec",
        command,
    ]
    .iter()
    .chain(args.iter())
    .map(|arg| (*arg).to_owned())
    .collect()
}
pub(crate) fn command(runner: &impl Runner, program: &str, args: &[&str]) -> Result<Output> {
    let args = arguments(program, args);
    let borrowed = args.iter().map(String::as_str).collect::<Vec<_>>();
    let output = runner.output("wsl.exe", &borrowed)?;
    ensure_command_success(program, &output)?;
    Ok(output)
}
pub(crate) fn transfer(runner: &impl Runner, path: &str, bytes: &[u8]) -> Result<()> {
    let args = arguments("/run/current-system/sw/bin/tee", &[path]);
    let borrowed = args.iter().map(String::as_str).collect::<Vec<_>>();
    let output = runner.input("wsl.exe", &borrowed, bytes)?;
    ensure_command_success("transfer staged configuration", &output)
}

pub fn bootstrap(runner: &impl Runner, root: &Path, no_activate: bool) -> Result<()> {
    let mut manifest = Installation::load(root)?.ok_or("missing installation manifest")?;
    let wsl = manifest
        .status
        .wsl
        .as_ref()
        .ok_or("missing WSL registration status")?;
    if manifest.spec.platform != "windows"
        || wsl.distribution != DISTRO
        || wsl.stage != WslStage::Registered
    {
        return Err("bootstrap requires a newly registered Windows installation".into());
    }
    let (username, user) = manifest
        .spec
        .users
        .first_key_value()
        .ok_or("missing Linux user")?;
    let expected_home = user
        .home_directory
        .to_str()
        .ok_or("Linux home must be UTF-8")?;
    let flake = fs::read(root.join("nix/flake.nix"))?;
    let lock = fs::read(root.join("nix/flake.lock"))?;

    // mkdir intentionally lacks -p: an existing backup is never overwritten.
    command(
        runner,
        "/run/current-system/sw/bin/mkdir",
        &["--mode=0700", BACKUP],
    )?;
    command(
        runner,
        "/run/current-system/sw/bin/cp",
        &["-a", "/etc/nixos/.", BACKUP],
    )?;
    command(
        runner,
        "/run/current-system/sw/bin/mkdir",
        &["--mode=0700", STAGING],
    )?;
    transfer(runner, "/etc/nixos/.builderkit-staging/flake.nix", &flake)?;
    transfer(runner, "/etc/nixos/.builderkit-staging/flake.lock", &lock)?;

    // Reject old bundles before replacing active configuration.
    validate_target(runner, BOOTSTRAP, "nixos")?;
    if no_activate {
        println!(
            "Bootstrap configuration validated without activation. Active /etc/nixos files were not replaced."
        );
        return Ok(());
    }

    let apply = apply_bootstrap(runner, username, expected_home);
    if let Err(error) = apply {
        return match restore_files_from(runner, BACKUP) {
            Ok(()) => Err(format!("bootstrap failed: {error}; previous flake files restored from {BACKUP}. Activation may have partially changed the system; use the root recovery entry for inspection").into()),
            Err(restore_error) => Err(format!("bootstrap failed: {error}; file restoration also failed: {restore_error}. Backup retained at {BACKUP}").into()),
        };
    }
    manifest
        .status
        .wsl
        .as_mut()
        .ok_or("missing WSL registration status")?
        .stage = WslStage::BootstrapConfigured;
    manifest.save(root)?;
    println!(
        "Student account configured. Default launch user remains nixos; backup retained at {BACKUP}."
    );
    Ok(())
}

fn apply_bootstrap(runner: &impl Runner, username: &str, expected_home: &str) -> Result<()> {
    install_files(runner, STAGING)?;
    rebuild(runner, "switch", ACTIVE)?;
    let uid = command(runner, "/run/current-system/sw/bin/id", &["-u", username])?;
    if decode_output(&uid.stdout)?.trim() != "1001" {
        return Err("student account does not have the expected UID 1001".into());
    }
    let passwd = command(
        runner,
        "/run/current-system/sw/bin/getent",
        &["passwd", username],
    )?;
    let text = decode_output(&passwd.stdout)?;
    if text.trim().split(':').nth(5) != Some(expected_home) {
        return Err("student home directory does not match the installation manifest".into());
    }
    Ok(())
}

pub(crate) fn eval_raw(runner: &impl Runner, attribute: &str) -> Result<String> {
    let output = command(
        runner,
        "/run/current-system/sw/bin/nix",
        &[
            "--extra-experimental-features",
            FEATURES,
            "eval",
            "--no-update-lock-file",
            "--raw",
            attribute,
        ],
    )?;
    Ok(decode_output(&output.stdout)?.trim().to_owned())
}

pub(crate) fn validate_target(
    runner: &impl Runner,
    target: &str,
    default_user: &str,
) -> Result<()> {
    if eval_raw(runner, &format!("{target}.config.wsl.defaultUser"))? != default_user {
        return Err("bundle default user does not match the expected account; active configuration was not replaced".into());
    }
    eval_raw(
        runner,
        &format!("{target}.config.system.build.toplevel.drvPath"),
    )?;
    Ok(())
}

pub(crate) fn install_files(runner: &impl Runner, staging: &str) -> Result<()> {
    for name in ["flake.nix", "flake.lock"] {
        command(
            runner,
            "/run/current-system/sw/bin/mv",
            &[
                "--force",
                &format!("{staging}/{name}"),
                &format!("/etc/nixos/{name}"),
            ],
        )?;
    }
    Ok(())
}

pub(crate) fn rebuild(runner: &impl Runner, action: &str, target: &str) -> Result<()> {
    live_command(
        runner,
        "/run/current-system/sw/bin/nixos-rebuild",
        &[action, "--flake", target, "--no-update-lock-file"],
    )
}

pub(crate) fn live_command(runner: &impl Runner, program: &str, args: &[&str]) -> Result<()> {
    // --exec bypasses login initialization; supply the environment for child tools.
    // Feature flags belong to nix, not nixos-rebuild's argument parser.
    let mut environment = vec![
        "NIX_CONFIG=experimental-features = nix-command flakes",
        "PATH=/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        program,
    ];
    environment.extend_from_slice(args);
    let args = arguments("/run/current-system/sw/bin/env", &environment);
    let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
    let output = runner.live("wsl.exe", &refs)?;
    ensure_command_success(program, &output)
}

pub(crate) fn restore_files_from(runner: &impl Runner, backup: &str) -> Result<()> {
    let mut errors = Vec::new();
    for name in ["flake.nix", "flake.lock"] {
        if let Err(error) = restore_file(runner, backup, name) {
            errors.push(format!("{name}: {error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; ").into())
    }
}

fn restore_file(runner: &impl Runner, backup: &str, name: &str) -> Result<()> {
    let source = format!("{backup}/{name}");
    let args = arguments("/run/current-system/sw/bin/test", &["-e", &source]);
    let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
    let exists = runner.output("wsl.exe", &refs)?;
    match exists.code {
        0 => {
            let temporary = format!("/etc/nixos/.builderkit-restore-{name}");
            command(
                runner,
                "/run/current-system/sw/bin/cp",
                &["-a", &source, &temporary],
            )?;
            command(
                runner,
                "/run/current-system/sw/bin/mv",
                &["--force", &temporary, &format!("/etc/nixos/{name}")],
            )?;
        }
        1 => {
            command(
                runner,
                "/run/current-system/sw/bin/rm",
                &["--force", &format!("/etc/nixos/{name}")],
            )?;
        }
        _ => {
            ensure_command_success("inspect backup files", &exists)?;
        }
    }

    Ok(())
}

pub(crate) fn verify_student(runner: &impl Runner, username: &str, home: &str) -> Result<()> {
    let name = normal_command(runner, "/run/current-system/sw/bin/id", &["-un"])?;
    if decode_output(&name.stdout)?.trim() != username {
        return Err("normal WSL launch did not enter the intended student account; student verification failed. Use wsl.exe --distribution builderkit --user root for recovery".into());
    }
    let uid = normal_command(runner, "/run/current-system/sw/bin/id", &["-u"])?;
    let environment_home =
        normal_command(runner, "/run/current-system/sw/bin/printenv", &["HOME"])?;
    if decode_output(&uid.stdout)?.trim() != "1001"
        || decode_output(&environment_home.stdout)?.trim() != home
    {
        return Err(
            "normal WSL launch has an unexpected UID or HOME; student verification failed".into(),
        );
    }
    Ok(())
}

fn normal_command(
    runner: &impl Runner,
    program: &str,
    args: &[&str],
) -> Result<crate::windows::Output> {
    let mut arguments = vec!["--distribution", DISTRO, "--exec", program];
    arguments.extend_from_slice(args);
    let output = runner.output("wsl.exe", &arguments)?;
    ensure_command_success("verify normal student launch", &output)?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    struct Mock {
        calls: RefCell<Vec<Vec<String>>>,
        inputs: RefCell<Vec<Vec<u8>>>,
        fail_switch: bool,
        missing_target: bool,
    }
    impl Mock {
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                inputs: RefCell::new(Vec::new()),
                fail_switch: false,
                missing_target: false,
            }
        }
    }
    impl Runner for Mock {
        fn output(&self, program: &str, args: &[&str]) -> std::io::Result<Output> {
            assert_eq!(program, "wsl.exe");
            assert_eq!(
                &args[..5],
                ["--distribution", DISTRO, "--user", "root", "--exec"]
            );
            self.calls
                .borrow_mut()
                .push(args.iter().map(|s| (*s).into()).collect());
            let failed = (self.fail_switch && args.contains(&"switch"))
                || (self.missing_target
                    && args.iter().any(|a| a.ends_with("config.wsl.defaultUser")));
            let stdout = if args.iter().any(|a| a.ends_with("config.wsl.defaultUser")) {
                "nixos"
            } else if args[5].ends_with("/id") {
                "1001"
            } else if args[5].ends_with("/getent") {
                "student:x:1001:100:Student:/home/student:/run/current-system/sw/bin/zsh"
            } else {
                ""
            };
            Ok(Output {
                code: i32::from(failed),
                stdout: stdout.as_bytes().into(),
                stderr: Vec::new(),
            })
        }
        fn input(&self, program: &str, args: &[&str], bytes: &[u8]) -> std::io::Result<Output> {
            self.inputs.borrow_mut().push(bytes.to_vec());
            self.output(program, args)
        }
    }
    fn fixture() -> tempfile::TempDir {
        use crate::installation::{User, WslStatus};
        let root = tempfile::tempdir().unwrap();
        let mut manifest = Installation::new_windows(
            "student".into(),
            User {
                full_name: "Student".into(),
                email: "s@example.com".into(),
                home_directory: "/home/student".into(),
            },
        );
        manifest.status.wsl = Some(WslStatus {
            distribution: DISTRO.into(),
            image_version: "2611.7.3".into(),
            requested_bundle_version: "2026.09.0".into(),
            stage: WslStage::Registered,
        });
        manifest.save(root.path()).unwrap();
        fs::create_dir(root.path().join("nix")).unwrap();
        fs::write(
            root.path().join("nix/flake.nix"),
            b"personalized Nix data; ${notShell}",
        )
        .unwrap();
        fs::write(root.path().join("nix/flake.lock"), b"{}").unwrap();
        root
    }
    #[test]
    fn successful_bootstrap_transports_bytes_and_remains_incomplete() {
        let root = fixture();
        let mock = Mock::new();
        bootstrap(&mock, root.path(), false).unwrap();
        let manifest = Installation::load(root.path()).unwrap().unwrap();
        assert_eq!(
            manifest.status.wsl.unwrap().stage,
            WslStage::BootstrapConfigured
        );
        assert!(!manifest.status.managed);
        assert!(manifest.status.bundle_version.is_none());
        assert_eq!(
            mock.inputs.borrow()[0],
            b"personalized Nix data; ${notShell}"
        );
        assert!(
            mock.calls
                .borrow()
                .iter()
                .all(|c| !c.iter().any(|arg| arg.contains("${notShell}")))
        );
        let calls = mock.calls.borrow();
        let rebuild = calls
            .iter()
            .find(|c| c.contains(&"switch".to_owned()))
            .unwrap();
        assert!(rebuild.contains(&"/run/current-system/sw/bin/env".to_owned()));
        assert!(
            rebuild.contains(&"NIX_CONFIG=experimental-features = nix-command flakes".to_owned())
        );
        assert!(!rebuild.contains(&"--extra-experimental-features".to_owned()));
        assert!(rebuild.contains(&"PATH=/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_owned()));
    }
    #[test]
    fn no_activate_and_old_bundle_leave_active_configuration_untouched() {
        for missing in [false, true] {
            let root = fixture();
            let mut mock = Mock::new();
            mock.missing_target = missing;
            assert_eq!(bootstrap(&mock, root.path(), true).is_err(), missing);
            assert!(mock.calls.borrow().iter().all(
                |c| !c.contains(&"switch".to_owned()) && !c.iter().any(|a| a.ends_with("/mv"))
            ));
            assert_eq!(
                Installation::load(root.path())
                    .unwrap()
                    .unwrap()
                    .status
                    .wsl
                    .unwrap()
                    .stage,
                WslStage::Registered
            );
        }
    }
    #[test]
    fn switch_failure_restores_files_and_does_not_advance_status() {
        let root = fixture();
        let mut mock = Mock::new();
        mock.fail_switch = true;
        assert!(
            bootstrap(&mock, root.path(), false)
                .unwrap_err()
                .to_string()
                .contains("previous flake files restored")
        );
        assert_eq!(
            Installation::load(root.path())
                .unwrap()
                .unwrap()
                .status
                .wsl
                .unwrap()
                .stage,
            WslStage::Registered
        );
        assert!(
            mock.calls
                .borrow()
                .iter()
                .any(|c| c.iter().any(|a| a.contains(".builderkit-restore")))
        );
    }
}
