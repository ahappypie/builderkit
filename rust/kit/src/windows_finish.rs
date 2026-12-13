//! Final WSL default-user transition. No account creation commands or shell scripts.
use crate::{
    installation::{Installation, WslStage},
    windows::{DISTRO, Runner, decode_output, ensure_command_success},
    windows_provision::{command, rebuild},
};
use std::{error::Error, fs, path::Path};
type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub fn finish(runner: &impl Runner, root: &Path, no_activate: bool) -> Result<()> {
    let mut manifest = Installation::load(root)?.ok_or("missing installation manifest")?;
    let status = manifest.status.wsl.as_ref().ok_or("missing WSL state")?;
    if manifest.spec.platform != "windows"
        || status.distribution != DISTRO
        || !matches!(
            status.stage,
            WslStage::BootstrapConfigured | WslStage::DefaultUserPending
        )
    {
        return Err("default-user migration requires a completed bootstrap checkpoint".into());
    }
    let bundle_version = status.requested_bundle_version.clone();
    let (username, user) = manifest
        .spec
        .users
        .first_key_value()
        .ok_or("missing student")?;
    let expected_home = user.home_directory.to_str().ok_or("invalid Linux home")?;
    // A matching registration name alone is not enough to authorize mutation.
    // On continuation, verify the installed config matches our retained copy.
    for name in ["flake.nix", "flake.lock"] {
        let output = command(
            runner,
            "/run/current-system/sw/bin/cat",
            &[&format!("/etc/nixos/{name}")],
        )?;
        if output.stdout != fs::read(root.join("nix").join(name))? {
            return Err(
                "WSL configuration differs from host staging; refusing default-user migration"
                    .into(),
            );
        }
    }
    let selected = command(
        runner,
        "/run/current-system/sw/bin/nix",
        &[
            "--extra-experimental-features",
            "nix-command flakes",
            "eval",
            "--no-update-lock-file",
            "--raw",
            "path:/etc/nixos#nixosConfigurations.x86_64-linux.config.wsl.defaultUser",
        ],
    )?;
    if decode_output(&selected.stdout)?.trim() != username {
        return Err("final target default user does not match installation preferences".into());
    }
    if no_activate {
        println!("Final target validated without boot activation or WSL restart.");
        return Ok(());
    }
    // Persist an incomplete checkpoint before touching the boot generation.
    // Failure never advances bundleVersion or managed state.
    let username = username.clone();
    let expected_home = expected_home.to_owned();
    manifest
        .status
        .wsl
        .as_mut()
        .ok_or("missing WSL state")?
        .stage = WslStage::DefaultUserPending;
    manifest.save(root)?;
    transition(runner, &username, &expected_home)?;
    manifest
        .status
        .wsl
        .as_mut()
        .ok_or("missing WSL state")?
        .stage = WslStage::Complete;
    manifest.status.managed = true;
    manifest.status.bundle_version = Some(bundle_version);
    manifest.save(root)?;
    println!(
        "Builder Kit setup complete. Start your environment with: wsl.exe --distribution {DISTRO}"
    );
    Ok(())
}

fn transition(runner: &impl Runner, username: &str, home: &str) -> Result<()> {
    // Upstream: boot, terminate, root launch/exit, terminate, normal launch.
    // `true` exits immediately, without relying on a shell's `exit` builtin.
    rebuild(runner, "boot", "path:/etc/nixos#x86_64-linux")?;
    terminate(runner)?;
    command(runner, "/run/current-system/sw/bin/true", &[])?;
    terminate(runner)?;
    let name = normal_command(runner, "/run/current-system/sw/bin/id", &["-un"])?;
    if decode_output(&name.stdout)?.trim() != username {
        return Err("normal WSL launch did not enter the intended student account; setup remains incomplete. Use wsl.exe --distribution builderkit --user root for recovery".into());
    }
    let uid = normal_command(runner, "/run/current-system/sw/bin/id", &["-u"])?;
    let environment_home =
        normal_command(runner, "/run/current-system/sw/bin/printenv", &["HOME"])?;
    if decode_output(&uid.stdout)?.trim() != "1001"
        || decode_output(&environment_home.stdout)?.trim() != home
    {
        return Err(
            "normal WSL launch has an unexpected UID or HOME; setup remains incomplete".into(),
        );
    }
    Ok(())
}

