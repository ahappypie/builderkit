#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C

if [[ $# -ne 3 ]]; then
  echo "usage: flake-package-snapshot.sh <darwin|wsl> <flake-dir> <output-dir>" >&2
  exit 2
fi

PLATFORM=$1
FLAKE_DIR=$2
OUTPUT_DIR=$3
case "$PLATFORM" in
  darwin) SYSTEM=aarch64-darwin; CONFIGURATION="darwinConfigurations.$SYSTEM" ;;
  # Explicitly inspect the final student target, never the bootstrap generation.
  wsl) SYSTEM=x86_64-linux; CONFIGURATION="nixosConfigurations.$SYSTEM" ;;
  *) echo "unsupported platform: $PLATFORM" >&2; exit 2 ;;
esac
FLAKE_REF="path:$(cd "$FLAKE_DIR" && pwd -P)"

lock_input_refs() {
  jq -r '
    def ref($l):
      if $l == null then "unlocked"
      elif $l.type == "github" then "github:\($l.owner)/\($l.repo)/\($l.rev[0:12])"
      elif $l.path != null then "path:\($l.path)"
      else ($l | tojson)
      end;
    .nodes | to_entries[] | select(.key != "root")
    | "\(.key)\t\(ref(.value.locked))"
  ' "$1" | sort -u
}

mkdir -p "$OUTPUT_DIR"
printf '%s\n' "$PLATFORM" > "$OUTPUT_DIR/platform.txt"
printf '%s\n' "$SYSTEM" > "$OUTPUT_DIR/system.txt"
lock_input_refs "$FLAKE_DIR/flake.lock" > "$OUTPUT_DIR/flake-inputs.txt"

TMP=$(mktemp)
trap 'rm -f "$TMP"' EXIT
# One evaluation supplies both the versioned report names and docs metadata.
# Evaluation does not build packages, activate systems, or update any lockfile.
nix eval --no-update-lock-file --json "$FLAKE_REF#$CONFIGURATION.config" --apply '
  config:
  let
    users = builtins.attrNames config.home-manager.users;
    user = if builtins.length users == 1 then builtins.head users
      else builtins.throw "Builder Kit snapshots require exactly one Home Manager user";
    home = config.home-manager.users.${user}.home.packages;
    system = config.environment.systemPackages;
    names = packages: map (package: package.name or null) packages;
    metadata = packages: map (package: {
      name = package.pname or (builtins.parseDrvName package.name).name;
      command = package.meta.mainProgram or null;
      description = package.meta.description or "";
      homepage = package.meta.homepage or null;
    }) packages;
  in {
    homeNames = names home;
    systemNames = names system;
    metadata = { home = metadata home; system = metadata system; };
  }
' > "$TMP"
jq -r '.systemNames[] | select(. != null)' "$TMP" | sort -u > "$OUTPUT_DIR/system-packages.txt"
jq -r '.homeNames[] | select(. != null)' "$TMP" | sort -u > "$OUTPUT_DIR/home-manager-packages.txt"
jq '.metadata' "$TMP" > "$OUTPUT_DIR/package-metadata.json"

# Neither current template defines packages, but retain the optional output in
# reports for flakes that do. Required system/Home Manager evaluation above fails
# normally on errors; only this optional package namespace may be absent.
nix eval --no-update-lock-file --json "$FLAKE_REF#packages.$SYSTEM" --apply 'builtins.attrNames' 2>/dev/null \
  | jq -r '.[]?' | sort -u > "$OUTPUT_DIR/flake-defined-packages.txt" || true
