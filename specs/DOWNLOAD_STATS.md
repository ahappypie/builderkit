# Release download statistics

Use prebuilt tools, not a custom collector:

```sh
nix develop --no-update-lock-file .#stats
just stats-pull
just stats-query
```

The `stats` shell provides `gh`, `duckdb`, and `just`. Authenticate `gh` first
with `gh auth login` or `GH_TOKEN`.

## Raw history

`just stats-pull` calls the paginated GitHub releases endpoint, whose release
objects include assets and their cumulative `download_count` values. It appends
each response page to `stats/downloads.jsonl`, wrapped only with a UTC
observation timestamp:

```json
{"observed_at":"2026-12-30T06:17:00Z","releases":[{"tag_name":"kit/0.2.0","assets":[]}]}
```

Published release objects and all embedded asset fields are retained unchanged,
including prereleases and checksum assets. Draft releases are excluded so a
write-capable workflow token cannot publish private draft metadata. Nothing is
normalized, classified, deduplicated, or converted to CSV. A temporary file keeps
failed/partial API requests from being appended to the history.

The repository defaults to `ahappypie/builderkit`, or `GITHUB_REPOSITORY` when set.
Reruns append another observation, rather than replacing earlier data. GitHub
returns cumulative counters, not historical daily totals: date/artifact/platform
grouping and counter differences belong in queries. Use asset IDs to distinguish
reuploaded files with the same name. Baselines, missed days, and counter decreases
must be handled when calculating intervals; downloads are not unique installs.

## DuckDB

`just stats-query` is a small example that flattens pages, releases, and assets
into observation time, tag, filename, asset ID, and cumulative download count.
The raw file can also be queried directly:

```sql
SELECT json
FROM read_json_objects('stats/downloads.jsonl', format = 'unstructured');
```

Use the asset filename to derive binary/bundle and Darwin/Windows/WSL dimensions
as needed. Keep the raw history so future queries can use fields we did not
anticipate. No Python script or third-party Python packages are involved.

## Daily workflow

`.github/workflows/release-download-stats.yml` supports manual dispatch. Its daily
**06:17 UTC** schedule is currently commented out; enable it when ready.

Create `download-stats` from a commit containing the Justfile recipes and `stats`
devshell before the first run. No initial data file is required. The workflow:

1. Checks out `STATS_BRANCH` (`download-stats`) once.
2. Runs `just stats-pull` in the stats devshell, appending to `stats/downloads.jsonl`.
3. Commits and pushes that file to the same branch.

Checkout manages the push credentials with `persist-credentials: true`. There are
no custom credential helpers, secondary checkouts, history copies, or artifact
uploads. The branch is the durable store. Main and release tags are not modified.
Repository policy must permit the workflow's `contents: write` token to update
this branch. Keep the recipes/devshell on the stats branch current when changing
collection behavior.

The workflow serializes runs and never force-pushes. Authentication/network errors
while loading history abort rather than starting a replacement history. GitHub
may delay or skip scheduled runs; observation timestamps make those gaps visible.
Local recipe runs never push anything.
