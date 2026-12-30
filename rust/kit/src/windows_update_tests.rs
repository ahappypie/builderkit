//! In-memory WSL filesystem and process results; no real Windows or Nix commands.
use super::*;
use crate::{
    installation::{User, WslStatus},
    windows::{DISTRO, Output},
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    io,
};

const OLD_FLAKE: &[u8] = b"old Linux configuration";
const OLD_LOCK: &[u8] = b"{\"old\":true}";
const CANDIDATE_LOCK: &[u8] = b"{\"new\":true}\n";

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent fault-injection switches in a test-only mock"
)]
struct Faults {
    switch: bool,
    evaluation: bool,
    foreign: bool,
    normal_user: bool,
    candidate_identity: bool,
    candidate_user: bool,
    concurrent_edit: bool,
    concurrent_preferences: bool,
    gc: bool,
    persistence: bool,
    restore: bool,
    second_rename: bool,
}
struct Mock {
    root: PathBuf,
    files: RefCell<BTreeMap<String, Vec<u8>>>,
    directories: RefCell<BTreeSet<String>>,
    calls: RefCell<Vec<Vec<String>>>,
    inputs: RefCell<Vec<Vec<u8>>>,
    faults: Faults,
    activated: Cell<bool>,
    rename_failed: Cell<bool>,
}
impl Mock {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            files: RefCell::new(BTreeMap::from([
                ("/etc/nixos/flake.nix".into(), OLD_FLAKE.to_vec()),
                ("/etc/nixos/flake.lock".into(), OLD_LOCK.to_vec()),
            ])),
            directories: RefCell::new(BTreeSet::new()),
            calls: RefCell::new(Vec::new()),
            inputs: RefCell::new(Vec::new()),
            faults: Faults::default(),
            activated: Cell::new(false),
            rename_failed: Cell::new(false),
        }
    }
    fn execute(&self, program: &str, args: &[&str], input: Option<&[u8]>) -> Output {
        let mut logged = vec![program.to_owned()];
        logged.extend(args.iter().map(|arg| (*arg).to_owned()));
        self.calls.borrow_mut().push(logged);
        match program {
            "powershell.exe" => {
                let directory = if self.faults.foreign {
                    self.root.clone()
                } else {
                    self.root.join("wsl")
                };
                return ok(&serde_json::to_string(directory.to_str().unwrap()).unwrap());
            }
            "wsl.exe" => (),
            _ => panic!("unexpected program {program}"),
        }
        if args == ["--version"] {
            return ok("WSL version: 2.5.0.0");
        }
        if args == ["--status"] {
            return ok("ready");
        }
        if args == ["--list", "--quiet"] {
            return ok("Ubuntu\r\nbuilderkit\r\n");
        }
        assert_eq!(&args[..2], ["--distribution", DISTRO]);
        let exec = args
            .iter()
            .position(|arg| *arg == "--exec")
            .expect("must use --exec");
        self.execute_linux(&args[exec + 1..], args.contains(&"--user"), input)
    }
    fn execute_linux(&self, command: &[&str], explicit_user: bool, input: Option<&[u8]>) -> Output {
        let tool = command[0].rsplit('/').next().unwrap();
        let last = command.last().unwrap();
        match tool {
            "cat" => self
                .files
                .borrow()
                .get(*last)
                .map_or_else(failed, |bytes| Output {
                    code: 0,
                    stdout: bytes.clone(),
                    stderr: Vec::new(),
                }),
            "tee" => {
                let bytes = input.expect("tee must receive stdin");
                self.inputs.borrow_mut().push(bytes.to_vec());
                self.files
                    .borrow_mut()
                    .insert((*last).into(), bytes.to_vec());
                ok("")
            }
            "id" => {
                assert!(
                    !explicit_user,
                    "verify the normal launch, not an explicitly selected account"
                );
                if *last == "-un" {
                    ok(if self.faults.normal_user && self.activated.get() {
                        "nixos"
                    } else {
                        "student"
                    })
                } else {
                    ok("1001")
                }
            }
            "printenv" => ok("/home/student"),
            "install" => {
                self.directories.borrow_mut().insert((*last).into());
                ok("")
            }
            "mkdir" => {
                for directory in &command[1..] {
                    if !directory.starts_with('-')
                        && !self.directories.borrow_mut().insert((*directory).into())
                    {
                        return failed();
                    }
                }
                ok("")
            }
            "cp" => {
                if self.faults.restore && self.activated.get() {
                    return failed();
                }
                let source = command[command.len() - 2];
                let bytes = self.files.borrow().get(source).cloned();
                if let Some(bytes) = bytes {
                    self.files.borrow_mut().insert((*last).into(), bytes);
                    ok("")
                } else {
                    failed()
                }
            }
            "mv" => {
                let source = command[command.len() - 2];
                if self.faults.second_rename
                    && *last == "/etc/nixos/flake.lock"
                    && !self.rename_failed.replace(true)
                {
                    return failed();
                }
                let bytes = self.files.borrow_mut().remove(source);
                if let Some(bytes) = bytes {
                    self.files.borrow_mut().insert((*last).into(), bytes);
                    ok("")
                } else {
                    failed()
                }
            }
            "test" => {
                if self.files.borrow().contains_key(*last) {
                    ok("")
                } else {
                    failed()
                }
            }
            "rm" => {
                self.files.borrow_mut().remove(*last);
                ok("")
            }
            "nix" => self.nix(command),
            "env" => self.activate(command),
            _ => panic!("unexpected Linux command {command:?}"),
        }
    }
    fn nix(&self, command: &[&str]) -> Output {
        let last = command.last().unwrap();
        assert!(command.contains(&"--no-update-lock-file"));
        if self.faults.evaluation {
            return failed();
        }
        if command.contains(&"--json") {
            if self.faults.concurrent_edit {
                self.files
                    .borrow_mut()
                    .insert("/etc/nixos/flake.nix".into(), b"concurrent edit".to_vec());
            }
            ok(if self.faults.candidate_identity {
                "{\"uid\":1000,\"home\":\"/home/other\"}"
            } else {
                "{\"uid\":1001,\"home\":\"/home/student\"}"
            })
        } else if last.ends_with("wsl.defaultUser") {
            ok(if self.faults.candidate_user {
                "other"
            } else {
                "student"
            })
        } else {
            ok("/nix/store/test-system.drv")
        }
    }
    fn activate(&self, command: &[&str]) -> Output {
        assert!(command.contains(&"NIX_CONFIG=experimental-features = nix-command flakes"));
        if command.contains(&"--gc") {
            return if self.faults.gc { failed() } else { ok("") };
        }
        assert!(command.contains(&"switch"));
        assert!(command.contains(&FINAL));
        assert!(!command.contains(&"--extra-experimental-features"));
        self.activated.set(true);
        if self.faults.concurrent_preferences {
            let mut manifest = Installation::load(&self.root).unwrap().unwrap();
            manifest.spec.users.get_mut("student").unwrap().full_name =
                "Changed during build".into();
            manifest.save(&self.root).unwrap();
        }
        if self.faults.persistence {
            fs::create_dir(self.root.join("installation.tmp")).unwrap();
        }
        if self.faults.switch { failed() } else { ok("") }
    }
    fn has(&self, argument: &str) -> bool {
        self.calls
            .borrow()
            .iter()
            .any(|args| args.iter().any(|arg| arg == argument))
    }
}
impl Runner for Mock {
    fn output(&self, program: &str, args: &[&str]) -> io::Result<Output> {
        Ok(self.execute(program, args, None))
    }
    fn input(&self, program: &str, args: &[&str], bytes: &[u8]) -> io::Result<Output> {
        Ok(self.execute(program, args, Some(bytes)))
    }
}
fn ok(text: &str) -> Output {
    Output {
        code: 0,
        stdout: text.as_bytes().to_vec(),
        stderr: Vec::new(),
    }
}
fn failed() -> Output {
    Output {
        code: 1,
        stdout: Vec::new(),
        stderr: b"injected failure".to_vec(),
    }
}
fn args(extra: &[&str]) -> UpdateArgs {
    use clap::Parser;
    let mut arguments = vec!["kit", "update", "--version", "2026.10.0"];
    arguments.extend_from_slice(extra);
    let crate::Command::Update(args) = crate::Cli::try_parse_from(arguments).unwrap().command
    else {
        panic!("expected update");
    };
    args
}
fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let mut manifest = Installation::new_windows(
        "student".into(),
        User {
            full_name: "Student ${notShell}".into(),
            email: "student@example.com".into(),
            home_directory: "/home/student".into(),
        },
    );
    manifest.status.managed = true;
    manifest.status.bundle_version = Some("2026.09.0".into());
    manifest.status.cli_version = Some("0.2.0".into());
    manifest.status.wsl = Some(WslStatus {
        distribution: DISTRO.into(),
        image_version: "2611.7.3".into(),
        requested_bundle_version: "2026.09.0".into(),
        stage: WslStage::Complete,
    });
    manifest.save(root.path()).unwrap();
    fs::create_dir(root.path().join("wsl")).unwrap();
    fs::create_dir(root.path().join("nix")).unwrap();
    fs::write(
        root.path().join("nix/flake.nix"),
        b"old Windows configuration",
    )
    .unwrap();
    fs::write(root.path().join("nix/flake.lock"), OLD_LOCK).unwrap();
    let gzip = flate2::write::GzEncoder::new(
        fs::File::create(root.path().join("bundle.tar.gz")).unwrap(),
        flate2::Compression::default(),
    );
    let mut tar = tar::Builder::new(gzip);
    for (name, data) in [
        ("flake.nix", b"# BEGIN BUILDER-KIT USER SETTINGS\n# END BUILDER-KIT USER SETTINGS\n# BEGIN BUILDER-KIT MANAGED IMPLEMENTATION".as_slice()),
        ("flake.lock", CANDIDATE_LOCK),
    ] {
        let mut header = tar::Header::new_gnu(); header.set_size(data.len() as u64); header.set_mode(0o644); header.set_cksum();
        tar.append_data(&mut header, name, data).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();
    root
}
fn update(mock: &Mock, args: &UpdateArgs) -> Result<()> {
    run_with(
        mock,
        &mock.root,
        args,
        |root, version| {
            assert_eq!(version, args.version);
            Ok(root.join("bundle.tar.gz"))
        },
        |_| panic!("unexpected availability check"),
        || Ok(true),
    )
}
fn assert_unchanged(root: &Path, mock: &Mock, original: &[u8]) {
    assert_eq!(fs::read(Installation::path(root)).unwrap(), original);
    assert_eq!(
        fs::read(root.join("nix/flake.nix")).unwrap(),
        b"old Windows configuration"
    );
    assert_eq!(fs::read(root.join("nix/flake.lock")).unwrap(), OLD_LOCK);
    assert_eq!(
        mock.files.borrow().get("/etc/nixos/flake.nix").unwrap(),
        OLD_FLAKE
    );
    assert_eq!(
        mock.files.borrow().get("/etc/nixos/flake.lock").unwrap(),
        OLD_LOCK
    );
    assert!(!root.join("update.lock").exists());
}

