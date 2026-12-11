# Changelog

All notable changes to Orbis are recorded here. Versions follow the `VERSION` file.

## [Unreleased]

Changes on `main` since `v0.1.0`.

## 0.1.0

Initial public open-source release of **Orbis**.

### Added

- **Native Rust runtime (`fw-core`, `fw-daemon`, `fleet-watch`, `fw-mcp`, `fw-hook-shim`):** Low-memory loopback daemon, versioned JSON/CLI/MCP contracts, turn meter, compactor, scheduler, utilization evaluator, and honest `unknown` telemetry (never fake zeros).
- **Orbis Webview-First UI (`web/index.html`):** Glass and Alabaster themes, 3D Orbit topology visualizer, Live Background & Custom Live Wallpaper, detachable cross-container element rearranging, Default / Creative / Engineer / Complex modes, and desktop + mobile responsive parity over Tailscale.
- **Tauri v2 Desktop & Android Companions:** Cross-platform native desktop app (`desktop/`) and Android companion (`android/`) with Bubbles API support on compatible devices.
- **Fast Local RAG & Coach Loop:** Native in-process SQLite FTS5/indexed symbol lookup, relevance gating, inline collapsible RAG Trace cards in Engineer & Complex modes, and optional Coach Loop lessons.
- **Live Streaming & Pacing:** Bounded Server-Sent Events bus (`/v1/events/stream`), per-provider pace tracking, Maximize Usage Mode, 24/7 Autopilot Loops, and fail-closed dispatch gates.
- **Signed & Air-Gapped Updates:** Ed25519 + SHA-256 verified update manifests with offline bundle support and a 1-button removable auto-updater.

### Known limitations

- Availability of provider meters depends on configured local sources; missing or stale readings remain `unknown` and are never reported as `0`.
- The iOS directory (`ios/`) is an unsigned source archive / preview build rather than a signed App Store distribution.
