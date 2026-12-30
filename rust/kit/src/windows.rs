//! Windows host adapter. Tests inject command results; no WSL invocation in tests.
use crate::{
    Confirmation, HostPlatform, Plan, SetupArgs,
    installation::{Installation, User, WslStage, WslStatus},
};
use std::{error::Error, fmt, io, process::Command};
use std::{fs, path::Path};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
pub(crate) const DISTRO: &str = "builderkit";
// Read only; fixed script, with no paths/identities interpolated into PowerShell.
const DISTRIBUTION_LOCATION: &str = r"$ErrorActionPreference = 'Stop'; $entries = @(Get-ChildItem -LiteralPath 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss' | ForEach-Object { Get-ItemProperty -LiteralPath $_.PSPath } | Where-Object { $_.DistributionName -ieq 'builderkit' }); if ($entries.Count -ne 1) { throw 'Cannot identify builderkit registration' }; ConvertTo-Json -InputObject ([string]$entries[0].BasePath) -Compress";
// Fixed script: no identity, path, or user-controlled strings interpolated.
const ENABLE_WSL: &str = r#"$ErrorActionPreference = 'Stop'; $p = Start-Process -FilePath "$env:WINDIR\System32\wsl.exe" -ArgumentList '--install','--no-distribution' -Verb RunAs -Wait -PassThru; exit $p.ExitCode"#;

const OPTIONAL_FEATURES: &str = r#"$ErrorActionPreference = 'Stop'; $features = @(Get-CimInstance -ClassName Win32_OptionalFeature -Filter "Name = 'Microsoft-Windows-Subsystem-Linux' OR Name = 'VirtualMachinePlatform'"); if ($features.Count -ne 2) { throw 'Could not determine WSL optional feature state' }; if (@($features | Where-Object { $_.InstallState -ne 1 }).Count -gt 0) { 'disabled' } else { 'enabled' }"#;

#[derive(Debug)]
pub struct RestartRequired;
impl fmt::Display for RestartRequired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WSL prerequisites installed; restart Windows and rerun kit setup with the same version")
    }
}
impl Error for RestartRequired {}

