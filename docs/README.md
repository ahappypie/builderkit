# Starlight Starter Kit: Basics

[![Built with Starlight](https://astro.badg.es/v2/built-with-starlight/tiny.svg)](https://starlight.astro.build)

```
pnpm create astro@latest -- --template starlight
```

> 🧑‍🚀 **Seasoned astronaut?** Delete this file. Have fun!

## Refresh the installed-tools reference

From the repository root, run `nix develop --no-update-lock-file -c just docs-tools`.
This assembles and evaluates both Darwin and WSL bundles, then regenerates
`docs/src/content/docs/reference/installed_tools.md` without building the tools.

The generator reuses `scripts/flake-package-snapshot.sh <darwin|wsl> <flake-dir>
<output-dir>`, which exports `package-metadata.json` alongside the versioned
update-report snapshots. WSL metadata comes from the final `x86_64-linux` target,
not its bootstrap variant. `scripts/tools-reference.sh` consumes both snapshots. Names,
primary commands, descriptions, and links come from the evaluated packages, not
a separate hand-maintained list. Tool names link to `meta.homepage` when available,
retaining their inline-code formatting. String and list values are supported;
only HTTP(S) URLs are linked. Packages without a primary command or an upstream
description (such as documentation and generated configuration artifacts) are
excluded. Home Manager tools are listed first; remaining system tools are listed
separately, with duplicates removed.

The shared `.github/workflows/flake-update.yml` dependency-update workflow
refreshes both platform locks in a matrix, then regenerates this page from both
updated snapshots in one PR. Each platform gets its own package/input change
report in that PR. Run the recipe locally when changing tool selections or Home
Manager modules too. The page describes the checked-in bundle configurations,
not an automatically selected GitHub release.

Run `bash tests/flake-update-scripts.sh` for offline snapshot/report/docs fixtures.
The fixtures use a fake Nix executable: they do not update dependencies, build
packages, or activate a configuration.

## 🚀 Project Structure

Inside of your Astro + Starlight project, you'll see the following folders and files:

```
.
├── public/
├── src/
│   ├── assets/
│   ├── content/
│   │   └── docs/
│   └── content.config.ts
├── astro.config.mjs
├── package.json
└── tsconfig.json
```

Starlight looks for `.md` or `.mdx` files in the `src/content/docs/` directory. Each file is exposed as a route based on its file name.

Images can be added to `src/assets/` and embedded in Markdown with a relative link.

Static assets, like favicons, can be placed in the `public/` directory.

## 🧞 Commands

All commands are run from the root of the project, from a terminal:

| Command                   | Action                                           |
| :------------------------ | :----------------------------------------------- |
| `pnpm install`             | Installs dependencies                            |
| `pnpm dev`             | Starts local dev server at `localhost:4321`      |
| `pnpm build`           | Build your production site to `./dist/`          |
| `pnpm preview`         | Preview your build locally, before deploying     |
| `pnpm astro ...`       | Run CLI commands like `astro add`, `astro check` |
| `pnpm astro -- --help` | Get help using the Astro CLI                     |

## 👀 Want to learn more?

Check out [Starlight’s docs](https://starlight.astro.build/), read [the Astro documentation](https://docs.astro.build), or jump into the [Astro Discord server](https://astro.build/chat).
