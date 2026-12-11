# Changelog

All notable changes to Orbis are recorded here. Versions follow the `VERSION` file.

## [Unreleased]

Changes on `main` since the first public source release.

### Added

- Rust core (Layer 3): `fw-core` (turn meter, compactor, scheduler, utilization evaluator), `fw-daemon` (local daemon with authenticated REST API) and `fw-cli`.
- Live streaming: a bounded Server-Sent Events bus and `/v1/events/stream` endpoint with redacted, non-blocking live events.
- Desktop app: New, Vibe Coder, and Pro modes, a modular grid canvas, a live chat composer with a thread execution panel, Timeline, Work Queue and Agent Brain panels.
- Maximize Usage Mode: a five-lever optimization engine that helps you use more of your subscription before each reset.
- Air-gapped updates: explicitly disable network checks and downloads for package updates, and update native executables offline using a supplied signed bundle.
- Fast-Lane CORE verification: a fail-closed fast path for desktop-only and Rust-only changes in the release gate.

### Removed

- The Google WMI/CSRF quota poller, removed for commercial terms-of-service compliance.

## 0.1.0

The first public source release.

### Added

- Local usage meter and pacing for Claude Code and Codex, calibrated against your own meter readings.
- Background daemon, desktop window (Tk) and terminal views.
- Read-only MCP usage tools and the optional agent-collab channel.
- Signed update manifest verification (`docs/UPDATES.md`), with update checks off by default.
- Source installers for Windows, macOS and Linux (`install.py`, `install.cmd`, `install.sh`).

### Known limitations

- Source-only: no release archives or Windows binaries are published, so update checks stay off by default.
- Usage figures are estimates calibrated from your own readings. They can be stale or unknown until you
  calibrate, and unknown is never reported as 0.
- The desktop window needs Tk and a graphical session. Linux persistence needs a usable user systemd.
- The Android companion is built from a source checkout. The iOS tree is an offline sample, not a supported live companion.
- Some team and owner defaults in the example config still reflect the maintainer's setup.
