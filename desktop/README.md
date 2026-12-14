# Orbis Desktop Shell

Standalone Tauri v2 desktop shell (Rust + React + TypeScript) for Orbis.

## Prebuilt Downloads

- **macOS (Apple Silicon):** [Orbis-macos-arm64.dmg](https://github.com/AriJaeKim/orbis/releases/latest/download/Orbis-macos-arm64.dmg) · [Rolling Preview DMG](https://github.com/AriJaeKim/orbis/releases/download/preview/Orbis-macos-arm64-preview.dmg)
- **Windows (x64):** [Orbis-windows-x64-setup.exe](https://github.com/AriJaeKim/orbis/releases/latest/download/Orbis-windows-x64-setup.exe)
- **Linux (x86_64):** [Orbis-linux-x86_64.AppImage](https://github.com/AriJaeKim/orbis/releases/latest/download/Orbis-linux-x86_64.AppImage)

## Architecture

- **Zero-Tkinter, zero-T3 standalone design:** Runs as a native desktop window backed by the OS WebView and a compiled Rust host. It requires neither Python's Tkinter/Tk stack nor a T3 Code host session, and never exposes internal orchestration tooling.
- **Headless JSON contracts.** The Rust host reads authenticated daemon responses or runs a bounded local worker built from the Orbis CLI. Only typed results reach the window.
- **Unknown is never zero:** Missing or malformed numeric readings parse as `None` / `null` and render as `—`.
- **Redacted, least-privilege surface:** Free text is bounded to 240 characters and scrubbed of filesystem paths and token-like runs; errors return fixed `ShellErrorCode` codes and static messages; provider key values are never read (only configured environment variable names).
- **Offline browser preview:** Outside a Tauri window (`!isTauri()`), `src/api.ts` returns an offline status and the UI renders clearly labeled synthetic demo data.
- **Distribution.** The desktop release bundles the native host and web assets. The dependency lockfiles are checked in.

### Tauri Commands & Contracts

| Command | Backend source | Limits & behavior |
| --- | --- | --- |
| `get_dashboard_snapshot` | `fleet-watch status --json --skill-dir <dir>` | Schema `1`, 15 s timeout, 1 MiB stdout cap |
| `get_provider_config` | `config.json` (`meters`, `burn_mode` only) + env key presence | 1 MiB file cap; values never read |
| `get_providers_pacing` | `config.json` `providers` (schema v1, strict loader: duplicate keys refused) + env key presence | 1 MiB file cap; validated natively in Rust; invalid registry returns `ok: false` with no providers; key values never read |
| `set_provider_pacing_mode` | `{ providerId, mode }` with `mode` = `normal` / `catch_up` / `burn` / `hold` | Session-only override in window memory; `config.json` is never written; unknown or blocked id → `unknown_provider` |
| `get_license_status` | `fleet-watch license --license-file <dir>/license.json --json` when enforcement is enabled | 10 s timeout, 64 KiB stdout cap |
| `export_diagnostics_bundle` | `fleet-watch diagnostics --skill-dir <dir> --export <dest> --json` | 60 s timeout, 256 KiB stdout cap; saves to `~/Downloads` (or home) and returns only file name and folder label |

> **Note (`fw-daemon` HTTP route vs Tauri command):** The desktop Tauri command `set_provider_pacing_mode` above only holds a session override in window memory. Headless/daemon clients that persist overrides use `fw-daemon` `POST /v1/providers/pacing-mode`, which locks `config.json.lock`, validates `provider_id` against `config.json` `providers` (`400 unknown_provider` when unknown or invalid), fails closed when `config.json` is missing (`503 config_unavailable`), and updates `provider_pacing_modes` atomically.

### Environment Overrides

- `FLEET_WATCH_SKILL_DIR` — Path to the installed `usage-ledger` skill folder (defaults to `$CLAUDE_CONFIG_DIR/skills/usage-ledger`, then `~/.claude/skills/usage-ledger`).

## Prerequisites

- Node.js (with `npm`)
- A current stable Rust toolchain (`cargo`) and Tauri v2 OS prerequisites (WebView2 on Windows, WebKitGTK on Linux, Xcode Command Line Tools on macOS)
- Native Orbis daemon for live readings. The desktop package also contains the native CLI for local snapshot, license and diagnostics operations.

## Build & Test

Run frontend commands from `desktop/`:

```bash
# Install dependencies
npm install

# Typecheck (tsc --noEmit) and build desktop/dist/
npm run build

# Check for new useEffect usage
npm run lint

# Run lint and frontend unit tests (Vitest)
npm test

# Optional: browser preview on http://localhost:1420 (demo data)
npm run dev
```

Lint warns in the legacy files listed in `eslint.config.js` and rejects `useEffect` elsewhere in `src/`.
Remove a file from the list when its last effect is gone. Derive values during render, handle actions
in event handlers, and prefer existing hooks or store subscriptions. For necessary external synchronization,
document the reason immediately above the call, for example
`// eslint-disable-next-line no-restricted-syntax -- Subscribe to native window focus changes.`

Run Rust checks and unit tests from `desktop/src-tauri/` (run `npm run build` first so `desktop/dist/` exists for `tauri::generate_context!()`):

```bash
cargo check
cargo test
```

Run or package the native desktop application from `desktop/`:

```bash
npm run tauri dev
npm run tauri build
```
