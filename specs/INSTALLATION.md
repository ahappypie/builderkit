# Installation manifest (current pre-production contract)

This document supersedes the older installation JSON/state and settings-preservation
contracts for the current macOS preview. The current release is pre-production;
no migration from `state/installation.json` is provided.

## Location and ownership

`~/.kit/installation.yaml` is the source of truth for user preferences. `spec` is
user-editable; `status` is maintained by kit. Do not store secrets in either.

```yaml
apiVersion: kit.watershed.technology/v1alpha1
kind: Installation
spec:
  platform: darwin
  users:
    easton:
      fullName: Easton Student
      email: easton@example.com
      homeDirectory: /Users/easton
status:
  managed: true
  bundleVersion: '2026.09.0'
  cliVersion: '0.0.3'
```

The current Darwin implementation supports exactly one user: the current macOS
login account, with its existing home directory. It never creates another macOS
account. Hostname is left unchanged, and Git uses `main` as the default branch
through the shared Home Manager configuration; neither is a manifest preference.
Missing `status` means setup has not completed. Unknown fields, kinds, and API versions are rejected
before mutation to avoid silently ignoring misspelled preferences.

Windows uses the same envelope with `spec.platform: windows`, one validated
Linux username, and `homeDirectory: /home/<username>`. Optional `status.wsl`
records `distribution`, `imageVersion`, `requestedBundleVersion`, and `stage`
(`registrationPending`, `registered`, `bootstrapConfigured`, `defaultUserPending`,
`complete`, or `uninstalled`). Bootstrap activation creates the student environment but retains
`nixos` as the WSL default user. Registration does not mark installation complete
or advance the installed bundle version. Only the verified normal student launch
after the final boot/WSL restart transition sets `managed: true` and bundleVersion. On macOS, `status.wsl` is omitted and is not accepted in a Darwin manifest.

Future API versions must have explicit parsing/conversion support. The manifest
API version, generated settings schema, bundle CalVer, and CLI version are
separate compatibility axes.

## Setup and updates

- Download-only setup does not write a manifest, configuration, or installed CLI.
- Setup saves collected preferences before installation/activation. Only successful
  activation sets `status.managed` and records installed bundle and CLI versions.
- No-activation setup may save desired preferences, but does not mark setup complete.
- Updates render the requested release's settings from `spec`, not from the
  installed flake. Direct edits to generated `~/.kit/nix/flake.nix` are not preserved.
- Update backups include `installation.yaml`, `flake.nix`, and `flake.lock`.
- Successful activation advances `status.bundleVersion`; failed validation or
  activation restores configuration files and does not advance status. File
  restoration does not undo partially completed macOS activation side effects.
- `kit` remains independent of Nix at `~/.local/bin/kit`.

## Windows bundle updates

A completed Windows installation can be updated in place with an explicit bundle
version. Only `status.bundleVersion` advances after successful final-target
activation and student verification; `cliVersion`, WSL bootstrap image metadata,
and the original setup intent remain unchanged. Username/home/UID migrations
are refused. Candidate-only validation does not alter installed status or the
active host/Linux files. Setup and update share a bundle downloader; only setup
calls the separate base-image downloader.

## Uninstall

`kit uninstall` retains this manifest and all host-side `.kit` files. After
verified environment removal, it sets `status.managed: false`, clears
`status.bundleVersion`, and sets `status.wsl.stage: uninstalled` on Windows.
`status.cliVersion` is preserved: binary removal is a separately printed command.
Dry-run, cancellation, or failed/unverified removal leaves status unchanged.
Retained preferences do not automatically authorize a fresh setup; review and
archive/remove old host-side state separately before reinstalling.

## CLI self-update

Bundle updates and executable updates are independent:

```sh
kit update --version 2026.09.0
kit self-update --version 0.0.5
kit self-update --version 0.0.5 --check
kit self-update --version 0.0.5 --dry-run
kit self-update --version 0.0.5 --yes
```

Self-update requires an existing YAML installation manifest and regular-file
`~/.local/bin/kit`. Currently only native ARM64 macOS is supported. The command
uses exact SemVer tags `kit/<version>` and the `kit-darwin-aarch64` release asset,
not bundle CalVer tags. It does not resolve `latest` or allow downgrades relative
to the running or recorded installed CLI version.

After confirmation, the executable is downloaded to a temporary sibling file and
checked for an ARM64 Mach-O executable header. This is a format sanity check, not
an authenticity check or execution test. Both the old binary and manifest are
retained under a unique `~/.kit/backups/self-update-*` directory before atomic
binary replacement. Only `status.cliVersion` changes; bundle versions, preferences,
and flake files remain untouched. No Nix invocation, activation, or GC occurs.
The running process finishes with the old executable; the next invocation uses
the replacement. If saving status fails, the previous binary is restored.

`--check` performs only a release availability request; `--dry-run` makes no
network requests. Neither writes files. End-to-end execution of downloaded
binaries is qualified separately in a clean macOS VM. Cross-version manifest
compatibility metadata is not yet published by the CLI release workflow.

## Release trust

GitHub/release hosting, CDN, and HTTPS are the release trust boundary. Builder Kit
will not implement a separate release-signature trust root. Checksums, if shipped,
are for corruption/integrity checks, not independent release authentication.
The current preview download implementation relies on HTTPS and archive validation.
This supersedes signing requirements in the earlier product specifications.