pub(crate) struct Output {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}
pub(crate) trait Runner {
    fn output(&self, program: &str, args: &[&str]) -> io::Result<Output>;
    fn input(&self, _program: &str, _args: &[&str], _contents: &[u8]) -> io::Result<Output> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "stdin transport not implemented",
        ))
    }
    fn live(&self, program: &str, args: &[&str]) -> io::Result<Output> {
        self.output(program, args)
    }
}
pub(crate) struct HostRunner;
impl Runner for HostRunner {
    fn input(&self, program: &str, args: &[&str], contents: &[u8]) -> io::Result<Output> {
        use std::io::{Seek, Write};
        use std::process::Stdio;
        // File-backed stdin avoids pipe deadlocks, and tee output is discarded so
        // generated content is not echoed into logs or a pipe that could fill.
        let mut input = tempfile::tempfile()?;
        input.write_all(contents)?;
        input.rewind()?;
        let output = Command::new(program)
            .args(args)
            .stdin(Stdio::from(input))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()?;
        Ok(Output {
            code: output.status.code().unwrap_or(-1),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
    fn live(&self, program: &str, args: &[&str]) -> io::Result<Output> {
        let status = Command::new(program).args(args).status()?;
        Ok(Output {
            code: status.code().unwrap_or(-1),
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }
    fn output(&self, program: &str, args: &[&str]) -> io::Result<Output> {
        let output = Command::new(program).args(args).output()?;
        Ok(Output {
            code: output.status.code().unwrap_or(-1),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum WslState {
    NeedsPrerequisites,
    Ready,
    Blocked(String),
}
struct Inspection {
    state: WslState,
    distributions: Vec<String>,
}

pub fn setup(args: &SetupArgs) -> Result<()> {
    qualify_host()?;
    let runner = HostRunner;
    let inspection = inspect(&runner)?;
    if !args.download_only
        && inspection
            .distributions
            .iter()
            .any(|name| name.eq_ignore_ascii_case(DISTRO))
    {
        return resume_final_setup(&runner, args, &inspection);
    }
    let plan = setup_plan(args, &inspection);
    print!("{}", plan.render());
    if args.dry_run {
        return Ok(());
    }
    ensure_available(&inspection)?;
    if !args.yes && !crate::confirm_standard()? {
        return Err("setup cancelled".into());
    }
    if inspection.state == WslState::NeedsPrerequisites && !args.download_only {
        return enable_prerequisites(&runner);
    }
    let root = kit_root()?;
    // Validate the small bundle before downloading the large bootstrap image.
    let downloads = crate::windows_download::Downloads {
        bundle: crate::windows_download::download_bundle(&root, &args.version)?,
        image: crate::windows_download::download_image(&root)?,
    };
    println!("Retained upstream image: {}", downloads.image.display());
    println!("Retained flake bundle: {}", downloads.bundle.display());
    if args.download_only {
        println!(
            "Downloads complete. No distribution, installed command, configuration, or installation manifest was created."
        );
        return Ok(());
    }
    if Installation::path(&root).try_exists()? {
        return Err("an installation manifest already exists; refusing to overwrite installation preferences or resume an unverified distribution".into());
    }
    let manifest = prompt_windows_installation()?;
    stage_and_register(&runner, &root, &downloads, &args.version, manifest)?;
    crate::windows_provision::bootstrap(&runner, &root, args.no_activate)?;
    if !args.no_activate {
        crate::windows_finish::finish(&runner, &root, false)?;
    }
    Ok(())
}

fn resume_final_setup(
    runner: &impl Runner,
    args: &SetupArgs,
    inspection: &Inspection,
) -> Result<()> {
    if inspection.state != WslState::Ready {
        return Err("WSL must be ready before continuing setup".into());
    }
    let root = kit_root()?;
    let manifest = Installation::load(&root)?.ok_or(
        "builderkit already exists but no installation manifest proves ownership; refusing setup",
    )?;
    let status = manifest
        .status
        .wsl
        .as_ref()
        .ok_or("existing installation has no WSL checkpoint")?;
    if manifest.spec.platform != "windows"
        || status.distribution != DISTRO
        || status.requested_bundle_version != args.version
        || !matches!(
            status.stage,
            WslStage::BootstrapConfigured | WslStage::DefaultUserPending
        )
    {
        return Err("existing distribution is not at a resumable bootstrap checkpoint for this version; refusing to overwrite it".into());
    }
    let plan = Plan {
        title: "Builder Kit Windows setup continuation",
        platform: HostPlatform::Windows,
        lines: vec![
            format!(
                "Continue requested bundle {} from its bootstrap checkpoint.",
                args.version
            ),
            "Verify the distribution configuration matches host staging before any changes.".into(),
            if args.no_activate {
                "Validate final target without activation or restart.".into()
            } else {
                "Apply the final boot generation, restart only builderkit, and verify the student launch user and home.".into()
            },
        ],
        confirmation: if args.yes || args.dry_run {
            Confirmation::NotRequired
        } else {
            Confirmation::Standard
        },
    };
    print!("{}", plan.render());
    if args.dry_run {
        return Ok(());
    }
    if !args.yes && !crate::confirm_standard()? {
        return Err("setup cancelled".into());
    }
    crate::windows_finish::finish(runner, &root, args.no_activate)
}

fn prompt_windows_installation() -> Result<Installation> {
    let username = loop {
        let name = crate::prompt_required("Linux username")?;
        match crate::installation::validate_linux_username(&name) {
            Ok(()) => break name,
            Err(error) => eprintln!("{error}"),
        }
    };
    let full_name = crate::prompt_required("Full name")?;
    let email = crate::prompt_required("Git email")?;
    Ok(Installation::new_windows(
        username.clone(),
        User {
            full_name,
            email,
            home_directory: format!("/home/{username}").into(),
        },
    ))
}

fn stage_and_register(
    runner: &impl Runner,
    root: &Path,
    downloads: &crate::windows_download::Downloads,
    version: &str,
    mut manifest: Installation,
) -> Result<()> {
    // Recheck immediately before registration; never adopt an existing name.
    let inspection = inspect(runner)?;
    ensure_available(&inspection)?;
    if inspection.state != WslState::Ready {
        return Err("WSL prerequisites are no longer ready; registration was not attempted".into());
    }
    if Installation::path(root).try_exists()? {
        return Err("installation manifest already exists; refusing to overwrite it".into());
    }
    let disk = root.join("wsl");
    if disk.try_exists()? {
        return Err("WSL storage directory already exists; refusing to overwrite it".into());
    }
    let image = downloads
        .image
        .to_str()
        .ok_or("image path must be Unicode")?;
    let location = disk.to_str().ok_or("distribution path must be Unicode")?;
    let payload = crate::release::read_payload(&downloads.bundle)?;
    let flake = crate::replace_user_settings_block(&payload.flake, &manifest.render_settings()?)?;
    let configuration = root.join("nix");
    if configuration.try_exists()? {
        return Err(
            "configuration staging directory already exists; refusing to overwrite it".into(),
        );
    }
    fs::create_dir_all(&configuration)?;
    crate::write_atomically(&configuration.join("flake.nix"), flake.as_bytes())?;
    crate::write_atomically(&configuration.join("flake.lock"), payload.lock.as_bytes())?;
    manifest.status.wsl = Some(WslStatus {
        distribution: DISTRO.into(),
        image_version: crate::windows_download::IMAGE_VERSION.into(),
        requested_bundle_version: version.into(),
        stage: WslStage::RegistrationPending,
    });
    manifest.save(root)?;

    let registered = runner.output(
        "wsl.exe",
        &[
            "--install",
            "--from-file",
            image,
            "--name",
            DISTRO,
            "--location",
            location,
            "--no-launch",
        ],
    )?;
    ensure_command_success("register upstream NixOS-WSL image", &registered)?;
    let root_probe = runner.output(
        "wsl.exe",
        &[
            "--distribution",
            DISTRO,
            "--user",
            "root",
            "--exec",
            "/run/current-system/sw/bin/id",
            "-u",
        ],
    )?;
    ensure_command_success("verify root access", &root_probe)?;
    if decode_output(&root_probe.stdout)?.trim() != "0" {
        return Err("new WSL distribution did not report UID 0; setup remains incomplete".into());
    }
    manifest
        .status
        .wsl
        .as_mut()
        .ok_or("missing WSL setup status")?
        .stage = WslStage::Registered;
    manifest.save(root)?;
    Ok(())
}

pub(crate) fn ensure_command_success(operation: &str, output: &Output) -> Result<()> {
    if output.code != 0 {
        return Err(format!("could not {operation} (exit {}): {} {}. Operation did not complete; retained distribution/files were not deleted. Recovery entry: wsl.exe --distribution {DISTRO} --user root", output.code, decode_output(&output.stdout)?, decode_output(&output.stderr)?).into());
    }
    Ok(())
}

pub(crate) fn verify_owned_distribution(runner: &impl Runner, root: &Path) -> Result<()> {
    let list = runner.output("wsl.exe", &["--list", "--quiet"])?;
    ensure_command_success("enumerate WSL distributions", &list)?;
    let names = decode_output(&list.stdout)?;
    if !names
        .lines()
        .any(|name| name.trim().eq_ignore_ascii_case(DISTRO))
    {
        return Err("builderkit is not registered; no changes were made".into());
    }
    // Do not delete a foreign distro that reused the name. This works even when
    // Linux cannot boot: match the WSL registry storage directory to our layout.
    let location = runner.output(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            DISTRIBUTION_LOCATION,
        ],
    )?;
    ensure_command_success("identify WSL storage location", &location)?;
    let base: String = serde_json::from_str(&decode_output(&location.stdout)?)?;
    let actual = fs::canonicalize(&base)
        .map_err(|error| format!("cannot resolve registered WSL storage location: {error}"))?;
    let expected = fs::canonicalize(root.join("wsl"))?;
    if normalized_path(&actual)? != normalized_path(&expected)? {
        return Err(
            "builderkit storage does not match this installation; refusing to manage it".into(),
        );
    }
    Ok(())
}

fn normalized_path(path: &Path) -> Result<String> {
    let value = path
        .to_str()
        .ok_or("WSL storage path must be Unicode")?
        .to_owned()
        .replace('/', "\\");
    Ok(value
        .strip_prefix("\\\\?\\")
        .unwrap_or(&value)
        .trim_end_matches('\\')
        .to_lowercase())
}

pub(crate) fn qualify_host() -> Result<()> {
    // PROCESSOR_ARCHITEW6432 identifies the native host for an emulated process.
    let native = std::env::var_os("PROCESSOR_ARCHITEW6432")
        .or_else(|| std::env::var_os("PROCESSOR_ARCHITECTURE"));
    ensure_architecture(native.as_deref(), std::env::consts::ARCH)
}

pub(crate) fn kit_root() -> Result<std::path::PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .ok_or("USERPROFILE is not set")?;
    if !home.is_absolute() {
        return Err("USERPROFILE must be absolute".into());
    }
    Ok(home.join(".kit"))
}

pub(crate) fn ensure_ready(runner: &impl Runner) -> Result<()> {
    if inspect(runner)?.state != WslState::Ready {
        return Err("WSL is not ready; no installation changes were made".into());
    }
    Ok(())
}

fn ensure_architecture(native: Option<&std::ffi::OsStr>, process_arch: &str) -> Result<()> {
    let supported = native.map_or(process_arch == "x86_64", |arch| arch == "AMD64");
    if !supported {
        return Err("Windows setup currently requires native x86_64 Windows; ARM64/emulated installs are not qualified".into());
    }
    Ok(())
}

fn inspect(runner: &impl Runner) -> Result<Inspection> {
    let version = match runner.output("wsl.exe", &["--version"]) {
        Ok(output) => output,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Inspection {
                state: WslState::NeedsPrerequisites,
                distributions: Vec::new(),
            });
        }
        Err(error) => return Err(error.into()),
    };
    if version.code != 0 {
        // Inbox WSL and disabled WSL can both fail --version. Check feature
        // state rather than attempting repair of an unknown existing install.
        let features = runner.output(
            "powershell.exe",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                OPTIONAL_FEATURES,
            ],
        )?;
        if features.code == 0 && decode_output(&features.stdout)?.trim() == "disabled" {
            return Ok(Inspection {
                state: WslState::NeedsPrerequisites,
                distributions: Vec::new(),
            });
        }
        return Ok(Inspection { state: WslState::Blocked(
            "WSL version could not be determined. Install/enable current WSL with wsl --install --no-distribution, restart if requested, then rerun setup".into()), distributions: Vec::new() });
    }
    let text = decode_output(&version.stdout)?;
    let Some(version) = parse_wsl_version(&text) else {
        return Err("could not parse WSL version; no changes were made".into());
    };
    if version < (2, 4, 4) {
        return Ok(Inspection {
            state: WslState::Blocked(
                "WSL 2.4.4 or later is required; update WSL before rerunning setup".into(),
            ),
            distributions: Vec::new(),
        });
    }
    let status = runner.output("wsl.exe", &["--status"])?;
    if status.code != 0 {
        return Ok(Inspection {
            state: WslState::Blocked(format!(
                "WSL is installed but not ready: {}",
                decode_output(&status.stderr)?
            )),
            distributions: Vec::new(),
        });
    }
    let list = runner.output("wsl.exe", &["--list", "--quiet"])?;
    if list.code != 0 {
        return Err("cannot enumerate existing WSL distributions; refusing setup".into());
    }
    let distributions = decode_output(&list.stdout)?
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    Ok(Inspection {
        state: WslState::Ready,
        distributions,
    })
}

fn ensure_available(inspection: &Inspection) -> Result<()> {
    if let WslState::Blocked(reason) = &inspection.state {
        return Err(reason.clone().into());
    }
    if inspection
        .distributions
        .iter()
        .any(|name| name.eq_ignore_ascii_case(DISTRO))
    {
        return Err(
            "a builderkit distribution already exists; refusing to overwrite or assume ownership"
                .into(),
        );
    }
    Ok(())
}

fn enable_prerequisites(runner: &impl Runner) -> Result<()> {
    let result = runner.output(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", ENABLE_WSL],
    )?;
    if !matches!(result.code, 0 | 3010) {
        return Err(format!(
            "WSL prerequisite enablement failed ({}): {}",
            result.code,
            decode_output(&result.stderr)?
        )
        .into());
    }
    if result.code == 3010 || inspect(runner)?.state != WslState::Ready {
        return Err(RestartRequired.into());
    }
    println!("WSL prerequisites are ready. Rerun kit setup with the same version to continue.");
    Ok(())
}

fn setup_plan(args: &SetupArgs, inspection: &Inspection) -> Plan {
    let mut lines = vec![format!(
        "Use explicitly requested bundle release {}.",
        args.version
    )];
    match &inspection.state {
        WslState::NeedsPrerequisites if !args.download_only => lines.extend([
            "Request Windows administrator approval to enable WSL without installing a default distribution.".into(),
            "Stop after prerequisites; restart Windows if required and rerun setup.".into(),
        ]),
        WslState::NeedsPrerequisites => lines.push("Download-only mode will not enable WSL.".into()),
        WslState::Ready => lines.push("WSL is available and meets the minimum version requirement.".into()),
        WslState::Blocked(reason) => lines.push(format!("Stop without changes: {reason}")),
    }
    if inspection
        .distributions
        .iter()
        .any(|name| name.eq_ignore_ascii_case(DISTRO))
    {
        lines.push(
            "Stop: a builderkit distribution already exists; nothing will be overwritten.".into(),
        );
    }
    if inspection.state == WslState::Ready || args.download_only {
        lines.extend([
            format!(
                "Download bundle {} from {}.",
                args.version,
                crate::release::REPOSITORY_URL
            ),
            format!(
                "Download upstream NixOS-WSL {} from {}.",
                crate::windows_download::IMAGE_VERSION,
                crate::windows_download::IMAGE_REPOSITORY
            ),
            "Retain downloads under %USERPROFILE%\\.kit.".into(),
        ]);
        if args.download_only {
            lines.push(
                "Stop after downloads without writing configuration or an installation manifest."
                    .into(),
            );
        } else {
            lines.extend([
                "Collect Linux username, full name, and Git email; write preferences to the installation manifest.".into(),
                "Stage the personalized flake and lock under %USERPROFILE%\\.kit\\nix.".into(),
                "Register the upstream image as builderkit without interactive launch and verify root access.".into(),
                "Back up /etc/nixos, transfer configuration over stdin, and validate the bootstrap target.".into(),
                if args.no_activate { "Stop after validation without activation; installation remains incomplete.".into() }
                else { "Activate the bootstrap configuration and verify the student account; leave nixos as the launch user.".into() },
                if args.no_activate { "Installation remains incomplete until activation and default-user migration succeed.".into() }
                else { "Apply the final boot generation, restart only builderkit, and verify the default student user/home before marking setup complete.".into() },
            ]);
        }
    }
    Plan {
        title: "Builder Kit Windows setup plan",
        platform: HostPlatform::Windows,
        lines,
        confirmation: if args.yes || args.dry_run {
            Confirmation::NotRequired
        } else {
            Confirmation::Standard
        },
    }
}

fn parse_wsl_version(output: &str) -> Option<(u32, u32, u32)> {
    // The first line is WSL's version, independent of the localized label.
    output
        .lines()
        .find(|line| !line.trim().is_empty())?
        .split_whitespace()
        .find_map(|token| {
            let parts: Vec<_> = token.split('.').collect();
            if !(3..=4).contains(&parts.len()) {
                return None;
            }
            let values = parts
                .iter()
                .map(|part| part.parse::<u32>())
                .collect::<std::result::Result<Vec<_>, _>>()
                .ok()?;
            Some((values[0], values[1], values[2]))
        })
}

pub(crate) fn decode_output(bytes: &[u8]) -> Result<String> {
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.contains(&0) {
        let bytes = bytes.strip_prefix(&[0xff, 0xfe]).unwrap_or(bytes);
        if !bytes.len().is_multiple_of(2) {
            return Err("invalid UTF-16 WSL output".into());
        }
        let units = bytes
            .chunks_exact(2)
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .collect::<Vec<_>>();
        Ok(String::from_utf16(&units)?)
    } else {
        Ok(String::from_utf8(bytes.to_vec())?
            .trim_start_matches('\u{feff}')
            .to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::VecDeque, ffi::OsString};
    struct Mock {
        calls: RefCell<Vec<(String, Vec<String>)>>,
        results: RefCell<VecDeque<io::Result<Output>>>,
    }
    impl Mock {
        fn new(results: Vec<io::Result<Output>>) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                results: RefCell::new(results.into()),
            }
        }
    }
    impl Runner for Mock {
        fn output(&self, program: &str, args: &[&str]) -> io::Result<Output> {
            self.calls.borrow_mut().push((
                program.into(),
                args.iter().map(|s| (*s).to_owned()).collect(),
            ));
            self.results
                .borrow_mut()
                .pop_front()
                .expect("unexpected command")
        }
    }
    #[expect(
        clippy::unnecessary_wraps,
        reason = "mock success responses share the runner result type"
    )]
    fn ok(text: &str) -> io::Result<Output> {
        Ok(Output {
            code: 0,
            stdout: text.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }
    #[test]
    fn download_only_plan_does_not_claim_to_enable_or_provision() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "kit",
            "setup",
            "--version",
            "2026.09.0",
            "--download-only",
        ])
        .unwrap();
        let crate::Command::Setup(args) = cli.command else {
            panic!("expected setup");
        };
        let inspection = Inspection {
            state: WslState::NeedsPrerequisites,
            distributions: Vec::new(),
        };
        let plan = setup_plan(&args, &inspection).render();
        assert!(plan.contains(crate::windows_download::IMAGE_VERSION));
        assert!(plan.contains("will not enable WSL"));
        assert!(!plan.contains("Request Windows administrator approval"));
        assert!(plan.contains("Stop after downloads"));
    }

