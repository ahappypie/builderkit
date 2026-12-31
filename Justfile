default:
    @just --list

fmt:
    cargo fmt --all

check:
    cargo check --workspace --all-targets

clippy:
    cargo clippy --workspace --all-targets -- -D warnings

test:
    cargo test --workspace --all-targets

build:
    cargo build --workspace

# Render a generated flake artifact.
assemble platform="darwin":
    cargo run -p kit-assembler -- {{ platform }} --out dist/{{ platform }}

# Refresh the installed-tools reference from both evaluated platform bundles.
docs-tools: (assemble "darwin") (assemble "wsl")
    scripts/flake-package-snapshot.sh darwin dist/darwin dist/docs-tools/darwin
    scripts/flake-package-snapshot.sh wsl dist/wsl dist/docs-tools/wsl
    scripts/tools-reference.sh dist/docs-tools/darwin dist/docs-tools/wsl docs/src/content/docs/reference/installed_tools.md

# Append timestamped raw release API pages; gh includes its own jq evaluator.
stats-pull:
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p stats
    tmp=$(mktemp stats/.downloads.XXXXXX)
    trap 'rm -f "$tmp"' EXIT
    gh api --hostname github.com --method GET --paginate -H 'Accept: application/vnd.github+json' -H 'X-GitHub-Api-Version: 2022-11-28' \
      "repos/${GITHUB_REPOSITORY:-ahappypie/builderkit}/releases?per_page=100" \
      --jq '{observed_at: (now | todateiso8601), releases: map(select(.draft == false))}' > "$tmp"
    cat "$tmp" >> stats/downloads.jsonl

# Example query only; raw published-release objects and all asset fields are retained.
stats-query:
    #!/usr/bin/env bash
    set -euo pipefail
    duckdb <<'SQL'
    SELECT
      (s.json->>'observed_at') AS observed_at,
      r.value->>'tag_name' AS release,
      a.value->>'name' AS asset,
      (a.value->>'id')::BIGINT AS asset_id,
      (a.value->>'download_count')::BIGINT AS downloads
    FROM read_json_objects('stats/downloads.jsonl', format = 'unstructured') AS s,
      LATERAL json_each(s.json, '$.releases') AS r,
      LATERAL json_each(r.value, '$.assets') AS a
    ORDER BY observed_at, asset_id;
    SQL

# Build the Windows host CLI for an MSVC target using cargo-xwin.
xwin-kit target:
    cargo xwin build -p kit --release --target {{ target }}

# Build the Windows host CLI for x86_64 Windows using the native MSVC ABI.
xwin-kit-windows-x86_64:
    just xwin-kit x86_64-pc-windows-msvc

# Build all Windows host CLI targets.
xwin-kit-windows-all: xwin-kit-windows-x86_64

# Build a package for a target with zig as the linker.
zigbuild package target:
    cargo zigbuild -p {{ package }} --release --target {{ target }}

# Build a portable Apple Silicon CLI; reject Nix dylibs and rpaths before distribution.
build-kit-macos-aarch64:
    CARGO_TARGET_DIR=target/macos-dist cargo zigbuild -p kit --locked --release --target aarch64-apple-darwin
    #@if /usr/bin/otool -l target/macos-dist/aarch64-apple-darwin/release/kit | grep -q /nix/store; then echo "ERROR: macOS binary references /nix/store" >&2; exit 1; fi

crossbuild-all: xwin-kit-windows-all build-kit-macos-aarch64
