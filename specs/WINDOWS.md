# Builder Kit Windows and WSL Specification

## 1. Purpose and architecture

Students download the native Windows `kit.exe` and run `kit setup`. The CLI enables
WSL when necessary, downloads a pinned upstream NixOS-WSL base image and a Builder
Kit flake bundle, collects user information, and initializes the environment.
Builder Kit does not build or distribute its own WSL image. The distribution's
fixed registration name is `builderkit`; customization is not supported yet.
Shortcuts can target `wsl.exe --distribution builderkit`.

```text
Windows host
└── kit.exe
    ├── installation.yaml: authoritative preferences and installation status
    ├── retained upstream nixos.wsl and Builder Kit bundle downloads
    └── wsl.exe: installation, lifecycle, and explicit command execution
        └── Builder Kit-owned NixOS-WSL distribution
            ├── /etc/nixos/flake.nix
            ├── /etc/nixos/flake.lock
            └── NixOS and Home Manager-managed user environment
```

All orchestration lives in the Windows CLI. Linux operations use fixed commands
through `wsl.exe --exec`, not a separate service, local RPC protocol, or helper
script. NixOS and Home Manager create accounts and configure the final environment
declaratively.

## 2. Upstream installation contract

Reference: <https://nix-community.github.io/NixOS-WSL/install.html>.

Upstream currently documents:

- Store-distributed WSL 2 on supported Windows 10/11 releases.
- Download `nixos.wsl` from the NixOS-WSL GitHub releases.
- WSL 2.4.4 or later supports:

  ```text
  wsl --install --from-file nixos.wsl
  ```

- `--name` and `--location` customize registration name and disk location.
- Older WSL versions can use `wsl --import <name> <location> nixos.wsl --version 2`.
- The default Linux user is `nixos`, in the `wheel` group.
- Channel-based use of `nixos-rebuild` requires an initial channel update.

Builder Kit targets the modern `--install --from-file` path, requires WSL 2.4.4
or later, and asks users to update older installations rather than implementing
multiple installation strategies initially. It pins a tested upstream release
and asset URL; it does not resolve upstream `latest` during setup. Initial
qualification is native Windows x86_64 with an x86_64 Linux image. Windows ARM64
is out of scope until the full native architecture path is tested.

The image version and Builder Kit bundle version are separate. An explicit
bundle CalVer selects the configuration; the CLI's tested installation contract
selects the upstream base image, like the upstream installer on macOS.

## 3. Host prerequisite detection

Before mutation, inspect:

1. Native Windows architecture, OS version, and process elevation.
2. WSL installation/version and WSL 2 readiness, including virtualization features.
3. Whether a restart or WSL update is needed.
4. Existing Builder Kit manifest and distribution registration.
5. Disk capacity for downloads, the distribution disk, and Nix store growth.

Reject unsupported architectures and ambiguous ownership. Never overwrite,
reconfigure, terminate, or unregister an unrelated distribution. A matching name
alone is not evidence of Builder Kit ownership. Do not change the host's default
WSL distribution as a side effect of setup.

## 4. Installation directories and manifest

Use a stable Windows user-owned root independent of the download directory and
current working directory:

```text
%USERPROFILE%\.kit\
├── installation.yaml
├── installer\             # retained upstream image, with its release identity
├── releases\              # retained Builder Kit bundles by version
├── nix\                   # host-rendered configuration staging
├── wsl\                   # explicitly selected distribution storage location
├── backups\
└── logs\
```

The active NixOS configuration is `/etc/nixos/flake.nix` and the adjacent lock file
inside the distribution. Host staging is not a second editable source of truth.
The executable remains outside the distribution and Nix store. Its permanent
Windows command/PATH installation mechanism must be selected before implementation;
macOS's `~/.local/bin` must not be assumed to be on Windows PATH.

Follow the versioned YAML `Installation` model in [INSTALLATION.md](INSTALLATION.md),
extended deliberately for `spec.platform: windows`, Linux user preferences, and
WSL operational status. Record distribution identity, upstream image release,
bundle version, and CLI version separately. The shared parser supports Darwin
and Windows specs; Windows home directories are Linux paths, not Windows paths.

No passwords, tokens, API keys, private keys, or other secrets belong in the
manifest, generated flake, command arguments, or logs. Direct generated-flake
edits are not preserved by managed updates; preferences belong in `spec`.

## 5. Setup flow

### 5.1 Plan, prerequisites, and restart

