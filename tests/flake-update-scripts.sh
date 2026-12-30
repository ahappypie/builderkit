#!/usr/bin/env bash
# Offline fixtures: no real Nix command, dependency update, build, or activation.
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/bin" "$TMP/flake"
cat > "$TMP/bin/nix" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == eval && " $* " == *" --no-update-lock-file "* ]]
# The optional packages namespace does not exist in either generated template.
if [[ "$*" == *'#packages.'* ]]; then exit 1; fi
[[ "$*" == *"#$MOCK_CONFIGURATION.config"* ]]
cat "$MOCK_JSON"
MOCK
chmod +x "$TMP/bin/nix"
printf '{ "nodes": { "root": {}, "nixpkgs": { "locked": { "type": "github", "owner": "NixOS", "repo": "nixpkgs", "rev": "0123456789abcdef" } } } }\n' > "$TMP/flake/flake.lock"
cp "$TMP/flake/flake.lock" "$TMP/before.lock"
cat > "$TMP/evaluation.json" <<'JSON'
{
  "homeNames": ["tool-1.0", "tool-1.0", null],
  "systemNames": ["system-tool-2.0"],
  "metadata": {
    "home": [{"name":"tool","command":"tool","description":"A tool | <useful> & safe","homepage":["ssh://skip","https://example.org/tool"]}],
    "system": [
      {"name":"tool","command":"tool","description":"duplicate","homepage":null},
      {"name":"system-tool","command":"system-tool","description":"System tool","homepage":null},
      {"name":"helper","command":null,"description":"Not a public command","homepage":null}
    ]
  }
}
JSON
for platform in darwin wsl; do
  case "$platform" in
    darwin) system=aarch64-darwin; configuration=darwinConfigurations ;;
    wsl) system=x86_64-linux; configuration=nixosConfigurations ;;
  esac
  PATH="$TMP/bin:$PATH" MOCK_CONFIGURATION="$configuration.$system" MOCK_JSON="$TMP/evaluation.json" \
    "$ROOT/scripts/flake-package-snapshot.sh" "$platform" "$TMP/flake" "$TMP/$platform"
  grep -Fx "$platform" "$TMP/$platform/platform.txt"
  grep -Fx "$system" "$TMP/$platform/system.txt"
  grep -Fx $'nixpkgs\tgithub:NixOS/nixpkgs/0123456789ab' "$TMP/$platform/flake-inputs.txt"
  [[ $(wc -l < "$TMP/$platform/home-manager-packages.txt") -eq 1 ]]
  [[ ! -s "$TMP/$platform/flake-defined-packages.txt" ]]
  jq -e '.home[0].command == "tool"' "$TMP/$platform/package-metadata.json" > /dev/null
  cmp "$TMP/before.lock" "$TMP/flake/flake.lock"
done
if "$ROOT/scripts/flake-package-snapshot.sh" invalid "$TMP/flake" "$TMP/invalid" 2>/dev/null; then
  echo "snapshot accepted an invalid platform" >&2; exit 1
fi
[[ ! -e "$TMP/invalid" ]]

for platform in darwin wsl; do
  cp -R "$TMP/$platform" "$TMP/$platform-old"
  cp -R "$TMP/$platform" "$TMP/$platform-new"
  printf 'tool-2.0\nnew-generated-artifact\n' > "$TMP/$platform-new/home-manager-packages.txt"
  : > "$TMP/$platform-new/system-packages.txt"
  printf 'introduced-2.0\n' > "$TMP/$platform-new/flake-defined-packages.txt"
  "$ROOT/scripts/flake-package-report.sh" "$TMP/$platform-old" "$TMP/$platform-new" "$TMP/$platform-report.md" > /dev/null
  grep -F '| `tool` | `1.0` | `2.0` |' "$TMP/$platform-report.md"
  # Empty old/new files must be interpreted as additions/removals, respectively.
  grep -F '| `introduced` | `—` | `2.0` |' "$TMP/$platform-report.md"
  grep -F '| `system-tool` | `2.0` | `—` |' "$TMP/$platform-report.md"
  grep -Fx '+new-generated-artifact' "$TMP/$platform-report.md"
  if grep -F '| `new-generated-artifact`' "$TMP/$platform-report.md"; then
    echo "unversioned artifact leaked into the summary table" >&2; exit 1
  fi
  "$ROOT/scripts/flake-package-report.sh" "$TMP/$platform" "$TMP/$platform" "$TMP/unchanged.md" > /dev/null
  grep -F 'No changes detected.' "$TMP/unchanged.md" > /dev/null
done
if "$ROOT/scripts/flake-package-report.sh" "$TMP/darwin" "$TMP/wsl" "$TMP/mismatch.md" 2>/dev/null; then
  echo "report compared snapshots for different platforms" >&2; exit 1
fi
[[ ! -e "$TMP/mismatch.md" ]]

"$ROOT/scripts/tools-reference.sh" "$TMP/darwin" "$TMP/wsl" "$TMP/tools.md"
grep -Fx '## macOS' "$TMP/tools.md"
grep -Fx '## Windows (WSL)' "$TMP/tools.md"
grep -F '[`tool`](<https://example.org/tool>)' "$TMP/tools.md" > /dev/null
grep -F 'A tool &#124; &lt;useful&gt; &amp; safe' "$TMP/tools.md" > /dev/null
[[ $(grep -Fc '| [`tool`]' "$TMP/tools.md") -eq 2 ]]
if grep -F '| `helper`' "$TMP/tools.md"; then echo "internal helper leaked into docs" >&2; exit 1; fi
cp "$TMP/tools.md" "$TMP/before-tools.md"
if "$ROOT/scripts/tools-reference.sh" "$TMP/darwin" "$TMP/missing" "$TMP/tools.md" 2>/dev/null; then
  echo "docs generation accepted a missing platform snapshot" >&2; exit 1
fi
cmp "$TMP/before-tools.md" "$TMP/tools.md"
echo "Flake update script fixtures passed."