#[test]
fn successful_update_preserves_image_cli_identity_and_lock_bytes() {
    let root = fixture();
    let mock = Mock::new(root.path());
    update(&mock, &args(&[])).unwrap();
    let manifest = Installation::load(root.path()).unwrap().unwrap();
    assert_eq!(manifest.status.bundle_version.as_deref(), Some("2026.10.0"));
    assert_eq!(manifest.status.cli_version.as_deref(), Some("0.2.0"));
    let wsl = manifest.status.wsl.unwrap();
    assert_eq!(wsl.image_version, "2611.7.3");
    assert_eq!(wsl.stage, WslStage::Complete);
    assert_eq!(
        fs::read(root.path().join("nix/flake.lock")).unwrap(),
        CANDIDATE_LOCK
    );
    assert!(
        String::from_utf8(fs::read(root.path().join("nix/flake.nix")).unwrap())
            .unwrap()
            .contains("\\${notShell}")
    );
    assert!(mock.has("--gc"));
    assert!(!mock.has("--install"));
    assert!(!mock.has("--unregister"));
    assert!(!mock.has("--terminate"));
    assert!(!mock.has("--shutdown"));
    assert!(
        mock.inputs
            .borrow()
            .iter()
            .any(|bytes| bytes == CANDIDATE_LOCK)
    );
    assert!(
        !mock
            .calls
            .borrow()
            .iter()
            .flatten()
            .any(|arg| arg.contains("${notShell}"))
    );
    assert!(!root.path().join("installer").exists());
    assert!(!root.path().join("update.lock").exists());
}