`kit setup --version <YYYY.MM.PATCH>` prints a concrete plan before mutation and
requires confirmation unless `--yes` is supplied. It names the requested bundle
version, upstream image version, source repositories, intended distribution name,
storage/configuration paths, and privilege/restart requirements. Keep internal
Nix settings delimiters and trust implementation details out of student-facing
steps.

If WSL is absent, request elevation for the supported prerequisite installation,
equivalent to `wsl.exe --install --no-distribution`. Do not install an unrelated
default distribution. Inspect the result; when Windows requires a restart, stop
with a distinct restart-required status and ask the user to rerun setup. Never
restart the host automatically or continue into image setup while prerequisites
are incomplete.

`--dry-run` performs no mutation/download. A download-only mode, if offered,
retains artifacts without registering a distribution or marking setup complete.

### 5.2 Downloads and preferences

Once prerequisites are ready:

1. Download the pinned upstream `nixos.wsl` from
   <https://github.com/nix-community/NixOS-WSL>.
2. Download the explicitly selected WSL flake bundle from the Builder Kit release
   repository. It contains exactly `flake.nix` and `flake.lock`.
3. Stage downloads under temporary names, check transfer/archive validity, then
   retain them under versioned paths. Trust GitHub/hosting/CDN and HTTPS; no
   separate signing key or signed-release protocol is required.
4. Collect Linux username, full name, and Git email. A Windows account name may
   seed a suggestion only after validation; never reuse a domain-qualified
   `whoami` value blindly. Derive the Linux home directory from the chosen name.
5. Save preferences to `installation.yaml` without marking setup complete. Render
   the configuration from its spec using the shared settings renderer.

Use a conservative Linux username policy and reject reserved/system/bootstrap
names. Additional tool preferences require explicit schema support.

### 5.3 Initialize the upstream image

Register only the intended new distribution, using explicit arguments equivalent
to:

```text
wsl.exe --install --from-file <retained-image> --name builderkit --location <disk-directory>
```

Any supported no-launch option and upstream first-launch behavior must be tested
against the pinned WSL/image pair; do not assume setup is ready immediately after
registration returns. Retain the upstream `nixos` bootstrap configuration until
the student account has been successfully created.

Use root explicitly for provisioning, for example:

```text
wsl.exe --distribution builderkit --user root --exec <known-command> <arguments>
```

Probe readiness using known commands. Back up the upstream `/etc/nixos` flake/config
files that will be replaced. Transfer the generated flake and lock to fixed
staging paths, then atomically rename each file into `/etc/nixos`. Transfer bytes
via stdin or a validated Windows-to-WSL path and fixed copy commands; never embed
user values into shell command strings. Do not expose arbitrary command/path
execution through the public CLI.

Bootstrap rebuilding must use explicit flake targets and the adjacent lock file,
without implicit lock changes. Upstream's documented `nix-channel --update` step
is for channel-based rebuilding; qualify a flake-based bootstrap invocation
against the pinned image instead of silently refreshing channels/dependencies.

### 5.4 Create the student account and change default user

Use staged declarative configuration:

1. Apply a generation that creates the student account and Home Manager
   environment while retaining the upstream bootstrap account/default user.
2. After success, set `wsl.defaultUser` to the student. Apply the NixOS-WSL-required
   boot/default-user transition for the pinned release.
3. Perform only the necessary distribution-specific lifecycle operations through
   `wsl.exe`. Do not shut down all WSL distributions.
4. Launch without `--user` and verify the effective username and home directory.
5. Mark installation complete only after that normal launch succeeds.

The installation page does not specify the complete default-user transition;
its precise rebuild/termination/root-launch sequence must be qualified against
upstream documentation and a Windows test machine. Do not assume `switch` alone
changes the next WSL launch user.

Do not run `useradd`, `adduser`, `passwd`, imperative package installation, or
unmanaged dotfile creation during setup. Privileged operations use explicit root
execution, not a shared account password. The generated configuration must define
and explain its sudo/recovery policy. User password setup, if desired, is a
separate explicit runbook action, not a stored secret.

## 6. Updates and self-updates

`kit update --version <CalVer>` operates on the already-owned distribution:

1. Require a completed managed Windows manifest, a matching WSL registration
   storage path, and a normal student launch matching the declared username,
   UID 1001, and home. Username/home/UID migrations are not supported.
2. Fetch only the requested flake bundle and render settings from manifest
   `spec`. Setup uses the same bundle downloader plus a separate base-image
   downloader; there is no update-specific downloader.