    fn registration_fixture(root: &Path) -> crate::windows_download::Downloads {
        let image = root.join("base image.wsl");
        fs::write(&image, b"mock image; WSL validates this at runtime").unwrap();
        let bundle = root.join("bundle.tar.gz");
        let gzip = flate2::write::GzEncoder::new(
            fs::File::create(&bundle).unwrap(),
            flate2::Compression::default(),
        );
        let mut tar = tar::Builder::new(gzip);
        for (name, data) in [
            (
                "flake.nix",
                "# BEGIN BUILDER-KIT USER SETTINGS\n# END BUILDER-KIT USER SETTINGS\n# BEGIN BUILDER-KIT MANAGED IMPLEMENTATION",
            ),
            ("flake.lock", "{}"),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, data.as_bytes()).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
        crate::windows_download::Downloads { image, bundle }
    }

    fn windows_manifest() -> Installation {
        Installation::new_windows(
            "student".into(),
            User {
                full_name: "Student ${notNix}".into(),
                email: "student@example.com".into(),
                home_directory: "/home/student".into(),
            },
        )
    }

    #[test]
    fn registers_only_named_distribution_and_stages_preferences() {
        let temp = tempfile::tempdir().unwrap();
        let downloads = registration_fixture(temp.path());
        let mock = Mock::new(vec![
            ok("WSL version: 2.5.0"),
            ok("ready"),
            ok("Ubuntu"),
            ok("installed"),
            ok("0\n"),
        ]);
        stage_and_register(
            &mock,
            temp.path(),
            &downloads,
            "2026.09.0",
            windows_manifest(),
        )
        .unwrap();
        let manifest = Installation::load(temp.path()).unwrap().unwrap();
        assert!(!manifest.status.managed);
        assert!(manifest.status.bundle_version.is_none());
        assert_eq!(manifest.status.wsl.unwrap().stage, WslStage::Registered);
        let flake = fs::read_to_string(temp.path().join("nix/flake.nix")).unwrap();
        assert!(flake.contains("/home/student"));
        assert!(flake.contains("\\${notNix}"));
        let calls = mock.calls.borrow();
        assert_eq!(calls[3].1[0..2], ["--install", "--from-file"]);
        assert_eq!(calls[3].1[3..5], ["--name", DISTRO]);
        assert_eq!(calls[3].1.last().unwrap(), "--no-launch");
        assert_eq!(
            calls[4].1,
            [
                "--distribution",
                DISTRO,
                "--user",
                "root",
                "--exec",
                "/run/current-system/sw/bin/id",
                "-u"
            ]
        );
    }