#[test]
fn dry_run_check_cancellation_and_same_version_do_not_mutate_or_download() {
    for mode in ["dry", "check", "cancel", "same"] {
        let root = fixture();
        let mock = Mock::new(root.path());
        let original = fs::read(Installation::path(root.path())).unwrap();
        let mut arguments = args(&[]);
        arguments.dry_run = mode == "dry";
        arguments.check = mode == "check";
        if mode == "same" {
            arguments.version = "2026.09.0".into();
        }
        let checked = Cell::new(false);
        let result = run_with(
            &mock,
            root.path(),
            &arguments,
            |_, _| panic!("must not download"),
            |version| {
                assert_eq!(version, "2026.10.0");
                checked.set(true);
                Ok(())
            },
            || {
                assert_eq!(mode, "cancel");
                Ok(false)
            },
        );
        assert_eq!(result.is_err(), mode == "cancel");
        assert_eq!(checked.get(), mode == "check");
        assert_unchanged(root.path(), &mock, &original);
        assert!(mock.inputs.borrow().is_empty());
        assert!(!root.path().join("backups").exists());
    }
}

#[test]
fn no_activate_keeps_active_files_and_status_unchanged() {
    let root = fixture();
    let mock = Mock::new(root.path());
    let original = fs::read(Installation::path(root.path())).unwrap();
    update(&mock, &args(&["--no-activate"])).unwrap();
    assert_unchanged(root.path(), &mock, &original);
    assert!(!mock.has("switch"));
    assert!(!mock.has("--gc"));
    assert!(root.path().join("backups").exists());
}