3. Acquire the host `update.lock` and retain unique per-update backups of both
   Windows and Linux flake files and the manifest. Snapshot active bytes and
   reject concurrent changes before replacement.
4. Transfer a candidate under `/etc/nixos.builderkit-updates/update-*/candidate`.
   Evaluate the final target's complete derivation, default user, UID, and home
   using the shipped lockfile with `--no-update-lock-file`. Never update inputs.
5. Replace each active file atomically, then use the shared root rebuild helper
   to `switch` the final `x86_64-linux` target (not the bootstrap target). Verify
   normal student launch again before syncing host staging and bundle status.
6. On replacement/activation/commit failure, restore prior Linux and host files
   and manifest where possible. Report the original error, any restoration
   errors, and backup locations. File restoration does not guarantee system
   rollback after partial activation; retain native NixOS generation recovery
   instructions.
7. On success, update only installed bundle status. Run GC unless disabled with
   `--no-gc`; GC failures warn rather than fail the committed update.

Backups are retained under `%USERPROFILE%\\.kit\\backups\\update-*` on Windows and
`/etc/nixos.builderkit-updates/update-*` inside Linux. Updates do not reinstall
the base image, recreate/unregister the distribution, repeat the default-user
migration, or automatically terminate WSL. Boot-time changes may require a later,
explicit restart of only `builderkit` after saving work. The recorded upstream
image release remains bootstrap provenance, not a second update channel.

`--check` checks availability without downloads/writes. `--dry-run` inspects and
plans without downloads/writes. `--no-activate` stages and validates a separate
candidate, leaving active files and installed status unchanged. Same-version
requests are no-ops; downgrades are refused. The update lock prevents concurrent
updates; after a crash, stale locks require inspection/manual recovery. Runtime
qualification of the update path remains on the separate Windows machine.

`kit self-update` is separate from bundle updates. Windows executable replacement
must account for running `.exe` locking; do not reuse macOS's direct rename
strategy without qualification. Neither update operation changes the other
component's version.

## 7. Eject and uninstall

`kit eject` means the student assumes ownership of the working configuration. Back
up configuration and manifest, mark the installation detached, and refuse later
managed bundle updates. Leave accounts, configuration, distribution, and user
files intact. Require the normal ejection acknowledgement.

`kit uninstall [--dry-run] [--yes]` is the explicit destructive operation.
It requires the Windows installation manifest and verifies that the registered
`builderkit` storage directory matches `%USERPROFILE%\\.kit\\wsl` through the
current user's WSL registry. A matching name alone is insufficient. It then runs
only `wsl.exe --unregister builderkit`, permanently deleting all Linux files,
including student home directories. Back up or export the distribution first.
WSL itself, Windows optional features, and other distributions are not removed
or disabled. Setup, update, and eject must never unregister as cleanup/recovery.

Interactive uninstall requires literal `UNINSTALL`; `--yes` skips that prompt.
Dry-run performs read-only inspection, without unregistering or writing state.
After verified removal, retain the host-side files and manifest, clear managed
and installed-bundle status, and set the WSL stage to `uninstalled`. Failures do
not claim successful removal or update the manifest. Print `scoop uninstall builderkit`
for the user to remove the binary separately; do not invoke Scoop automatically.

## 8. Failure behavior and testing

- Failed downloads do not publish partial artifacts.
- Failed registration/provisioning retains logs and downloaded artifacts, does not
  mark setup complete, and does not delete the distribution automatically.
- Reruns must distinguish owned incomplete setup from unrelated installations;
  resume only from explicitly recorded/validated stages, never by guessing.
- Preserve an explicit root recovery entry point and the known working bootstrap
  path until default-user migration is verified.
- Print the failed operation, version, log/backup paths, and next supported action.
- Unit-test command planning, argument vectors, manifest rendering, state
  transitions, and failure handling with mocks. No WSL lifecycle or host feature
  changes in normal developer tests.
- End-to-end tests run only on an isolated Windows machine/VM with WSL 2 and
  virtualization support; macOS validation is not Windows qualification.

## 9. Implementation progress

The initial host adapter lives in `rust/kit/src/windows.rs` within the existing
`kit` executable. It currently implements native x86_64 qualification, read-only
WSL version/status/distribution probes, UTF-8/UTF-16 output decoding, conservative
optional-feature detection, and prerequisite enablement through a fixed elevated
Windows command. Enabled-but-unhealthy or unrecognized existing installs stop
without automatic repair. Unowned/conflicting `builderkit` registrations are
refused; verified setup checkpoints may continue as described below.