    #[test]
    fn registration_failure_retains_pending_state_without_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let downloads = registration_fixture(temp.path());
        let mock = Mock::new(vec![
            ok("WSL version: 2.5.0"),
            ok("ready"),
            ok(""),
            Ok(Output {
                code: 1,
                stdout: Vec::new(),
                stderr: b"registration failed".to_vec(),
            }),
        ]);
        assert!(
            stage_and_register(
                &mock,
                temp.path(),
                &downloads,
                "2026.09.0",
                windows_manifest()
            )
            .is_err()
        );
        let manifest = Installation::load(temp.path()).unwrap().unwrap();
        assert_eq!(
            manifest.status.wsl.unwrap().stage,
            WslStage::RegistrationPending
        );
        assert!(!manifest.status.managed);
        assert_eq!(mock.calls.borrow().len(), 4);
    }

    #[test]
    fn native_arch_only() {
        assert!(ensure_architecture(Some(&OsString::from("AMD64")), "x86_64").is_ok());
        assert!(ensure_architecture(Some(&OsString::from("ARM64")), "x86_64").is_err());
    }
    #[test]
    fn parses_localized_utf16_output() {
        let bytes = "Version WSL : 2.4.4.0\r\nVersion noyau : 6.6.0\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        assert_eq!(
            parse_wsl_version(&decode_output(&bytes).unwrap()),
            Some((2, 4, 4))
        );
        assert!(decode_output(&[0xff, 0xfe, 0]).is_err());
    }
    #[test]
    fn missing_wsl_is_read_only() {
        let mock = Mock::new(vec![Err(io::ErrorKind::NotFound.into())]);
        assert_eq!(inspect(&mock).unwrap().state, WslState::NeedsPrerequisites);
        assert_eq!(mock.calls.borrow().len(), 1);
    }
    #[test]
    fn rejects_old_or_unknown_wsl_without_mutation() {
        let mock = Mock::new(vec![ok("WSL version: 2.4.3.0")]);
        assert!(ensure_available(&inspect(&mock).unwrap()).is_err());
        assert_eq!(mock.calls.borrow().len(), 1);
        let mock = Mock::new(vec![ok("unrecognized output")]);
        assert!(inspect(&mock).is_err());
    }
    #[test]
    fn refuses_existing_distro_and_leaves_other_distros_alone() {
        for (names, allowed) in [("Ubuntu\r\n", true), ("Ubuntu\r\nBUILDERKIT\r\n", false)] {
            let mock = Mock::new(vec![ok("WSL version: 2.5.0.0"), ok("ready"), ok(names)]);
            assert_eq!(ensure_available(&inspect(&mock).unwrap()).is_ok(), allowed);
            assert_eq!(mock.calls.borrow()[2].1, ["--list", "--quiet"]);
        }
    }
    #[test]
    fn disabled_features_are_distinguished_from_unknown_installations() {
        for (feature_state, needs_prerequisites) in [("disabled", true), ("enabled", false)] {
            let mock = Mock::new(vec![
                Ok(Output {
                    code: 1,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                }),
                ok(feature_state),
            ]);
            assert_eq!(
                inspect(&mock).unwrap().state == WslState::NeedsPrerequisites,
                needs_prerequisites
            );
            assert_eq!(mock.calls.borrow()[1].0, "powershell.exe");
            assert_eq!(mock.calls.borrow()[1].1.last().unwrap(), OPTIONAL_FEATURES);
        }
    }

    #[test]
    fn cancelled_elevation_does_not_continue() {
        let mock = Mock::new(vec![Ok(Output {
            code: 1,
            stdout: Vec::new(),
            stderr: b"UAC cancelled".to_vec(),
        })]);
        assert!(
            enable_prerequisites(&mock)
                .unwrap_err()
                .to_string()
                .contains("UAC cancelled")
        );
        assert_eq!(mock.calls.borrow().len(), 1);
    }

    #[test]
    fn enablement_uses_fixed_elevated_command_and_reports_restart() {
        let mock = Mock::new(vec![Ok(Output {
            code: 3010,
            stdout: Vec::new(),
            stderr: Vec::new(),
        })]);
        assert!(
            enable_prerequisites(&mock)
                .unwrap_err()
                .is::<RestartRequired>()
        );
        let calls = mock.calls.borrow();
        assert_eq!(calls[0].0, "powershell.exe");
        assert_eq!(calls[0].1.last().unwrap(), ENABLE_WSL);
        assert!(ENABLE_WSL.contains("--no-distribution"));
    }
}
