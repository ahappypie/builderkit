//! Windows host adapter. Tests inject command results; no WSL invocation in tests.
use crate::{Confirmation, HostPlatform, Plan, SetupArgs};
use std::{error::Error, fmt, io, process::Command};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const DISTRO: &str = "Builder-Kit";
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

struct Output {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}
trait Runner {
    fn output(&self, program: &str, args: &[&str]) -> io::Result<Output>;
}
struct HostRunner;
impl Runner for HostRunner {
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
    // PROCESSOR_ARCHITEW6432 identifies the native host for an emulated process.
    let native = std::env::var_os("PROCESSOR_ARCHITEW6432")
        .or_else(|| std::env::var_os("PROCESSOR_ARCHITECTURE"));
    ensure_architecture(native.as_deref(), std::env::consts::ARCH)?;
    let runner = HostRunner;
    let inspection = inspect(&runner)?;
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
    let home = std::env::var_os("USERPROFILE")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .ok_or("USERPROFILE is not set")?;
    if !home.is_absolute() {
        return Err("USERPROFILE must be an absolute Windows path".into());
    }
    let downloads = crate::windows_download::prepare(&home.join(".kit"), &args.version)?;
    println!("Retained upstream image: {}", downloads.image.display());
    println!("Retained flake bundle: {}", downloads.bundle.display());
    if args.download_only {
        println!(
            "Downloads complete. No distribution, installed command, configuration, or installation manifest was created."
        );
        return Ok(());
    }
    Err("Downloads complete; Windows distribution registration and provisioning are not implemented yet. Rerun with --download-only to download without setup.".into())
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
            "a Builder-Kit distribution already exists; refusing to overwrite or assume ownership"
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
            "Stop: a Builder-Kit distribution already exists; nothing will be overwritten.".into(),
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
            "Retain downloads under %USERPROFILE%\\.kit; do not register a distribution yet."
                .into(),
        ]);
        if args.download_only {
            lines.push(
                "Stop after downloads without writing configuration or an installation manifest."
                    .into(),
            );
        } else {
            lines.push("Stop after downloads: Windows registration and provisioning are not implemented yet.".into());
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

fn decode_output(bytes: &[u8]) -> Result<String> {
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
        for (names, allowed) in [("Ubuntu\r\n", true), ("Ubuntu\r\nbuilder-kit\r\n", false)] {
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
