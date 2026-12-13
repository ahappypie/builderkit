# WSL fragments

These files are maintainer-authored Nix fragments for the generated WSL/NixOS
flake. They are snippets for known template scopes, not standalone flakes.

Expected template bindings:

- `inputs`: the generated flake input set
- `builderKit`: the student-owned settings attrset
- `system`: the current release-qualified Nix system from `forEachSystem`
- `pkgs`, `lib`, `config`: normal NixOS/Home Manager module arguments where applicable

Fragment scopes:

- `flake-inputs.nix`: entries inside the top-level `inputs = { ... };` attrset
- `wsl-configuration.nix`: a NixOS system expression inside `nixosConfigurations = forEachSystem (system: ...)`
- `wsl-module.nix`: a complete NixOS module embedded in the WSL system `modules` list
- `home-manager/zsh-init-content.nix`: WSL-only statements inside the shared Home Manager `programs.zsh` body

## Provisioning targets

The generated flake exposes two targets using the same system and Home Manager
modules:

- `nixosConfigurations.x86_64-linux-bootstrap`: creates the student account and
  environment but retains upstream `nixos` as `wsl.defaultUser`.
- `nixosConfigurations.x86_64-linux`: the final configuration, using the student
  as `wsl.defaultUser`.

The Windows CLI must apply the bootstrap target first. Only after it succeeds
should it apply the final target using the pinned NixOS-WSL release's required
boot/default-user transition and distribution lifecycle sequence. Merely evaluating
or building either target does not verify that runtime transition.

Both targets retain `nixos` (UID 1000) for recovery and assign UID 1001 to the
student. Explicit UIDs override NixOS-WSL's default-user UID default so switching
targets cannot assign duplicate UIDs or change ownership. Windows drive automount
metadata uses the student UID and the standard NixOS users group (GID 100).
These defaults assume a fresh upstream image, not migration of an existing distro.

Usernames must follow the conservative Linux policy, must not use reserved
`root`, `nixos`, or `nobody` names, and must have `/home/<username>` as their home.
CLI validation must also reject collisions with other existing system accounts.
The wheel group has passwordless sudo, matching upstream's bootstrap policy; no
shared password or secret is embedded. The recovery account is retained rather
than relying on account deletion semantics.

No custom-image tarball configuration is required: the host CLI supplies the
standalone flake and lock file under `/etc/nixos` after installing the pinned
upstream image.