#[test]
fn activation_verification_partial_rename_and_persistence_failures_restore_files() {
    for fault in ["switch", "verification", "rename", "persistence"] {
        let root = fixture();
        let mut mock = Mock::new(root.path());
        mock.faults.switch = fault == "switch";
        mock.faults.normal_user = fault == "verification";
        mock.faults.second_rename = fault == "rename";
        mock.faults.persistence = fault == "persistence";
        let original = fs::read(Installation::path(root.path())).unwrap();
        let error = update(&mock, &args(&[])).unwrap_err().to_string();
        assert!(
            error.contains("Previous configuration files and manifest restored"),
            "{fault}: {error}"
        );
        assert!(error.contains("activation may be partial"));
        assert_unchanged(root.path(), &mock, &original);
        assert!(!mock.has("--gc"));
    }
}

#[test]
fn candidate_validation_and_identity_changes_never_replace_active_files() {
    for kind in ["eval", "identity", "default_user"] {
        let root = fixture();
        let mut mock = Mock::new(root.path());
        mock.faults.evaluation = kind == "eval";
        mock.faults.candidate_identity = kind == "identity";
        mock.faults.candidate_user = kind == "default_user";
        let original = fs::read(Installation::path(root.path())).unwrap();
        assert!(update(&mock, &args(&[])).is_err());
        assert_unchanged(root.path(), &mock, &original);
        assert!(!mock.has("switch"));
        assert!(
            !mock
                .calls
                .borrow()
                .iter()
                .flatten()
                .any(|arg| arg.ends_with("/mv"))
        );
    }
}

#[test]
fn unmanaged_incomplete_foreign_and_renamed_accounts_are_refused() {
    for kind in ["unmanaged", "incomplete", "foreign", "username", "home"] {
        let root = fixture();
        let mut mock = Mock::new(root.path());
        let mut manifest = Installation::load(root.path()).unwrap().unwrap();
        if kind == "unmanaged" {
            manifest.status.managed = false;
        }
        if kind == "incomplete" {
            manifest.status.wsl.as_mut().unwrap().stage = WslStage::DefaultUserPending;
        }
        if kind == "username" {
            let mut user = manifest.spec.users.remove("student").unwrap();
            user.home_directory = "/home/other".into();
            manifest.spec.users.insert("other".into(), user);
        }
        if kind == "home" {
            manifest
                .spec
                .users
                .get_mut("student")
                .unwrap()
                .home_directory = "/home/other".into();
        }
        if kind == "home" {
            fs::write(
                Installation::path(root.path()),
                serde_yaml_ng::to_string(&manifest).unwrap(),
            )
            .unwrap();
        } else {
            manifest.save(root.path()).unwrap();
        }
        mock.faults.foreign = kind == "foreign";
        assert!(
            run_with(
                &mock,
                root.path(),
                &args(&[]),
                |_, _| panic!("must not download"),
                |_| panic!("must not check"),
                || panic!("must not prompt")
            )
            .is_err()
        );
        assert!(!root.path().join("backups").exists());
    }
}