fn terminate(runner: &impl Runner) -> Result<()> {
    let output = runner.output("wsl.exe", &["--terminate", DISTRO])?;
    ensure_command_success("terminate Builder Kit distribution", &output)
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
    use crate::{
        installation::{User, WslStatus},
        windows::Output,
    };
    use std::cell::RefCell;
    struct Mock {
        calls: RefCell<Vec<Vec<String>>>,
        wrong_user: bool,
        mismatch: bool,
        fail_boot: bool,
    }
    impl Mock {
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                wrong_user: false,
                mismatch: false,
                fail_boot: false,
            }
        }
    }
    impl Runner for Mock {
        fn output(&self, program: &str, args: &[&str]) -> std::io::Result<Output> {
            assert_eq!(program, "wsl.exe");
            self.calls
                .borrow_mut()
                .push(args.iter().map(|s| (*s).to_owned()).collect());
            let text = if args.contains(&"/run/current-system/sw/bin/cat") {
                if self.mismatch {
                    "foreign config"
                } else if args.last() == Some(&"/etc/nixos/flake.nix") {
                    "flake"
                } else {
                    "lock"
                }
            } else if args.contains(&"-un") {
                if self.wrong_user { "nixos" } else { "student" }
            } else if args.contains(&"-u") {
                "1001"
            } else if args.contains(&"HOME") {
                "/home/student"
            } else if args.contains(&"eval") {
                "student"
            } else {
                ""
            };
            Ok(Output {
                code: i32::from(self.fail_boot && args.contains(&"boot")),
                stdout: text.as_bytes().into(),
                stderr: Vec::new(),
            })
        }
    }
    fn fixture() -> tempfile::TempDir {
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
            stage: WslStage::BootstrapConfigured,
        });
        manifest.save(root.path()).unwrap();
        fs::create_dir(root.path().join("nix")).unwrap();
        fs::write(root.path().join("nix/flake.nix"), b"flake").unwrap();
        fs::write(root.path().join("nix/flake.lock"), b"lock").unwrap();
        root
    }
    #[test]
    fn completes_only_after_exact_boot_and_lifecycle_sequence() {
        let root = fixture();
        let mock = Mock::new();
        finish(&mock, root.path(), false).unwrap();
        let state = Installation::load(root.path()).unwrap().unwrap();
        assert!(state.status.managed);
        assert_eq!(state.status.bundle_version.as_deref(), Some("2026.09.0"));
        assert_eq!(state.status.wsl.unwrap().stage, WslStage::Complete);
        let calls = mock.calls.borrow();
        let boot = calls
            .iter()
            .position(|c| c.contains(&"boot".to_owned()))
            .unwrap();
        assert_eq!(calls[boot + 1], ["--terminate", DISTRO]);
        assert_eq!(
            calls[boot + 2],
            [
                "--distribution",
                DISTRO,
                "--user",
                "root",
                "--exec",
                "/run/current-system/sw/bin/true"
            ]
        );
        assert_eq!(calls[boot + 3], ["--terminate", DISTRO]);
        assert!(!calls[boot + 4].contains(&"--user".to_owned()));
        assert!(calls.iter().all(|c| !c.contains(&"switch".to_owned()) && !c.contains(&"--shutdown".to_owned())));
    }
    #[test]
    fn failed_verification_or_boot_never_marks_complete() {
        for fail_boot in [false, true] {
            let root = fixture();
            let mut mock = Mock::new();
            mock.fail_boot = fail_boot;
            mock.wrong_user = true;
            assert!(finish(&mock, root.path(), false).is_err());
            let state = Installation::load(root.path()).unwrap().unwrap();
            assert!(!state.status.managed);
            assert!(state.status.bundle_version.is_none());
            assert_eq!(
                state.status.wsl.unwrap().stage,
                WslStage::DefaultUserPending
            );
            if fail_boot {
                assert!(
                    !mock
                        .calls
                        .borrow()
                        .iter()
                        .any(|c| c.contains(&"--terminate".to_owned()))
                );
            }
        }
    }
    #[test]
    fn pending_transition_can_be_retried_without_reregistering() {
        let root = fixture();
        let mut first = Mock::new();
        first.wrong_user = true;
        assert!(finish(&first, root.path(), false).is_err());
        let retry = Mock::new();
        finish(&retry, root.path(), false).unwrap();
        assert!(
            Installation::load(root.path())
                .unwrap()
                .unwrap()
                .status
                .managed
        );
        assert!(
            !retry
                .calls
                .borrow()
                .iter()
                .any(|c| c.contains(&"--install".to_owned()))
        );
    }

    #[test]
    fn dry_validation_and_foreign_config_never_boot_or_restart() {
        for mismatch in [false, true] {
            let root = fixture();
            let mut mock = Mock::new();
            mock.mismatch = mismatch;
            assert_eq!(finish(&mock, root.path(), true).is_err(), mismatch);
            assert!(
                !mock.calls.borrow().iter().any(
                    |c| c.contains(&"boot".to_owned()) || c.contains(&"--terminate".to_owned())
                )
            );
            assert!(
                !Installation::load(root.path())
                    .unwrap()
                    .unwrap()
                    .status
                    .managed
            );
        }
    }
}
