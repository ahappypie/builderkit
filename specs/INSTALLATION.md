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

## CLI self-update (next increment)

`status.cliVersion` currently records the executable installed during setup.
Updates currently update the configuration bundle only. CLI release selection,
compatibility metadata, download, and atomic binary replacement must be added
before update may advance `status.cliVersion`.

## Release trust

GitHub/release hosting, CDN, and HTTPS are the release trust boundary. Builder Kit
will not implement a separate release-signature trust root. Checksums, if shipped,
are for corruption/integrity checks, not independent release authentication.
The current preview download implementation relies on HTTPS and archive validation.
This supersedes signing requirements in the earlier product specifications.
