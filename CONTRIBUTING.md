# Developing Orbis

Orbis is open-source software licensed under the [MIT License](LICENSE).

## Getting Started

1. Clone the repository and follow the [native setup guide](docs/SETUP.md). AI assistants installing for a user should follow [AGENTS.md](AGENTS.md).
2. For a bug report, include the platform, Orbis version, reproduction steps and expected result. Share redacted output. Use the private reporting route in [SECURITY.md](SECURITY.md) for security findings.
3. For a fix, create a feature branch from `dev`, run the relevant checks and open a draft pull request targeting `dev`
   with the results and any skips.

## Directory Map

The [Rust workspace](rust/) contains the CLI, daemon, hooks, meters, shared core and MCP server. [Unwired internal modules](docs/INTERNAL_MODULES.md) lists Rust modules that no shipped binary calls yet. The [desktop](desktop/), [Android](android/) and [iOS](ios/) directories hold the platform clients.

## Quick checks

```sh
python -I -B -X utf8 tools/check_docs_links.py
python -I -B -X utf8 -m unittest discover -s tests -p "test_*.py" -v
cargo test --manifest-path rust/Cargo.toml --workspace --locked
```

## Prerequisites

Use Rust with edition 2024 support, Git and Python 3.11 or newer for the full suite. The CORE gate also needs the Tauri system libraries and desktop frontend dependencies (`npm ci` in `desktop/`). Mobile checks that compile Java require a JDK. The Android APK smoke checks also require the Android SDK build tools.

## Development checks

Run `python -I -B -X utf8 tools/verify.py --suite core` on the commit proposed for review. Pass `--json PATH` to choose the receipt location. The receipt records the checkout identity, results and skipped counts. The [native installation doctor](tools/rust_live_doctor.py) checks executable and client registration paths. The [rollback smoke tool](tools/rust_live_cutover_smoke.py) exercises the native commands against synthetic state. Desktop UI changes also need the checks in the [desktop guide](desktop/README.md).

The doctor's `--json` report replaces home directory prefixes with `~`. Use `--show-local-paths` only for local troubleshooting. Review reports for private information before sharing them.

## Security scanning

CI runs OSV-Scanner and CodeQL on every pull request and push to `dev` and `main`. CodeQL analyzes JavaScript, TypeScript, Python and Rust. OSV-Scanner checks the committed Cargo and npm lockfiles. On pull requests, only new advisories fail the dependency check. Pushes record all advisories as code scanning alerts, and weekly and manual runs fail while any remain. Add each new lockfile to every scan step in [the OSV-Scanner workflow](.github/workflows/osv-scanner.yml).

## Auditable release builds

From the repository root with Node.js 22 and stable Rust, run

```sh
cargo install cargo-auditable --version '=0.7.8' --locked
node tools/release-cargo.cjs build --manifest-path rust/Cargo.toml --release --locked -p fw-daemon -p fw-cli -p fw-hooks -p fw-mcp
```

For desktop bundles, run `npm ci` in `desktop/`, then
`npm run tauri -- build --runner "$PWD/../tools/release-cargo.cjs" -- --locked`
(use `"$PWD/../tools/release-cargo.cmd"` in Windows PowerShell).
Tauri supplies the release flag. Both builds require the committed lockfile and
embed the resolved Rust dependency graph in the binary for tools such as
`rust-audit-info`. The runner replaces ambient Rust flags, remaps the checkout,
home and Cargo cache paths, and keeps the target CPU baseline. This reduces
machine-specific differences without guaranteeing byte-identical installers.
Ordinary development builds do not need cargo-auditable.

## Pull requests

For `Co-authored-by` trailers, use the contributor's real email or an approved AI vendor address. The only approved GitHub noreply address is `213836805+AriJaeKim@users.noreply.github.com`. CI checks every commit introduced by the PR.

Describe the change, who it affects, risks, rollback and checks. Include the tested commit and identify any skipped platform checks.