After prerequisite installation, setup stops for a rerun. Restart-required
outcomes use process exit code 3010; the CLI never restarts Windows itself.
Image/bundle downloads are now implemented. The pinned bootstrap image is
NixOS-WSL `2611.7.3`, asset `nixos.wsl` (native x86_64). The bundle asset is
`builderkit-wsl-<CalVer>.tar.gz` under the corresponding `bundle/<CalVer>` GitHub
release. The bundle release workflow publishes both Darwin and WSL assets;
the requested WSL asset must be published before testing setup or updates.

`kit setup --version <CalVer> --download-only` retains the validated bundle and
upstream image without registration, manifest creation, or installed CLI changes.
Normal setup enables missing prerequisites first and stops for a rerun. Once
ready, it downloads artifacts, collects Linux identity, renders host staging files
under `%USERPROFILE%\\.kit\\nix`, and saves a Windows manifest with incomplete status.
It registers the image as `builderkit` at `%USERPROFILE%\\.kit\\wsl` using
`--no-launch`, then checks UID 0 through an explicit root `--exec id -u` call.
`status.wsl.stage` advances from `registrationPending` to `registered` only after
that probe succeeds. `status.wsl.requestedBundleVersion` records intent, while
`status.bundleVersion` remains unset and `status.managed` remains false.

Setup next backs up `/etc/nixos` to `/etc/nixos.builderkit-backup`, transfers the
personalized flake and lock via stdin to fixed root-only staging paths, and
evaluates the bootstrap target and its default user without updating locks. A
bundle without `x86_64-linux-bootstrap` is rejected before replacing active files.
`--no-activate` stops after evaluation. Otherwise the CLI installs the files,
invokes the bootstrap `nixos-rebuild switch`, and verifies the student UID/home.
Successful bootstrap advances `status.wsl.stage` to `bootstrapConfigured`, but
leaves `managed: false` and the installed bundle version unset. Rebuild output is
streamed to the terminal. Failures during replacement/activation restore the
prior flake files, not partially applied system state; backup files are retained.

Setup now completes the upstream default-user transition: apply the final
`x86_64-linux` target with `nixos-rebuild boot`, terminate only `builderkit`, launch
an immediate root `--exec true`, terminate again, then launch without `--user` and
verify username, UID 1001, and HOME. Only then does `status.wsl.stage` become
`complete`, `managed` become true, and `bundleVersion` record the selected release.

A rerun with the same `--version` may continue from `bootstrapConfigured` or
`defaultUserPending`. The CLI requires a matching Windows manifest and verifies
that both active flake files exactly match host staging before any boot/restart
operation. Other existing distributions/checkpoints remain refused. `--dry-run`
only plans continuation; `--no-activate` validates without boot or lifecycle
changes. Failed default-user migration leaves an incomplete checkpoint and root
recovery access; it does not unregister the distribution or claim system rollback.

Upstream transition reference:
<https://nix-community.github.io/NixOS-WSL/how-to/change-username.html>.
Runtime validation still occurs on the separate Windows test machine.

Downloads use temporary files and retain prior artifacts on failed replacement.
Image validation checks only the initial gzip/tar entry; complete installation
validity is checked by WSL during registration. Windows runtime behavior must be
qualified on the separate physical test machine; unit tests use mock command
outputs only. Existing macOS setup/update dispatch is unchanged.

Windows bundle updates now live in `rust/kit/src/windows_update.rs`, with shared
bundle/base-image download functions and setup transport/rebuild/student checks.
Mock tests cover success, check/dry-run/cancellation, candidate-only validation,
identity changes, partial replacement/activation/status failures, restoration
errors, concurrent edits, unique backups, and GC behavior. The newly added update
path still requires qualification on the physical Windows machine.

## 10. Acceptance criteria

1. A clean supported Windows user downloads only `kit.exe` and runs setup.
2. Missing prerequisites request appropriate elevation and stop for restart when
   required without installing an unrelated distribution.
3. Setup uses a pinned upstream image plus a separately versioned flake bundle.
4. All Linux provisioning uses fixed direct `wsl.exe --exec` invocations.
5. `/etc/nixos/flake.nix` and `flake.lock` are complete standalone artifacts.
6. Preferences live in the host YAML manifest; NixOS/Home Manager create and
   configure the real Linux account declaratively.
7. Normal launch enters the intended user before installation is marked complete.
8. Updates/ejection preserve user data and never unregister a distribution.
9. Assembly only copies checked-in locks; dependency changes require explicit
   `nix flake update` in the maintainer release workflow.