#[test]
fn concurrent_configuration_or_manifest_edits_are_not_overwritten() {
    let root = fixture();
    let mut mock = Mock::new(root.path());
    mock.faults.concurrent_edit = true;
    let original = fs::read(Installation::path(root.path())).unwrap();
    assert!(
        update(&mock, &args(&[]))
            .unwrap_err()
            .to_string()
            .contains("concurrent changes")
    );
    assert_eq!(fs::read(Installation::path(root.path())).unwrap(), original);
    assert_eq!(
        mock.files.borrow().get("/etc/nixos/flake.nix").unwrap(),
        b"concurrent edit"
    );
    assert!(!mock.has("switch"));
    let second = fixture();
    let runner = Mock::new(second.path());
    assert!(
        run_with(
            &runner,
            second.path(),
            &args(&[]),
            |_, _| panic!("must not download"),
            |_| panic!("must not check"),
            || {
                let mut manifest = Installation::load(second.path()).unwrap().unwrap();
                manifest.spec.users.get_mut("student").unwrap().full_name =
                    "Edited during confirmation".into();
                manifest.save(second.path())?;
                Ok(true)
            }
        )
        .unwrap_err()
        .to_string()
        .contains("manifest changed")
    );
    assert_eq!(
        Installation::load(second.path())
            .unwrap()
            .unwrap()
            .spec
            .users["student"]
            .full_name,
        "Edited during confirmation"
    );
    assert!(!second.path().join("update.lock").exists());
}

#[test]
fn preferences_edited_during_activation_are_retained_on_failure() {
    let root = fixture();
    let mut mock = Mock::new(root.path());
    mock.faults.concurrent_preferences = true;
    let error = update(&mock, &args(&[])).unwrap_err().to_string();
    assert!(error.contains("concurrent edits were retained"));
    let manifest = Installation::load(root.path()).unwrap().unwrap();
    assert_eq!(
        manifest.spec.users["student"].full_name,
        "Changed during build"
    );
    assert_eq!(manifest.status.bundle_version.as_deref(), Some("2026.09.0"));
    assert_eq!(
        mock.files.borrow().get("/etc/nixos/flake.nix").unwrap(),
        OLD_FLAKE
    );
    assert!(!mock.has("--gc"));
}

#[test]
fn gc_failure_is_nonfatal_and_no_gc_skips_it() {
    for skip in [false, true] {
        let root = fixture();
        let mut mock = Mock::new(root.path());
        mock.faults.gc = true;
        let mut arguments = args(&[]);
        arguments.no_gc = skip;
        update(&mock, &arguments).unwrap();
        assert_eq!(mock.has("--gc"), !skip);
        assert_eq!(
            Installation::load(root.path())
                .unwrap()
                .unwrap()
                .status
                .bundle_version
                .as_deref(),
            Some("2026.10.0")
        );
    }
}

#[test]
fn second_update_has_unique_backups_and_lock_refuses_concurrent_updates() {
    let root = fixture();
    let mock = Mock::new(root.path());
    let guard = UpdateLock::acquire(root.path()).unwrap();
    assert!(update(&mock, &args(&["--yes"])).is_err());
    assert!(!mock.has("switch"));
    drop(guard);
    update(&mock, &args(&[])).unwrap();
    let mut next = args(&[]);
    next.version = "2026.11.0".into();
    update(&mock, &next).unwrap();
    assert_eq!(
        fs::read_dir(root.path().join("backups")).unwrap().count(),
        2
    );
}

#[test]
fn downgrade_download_failure_and_unavailable_release_leave_active_state_unchanged() {
    let root = fixture();
    let mock = Mock::new(root.path());
    let original = fs::read(Installation::path(root.path())).unwrap();
    let mut older = args(&[]);
    older.version = "2026.08.0".into();
    assert!(
        run_with(
            &mock,
            root.path(),
            &older,
            |_, _| panic!("must not download"),
            |_| panic!("must not check"),
            || panic!("must not prompt")
        )
        .is_err()
    );
    assert!(
        run_with(
            &mock,
            root.path(),
            &args(&[]),
            |_, _| Err("network failure".into()),
            |_| panic!("must not check"),
            || Ok(true)
        )
        .is_err()
    );
    assert!(
        run_with(
            &mock,
            root.path(),
            &args(&["--check"]),
            |_, _| panic!("must not download"),
            |_| Err("not published".into()),
            || panic!("must not prompt")
        )
        .is_err()
    );
    assert_unchanged(root.path(), &mock, &original);
    assert!(!mock.has("switch"));
}

#[test]
fn rollback_failure_reports_original_error_and_backup_paths() {
    let root = fixture();
    let mut mock = Mock::new(root.path());
    mock.faults.switch = true;
    mock.faults.restore = true;
    let error = update(&mock, &args(&[])).unwrap_err().to_string();
    assert!(error.contains("injected failure"));
    assert!(error.contains("Restoration also failed"));
    assert!(error.contains("Backups:"));
    assert!(error.contains(UPDATE_ROOT));
    assert_eq!(
        Installation::load(root.path())
            .unwrap()
            .unwrap()
            .status
            .bundle_version
            .as_deref(),
        Some("2026.09.0")
    );
}
