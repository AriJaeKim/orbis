# Changelog

All notable changes to Orbis are recorded here. Versions follow the `VERSION` file.

## [Unreleased]

Changes on `main` since `v0.1.1`.

## 0.1.1

Hotfix and usability release for **Orbis**.

### Added

- **Cross-platform checksum-verified install scripts (`install.ps1`, `install.sh`, `install.cmd`):** One-line install for Windows PowerShell (`irm ... | iex`), macOS, and Linux with mandatory fail-closed SHA-256 verification against `SHA256SUMS.txt`, PowerShell 5.1 strict-mode & `iex` scope isolation, and opt-in service setup.
- **Engineer & Complex Trace Copy Controls:** One-click **Copy** / **Copy All** / **Copy Trace** buttons (with clipboard fallback and `user-select: text`) on execution trace rows, tool calls, thinking blocks, tasks, and live working cards.
- **Main Console Live Orchestrator Feed & No Project Mode:** Pinned **Running now** and **Orchestrator Outputs** live feed at the bottom of Main Console, **No Project** option in the Project selector, and a 2-hour / 10-thread ephemeral sidebar window with an expandable older-threads toggle.
- **CLI Install/Update Helper:** Updated CLI install commands to `@latest` and added an **Ask AI to Install / Update** button in the script modal.

### Fixed

- **Activity-Based CLI Idle Watchdog:** Replaced the fixed 3-minute CLI wall-clock timeout with an activity-based 180s silence watchdog (resetting on every stdout/stderr chunk, up to a 4-hour active safety ceiling) and stderr-only timeout classification so long-running agents are not misreported as `"updating or signed out"`.
- **Main Console & Thread Switching:** Preserved Main Console content across thread switches (stripping in-flight working bubbles), guarded cross-thread replies with `originThreadId`, and fixed Ad-Hoc mode to create and open its own separate `adhoc_...` thread.
- **Provider Auth & Auto-RAG Routing:** Added real loopback TCP probes for local LLMs and PATH checks for subscription CLIs in `/v1/providers/auth`, wired `project` and `rag_auto_inject` into `/api/prompt`, added `docs.sqlite3` fallback in `detect_local_rag_index`, and fixed Project Create defaulting to ON.
- **Updater & Live Web Reliability:** Cut over default updater repo to `AriJaeKim/orbis`, fixed thread 404s and false offline prompt queueing, and added ETag auto-reload.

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
