<p align="center">
  <img src="docs/assets/fleet-watch-logo.png" alt="Orbis logo" width="160">
</p>

<h1 align="center">Orbis</h1>

<p align="center">
  <b>Local-first, open-source control center for running AI coding agents.</b><br>
  Run Claude, Codex, Gemini, Colab, and local LLMs from one place — with live quota pacing, a Rust daemon, a Tauri desktop app, and a private mobile web UI.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/v0.3.2-native%20Rust-orange?logo=rust" alt="v0.3.2 native Rust"><br>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue.svg" alt="License: MIT"></a>
  <a href="https://github.com/sponsors/AriJaeKim"><img src="https://img.shields.io/badge/Sponsor-AriJaeKim-ea4aaa?logo=githubsponsors" alt="Support / Donate on GitHub Sponsors"></a>
</p>

<p align="center">
  <a href="#see-orbis-in-action">Demo &amp; screenshots</a> ·
  <a href="#set-up-orbis-with-any-ai-assistant-copy--paste-prompt">AI setup prompt</a> ·
  <a href="#launch-the-local-gui">Local GUI</a> ·
  <a href="#quick-setup-5-minutes">Quick setup</a> ·
  <a href="#what-leaves-your-computer">Privacy</a> ·
  <a href="#core-concepts">Core concepts</a> ·
  <a href="#full-feature-list">Full feature list</a> ·
  <a href="#how-the-pieces-fit">Architecture</a> ·
  <a href="#package-footprints-and-ram">Footprints &amp; RAM</a> ·
  <a href="#collaborator-testing-guide">Testing guide</a> ·
  <a href="#repository-map">Repository map</a> ·
  <a href="#reference">Reference</a> ·
  <a href="THANKS.md">Thanks</a> ·
  <a href="https://github.com/sponsors/AriJaeKim">Support / Donate</a>
</p>

If you run more than one AI coding tool, you end up juggling tabs, burning through weekly limits by Tuesday, and losing track of what your agents are actually doing. Orbis puts all of it in one local tool you own:

> **Why I built this:** I wanted something that used all the techniques everyone's talking about all in one application. This has been my little passion project for the past 2 months as I deep dived into more complex AI topics, and got frustrated at the tools out there having so much telemetry and costs. For this, I wanted you to host this on anything to orchestrate anywhere and be something that works for anyone. I also wanted to reframe how we're prompting, but that's more of an uphill battle.

- **Native Rust runtime.** Run the daemon, CLI, hooks, and MCP tools locally. The Tauri desktop app reads live status or saved snapshots.
- **Usage and pacing.** Track configured provider meters, reset windows, and available headroom. Missing readings stay unknown.
- **Mobile over Tailscale.** The private web UI brings usage, threads, queues, and devices to your phone. Switch between Main Console and Subs, manage threads with long-press actions, and attach files from the composer. Voice input is available on supported clients.
- **Task routing and schedules.** Choose a provider or configure task-aligned Auto-mode routing. The release scope includes quota-aware cloud fallback for scheduled tasks, plus optional Colab and local LLM offload.
- **Search indexed sources.** Use the Live Query Playground to try queries against your RAG index and the Editable Source Manager to choose what to index. Select **Sync Files** for a manual refresh, or opt in to background indexing with the **Auto-sync cadence** control.
- **Android companion.** The Android release scope includes native Bubbles API support on compatible devices where bubbles are enabled.

## See Orbis in Action

*The screenshots and walkthrough show the Orbis Webview with synthetic demo telemetry.*

![Orbis Webview walkthrough showing the Main Console, animated Orbit topology, sample project threads, and the Alabaster light theme](docs/media/orbis-demo.gif)

| Main Console in Obsidian | Main Console in Alabaster |
| --- | --- |
| ![Orbis Main Console in the Obsidian dark theme, showing active threads and orchestrator outputs](docs/media/orbis-desktop-dark.png) | ![Orbis Main Console in the Alabaster light theme, showing active threads and orchestrator outputs](docs/media/orbis-desktop-light.png) |

| Orbit topology visualizer | Mobile Monitor (390×844) |
| --- | --- |
| ![Orbis 3D Orbit visualizer with the Claude provider node selected and its weekly quota in the inspector](docs/media/orbis-orbit-visualizer.png) | ![Orbis mobile Monitor showing the synthetic status summary, provider meters, and compact navigation](docs/media/orbis-mobile.png) |

## Set Up Orbis With Any AI Assistant (Copy & Paste Prompt)

```text
Build or install Orbis for my platform using docs/SETUP.md. Show me the chosen artifact and its checksum or the source build command. Ask before enabling persistent startup, MCP, hooks, or changing client settings. Show the daemon status and explain any missing readings.
```

## Launch the Local GUI

Install the Tauri desktop package or mobile companion directly from GitHub Releases, or build from source ([Desktop](desktop/README.md) · [Android](android/README.md) · [iOS](ios/README.md)).

| Platform | Latest Stable | Rolling Preview (`main`) | Notes |
| --- | --- | --- | --- |
| **Android (APK)** | [Orbis-android.apk](https://github.com/AriJaeKim/orbis/releases/latest/download/Orbis-android.apk) | [Orbis-android-preview.apk](https://github.com/AriJaeKim/orbis/releases/download/preview/Orbis-android-preview.apk) | Unsigned APK; sideload or `adb install` |
| **iOS (IPA)** | [Orbis-ios-unsigned.ipa](https://github.com/AriJaeKim/orbis/releases/latest/download/Orbis-ios-unsigned.ipa) | [Orbis-ios-unsigned-preview.ipa](https://github.com/AriJaeKim/orbis/releases/download/preview/Orbis-ios-unsigned-preview.ipa) | Unsigned IPA; sideload via AltStore, SideStore, or Xcode |
| **macOS (Apple Silicon)** | [Orbis-macos-arm64.dmg](https://github.com/AriJaeKim/orbis/releases/latest/download/Orbis-macos-arm64.dmg) | [Orbis-macos-arm64-preview.dmg](https://github.com/AriJaeKim/orbis/releases/download/preview/Orbis-macos-arm64-preview.dmg) | Open DMG and drag Orbis to Applications |
| **Windows (x64)** | [Orbis-windows-x64-setup.exe](https://github.com/AriJaeKim/orbis/releases/latest/download/Orbis-windows-x64-setup.exe) | — | NSIS installer (`.msi` also attached on Releases) |
| **Linux (x86_64)** | [Orbis-linux-x86_64.AppImage](https://github.com/AriJaeKim/orbis/releases/latest/download/Orbis-linux-x86_64.AppImage) | — | AppImage (`.deb` also attached on Releases) |

Verify any download against [`SHA256SUMS.txt`](https://github.com/AriJaeKim/orbis/releases/latest/download/SHA256SUMS.txt) (or [`SHA256SUMS-preview.txt`](https://github.com/AriJaeKim/orbis/releases/download/preview/SHA256SUMS-preview.txt) for previews).

## Quick setup (5 minutes)

Install the latest checksum-verified prebuilt binaries for your platform:

**Windows (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/AriJaeKim/orbis/main/install.ps1 | iex
```

**macOS (Apple Silicon or Intel, command line) / Linux (x86_64):**
```sh
curl -fsSL https://raw.githubusercontent.com/AriJaeKim/orbis/main/install.sh | sh
```

Or build the binaries from the repository root:

```sh
cargo build --release --locked --manifest-path rust/Cargo.toml --workspace
```

Run `fw-daemon --run` in one terminal. In another, run `fw-daemon --status --json` and `fleet-watch doctor` (also referred to as `orbis doctor`; add `--json` for machine-readable output). [Setup and service options](docs/SETUP.md)

Want to try Orbis with **zero API keys** or preview what it touches before changing anything?
- **Zero-key Demo mode:** run `fleet-watch demo` or `fw-daemon --run --demo` (or open the Web UI with `?demo=1` / **Try Demo Mode**). Demo mode serves deterministic synthetic telemetry unmistakably badged `DEMO MODE — Synthetic Data` and never writes to your real user stores.
- **Non-destructive dry-run preview:** run `fleet-watch doctor --dry-run` (optionally with `--select watcher,advisory_hooks,mcp`) to preview key paths, HTTP settings and optional hooks without writing to disk. The HTTP API is disabled by default. When enabled, it binds to 127.0.0.1 and records the chosen ephemeral port in `local-api.json` unless you set `daemon_http.port`.

## What leaves your computer

Orbis is local-first with **zero hidden telemetry**: no analytics, no crash-report phone-home, and no tracking SDKs.

- Orbis stores configuration, threads, the RAG index, logs and daemon snapshots locally by default.
- Requests to configured providers such as Claude, Codex, Gemini, OpenRouter, Groq, DeepSeek, Vertex, OpenAI-compatible endpoints and Colab can include prompts, conversation history, workspace context and retrieved RAG excerpts. The daemon checks configured provider meters on its polling interval.
- Optional Slack and Discord webhooks receive notifications. Tailscale can provide private remote access and dispatch tasks to peers.
- GitHub actions and optional PR monitoring can contact GitHub.
- **fleet-watch update** verifies the manifest and signature offline. Optional daemon update checks contact GitHub Releases when **repo_updater** is enabled or you trigger **POST /v1/updater/check**.

## Core concepts

Orbis reads provider usage and reset times from configured sources. A missing reading stays unknown. Its local daemon serves the desktop and mobile clients. Hooks and MCP connect supported agent clients to the installation.

## Full feature list

Orbis ships as a single local-first Rust workspace (**7 crates**, **58 API route families / 183 routes**, **51 MCP tools**, **15 CLI commands**, **5 Web tabs**, **52 Settings groups**, **40 Tauri IPC commands**, **8 Desktop views**, **31 Desktop panels**, **12 Hook modes**, **16 Curated 24/7 Loops**, and **350+ automated test suites**). See [`docs/FEATURE_CATALOG.md`](docs/FEATURE_CATALOG.md) for the auto-generated source-verified matrix and wiring status.

### Core Platform & Control Plane
- **Local-first Rust daemon (`fw-daemon`)**: Canonical single-source-of-truth store, authenticated loopback HTTP API, real-time SSE event stream (`/v1/events/stream`), device auth & lockouts, Tailscale Serve proxy status, HTML preview validation/rendering, secrets request flow, and offline-verified signed updater with rollback.
- **Zero-key Demo & Dry-run**: Deterministic `DEMO MODE` (`fleet-watch demo` / `?demo=1`) and non-destructive `fleet-watch doctor --dry-run`.
- **Workspace & Git Operations**: Workspace tree/file/git APIs, isolated git worktree creation/listing/pruning, PR watch with CI log inspection and reruns, backlog & feature-request tracking with bookmarks, and config import/export.

### Multi-Agent Orchestration, Routing & Schedules
- **Multi-Provider & Harness Support**: Built-in adapters for `ClaudeCode`, `CodexCli`, `GeminiCli`, `Antigravity`, `Freehand`, `OpenCode`, and `Pi`, plus universal custom providers, user cores, and local LLM offload (`Bonsai`, `Qwen4`) and Colab GPU offload.
- **Auto & Pro Routing**: GLiClass task classification (`/v1/auto/classify`), editable Auto/Pro routing matrices, quota-aware fallback chains, prompt steering, and queued run ordering.
- **Delegates, Threads & T3 Bridge**: Async delegate dispatch, thread launch/send/tail/interrupt, wake delivery inbox, and low-latency T3 Code HTTP/WebSocket bridge.
- **Schedules, 24/7 Loops & Coach Loop**: Cron/interval scheduler, **16 editable & custom-creatable 24/7 curated loops**, Polymath starter packs (`music`, `math`, `science`, `racing`, `video_games`), custom scripts, and Coach Loop L2 lesson proposal/verification.

### Token Economics, Meters & Pacing
- **Provider Usage Ledgers (`fw-meters`)**: Live usage meters, cache-miss tracking, reset windows, token economics, and honest `unknown` reporting when readings are unavailable.
- **Pacing Modes & Delegation Balance**: `auto`, `normal`, `catch_up`, `slow`, `burn`, and `hold` pacing modes, Colab pacing, and Subscription Optimization.

### RAG, Knowledge & Memory
- **Hybrid Local SQLite RAG**: SQLite FTS5 lexical search + compact int8 vector Hybrid RRF search, incremental file sync with configurable auto-sync cadence, Live Query Playground, Editable Source Manager, thread search, project rules, and memory file management.

### Governance, Safety & Review
- **12 Hook Modes (`fw-hook-shim`)**: `auto_refill`, `dispatch_gate_hook`, `guard_commands`, `guard_paths`, `guard_protected_branches`, `handoff_snapshot`, `lesson_prompt_inject`, `prompt_cache_guard`, `rag_inject`, `surgical_read_guard`, `usage_hook`, `usage_statusline`.
- **Policy, Skills & Gates**: File visibility policy, hash-verified standing grants, skill frontmatter/link validation + local guard verdicts, CLI repetition guard, review process tracking, and `tools/verify.py` CORE/regression gates.

### Client Surfaces
- **Web & Mobile Webview (5 tabs, 52 settings groups)**: `Chats` (Main Console + Side Chats), `Project`, `Constellation` (3D Orbit topology), `Monitor`, and `Fleet`, with Theme Studio, Obsidian/Alabaster/Transparent/Ultra-Clear surfaces, and mobile Tailscale access.
- **Tauri Desktop App (8 views, 31 panels, 40 IPC commands)**: `Overview`, `Timeline`, `Orbit`, `Flowchart`, `Safety`, `Fleet`, `Schedules`, and `Panels`, including Agent Brain, Approval Inbox, Context Window, Hardware Resource Gates, Live Chat Composer, Pre-Tool Settings, Pro Power, RAG Directory/Visualizer, Rule Builder, Scheduled Tasks, Theme Studio, Updates, and XREAL Glasses HUD.
- **Android & iOS Companions**: Native Android APK (`com.fleetwatch.app`) with Bubbles API support and Expo Mobile screens (`ConsoleScreen`, `FleetScreen`, `MonitorScreen`, `SettingsScreen`).

<details>
<summary>Complete itemized inventory (CLI commands, 51 MCP tools, 16 curated loops, 31 desktop panels)</summary>

- **CLI commands (15):** `auth`, `compact-output`, `demo`, `diagnostics`, `doctor`, `harness`, `hooks`, `license`, `ops`, `pace`, `providers`, `status`, `update`, `version`, `watch`
- **MCP tools (51):** `ci_logs`, `ci_rerun`, `collab_fetch`, `collab_headers`, `collab_post`, `collab_read`, `collab_status`, `delegate_task`, `device_action`, `device_list`, `device_screenshot`, `lesson_get`, `lesson_list`, `lesson_match`, `lesson_propose`, `lesson_search`, `lesson_status`, `lesson_verify`, `mcp_server_update`, `orchestrator_capabilities`, `pace_status`, `pr_list`, `pr_unwatch`, `pr_watch`, `preview_open`, `preview_screenshot`, `preview_status`, `project_rules`, `queue_status`, `rag_document`, `rag_search`, `request_secret`, `roster_status`, `schedule_delete`, `schedule_list`, `schedule_task`, `task_cancel`, `task_list`, `task_status`, `team_gate`, `thread_interrupt`, `thread_launch`, `thread_list`, `thread_organize`, `thread_read`, `thread_send`, `usage_history`, `usage_status`, `worktree_create`, `worktree_list`, `worktree_remove`
- **Curated 24/7 loops (16):** `competitor_parity`, `daemon_meter_health`, `design_cohesiveness_auditor`, `disk_grants_guard`, `dispatch_queue_tick`, `docs_links_hygiene`, `model-capability-calibration`, `morning_review_digest`, `online_research`, `oss_competitor_harvest`, `oss_privacy_security`, `polymath_investigation`, `rag_quality`, `smart_glasses_perf`, `ui_design_guide`, `worktree_cleanup`
- **Desktop panels (31):** `AgentBrainPanel`, `ApprovalInboxPanel`, `ByokByoSubPanel`, `CommercialOpsPanel`, `ConnectorsPanel`, `ContextWindowPanel`, `FleetGraphPanel`, `HardwareResourceGatesPanel`, `LicenseDiagnosticsPanel`, `LiveChatComposerPanel`, `OrbitConstellationPanel`, `PreToolSettingsPanel`, `ProPowerPanel`, `ProRoutingPanel`, `ProSafetyHooksPanel`, `ProjectVisualizerPanel`, `ProviderConnectPanel`, `ProviderPacingAndInstallPanel`, `ProvidersPacingPanel`, `QueueBookmarksPanel`, `RagDirectoryPanel`, `RagVisualizerPanel`, `RefillHookPanel`, `RuleBuilderPanel`, `ScheduledTasksPanel`, `TeamCloudCollaborationPanel`, `ThemeStudioPanel`, `TimelinePanel`, `UpdatesPanel`, `VisualizerPanel`, `XrealGlassesHudPanel`

</details>

## How the pieces fit

![Orbis Application Architecture Map showing client surfaces, fw-daemon control plane subsystems, external/local providers, and the 7 native Rust crates](docs/media/orbis-architecture-map.png)

*Full source-generated topology, crate breakdown, and OpenAPI v1 route tables: [`docs/ARCHITECTURE_MAP.md`](docs/ARCHITECTURE_MAP.md) · [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).*

| Component | Role |
| --- | --- |
| `fw-daemon` | Collects state, runs routing/RAG/schedules, and serves the canonical local `/v1/*` API & Web UI |
| `fleet-watch` | Inspects health, usage, licenses, ops, and diagnostics from the terminal (15 commands) |
| `fw-hook-shim` | Handles 12 configured agent guard, pacing, RAG, and handoff hook modes |
| `fw-mcp` | Exposes 51 Orbis orchestration, RAG, PR, and collab tools over stdio MCP |
| `fw-core` / `fw-contract` / `fw-meters` | Shared pacing, int8 RAG, skills/safety validators, typed OpenAPI v1 schemas, and usage ledgers |
| Tauri desktop & Mobile | Presents dashboards, 3D Orbit, Theme Studio, diagnostics, and private Tailscale mobile console |

## Package footprints and RAM

Measured pure-Rust v0.1.0 footprints on Windows x64 across the four release profiles (`headless`, `barebones`, `essential`, `full`). Core archive binaries (`fw-daemon` 8.27 MB, `fleet-watch` CLI 2.49 MB, `fw-mcp` 3.45 MB, `fw-hook-shim` 2.37 MB) are what `tools/release.py` packages in the release zip; UI/mobile/desktop packages and runtime data are installed or generated separately.

| Profile | Core archive binaries (in zip) | Separately installed / optional add-ons | Core archive size | Total with add-ons | Live RAM | Recommended min RAM |
| --- | --- | --- | --- | --- | --- | --- |
| **Headless Server** (`headless`) | `fw-daemon` (8.27 MB) + `fleet-watch` CLI (2.49 MB) + `fw-mcp` (3.45 MB) | None (headless service unit via systemd / Task Scheduler / launchd) | 14.2 MB uncompressed (8.27 + 2.49 + 3.45 = 14.21 MB; ~5.5 MB zip) | 14.2 MB | ~38-45 MB live RSS RAM | 128 MB |
| **Barebones** (`barebones`) | Headless binaries + `fw-hook-shim` (2.37 MB) | Main Console Web UI (3.34 MB) + pacing/burn gates + Auto router & fallback chain | 16.6 MB uncompressed (14.21 + 2.37 = 16.58 MB; ~6.4 MB zip) | 19.9 MB (16.58 + 3.34 = 19.92 MB) | ~40-60 MB daemon RSS RAM | 256 MB |
| **Pared Down (Essential)** (`essential`) | Headless binaries + `fw-hook-shim` (2.37 MB) | Main Console Web UI (3.34 MB) + Android APK (0.12 MB) + safety/guard hooks + local SQLite repo RAG index + Coach Loop + starter 24/7 loops & skills | 16.6 MB uncompressed (16.58 MB; ~6.4 MB zip) | 20.0 MB (20.04 MB) + local SQLite repo RAG index | ~45-80 MB daemon RSS RAM | 256-512 MB |
| **Full** (`full`) | Headless binaries + `fw-hook-shim` (2.37 MB) | Essential add-ons + Desktop Tauri app (3.45 MB) + Orbis topology + 2D grid + Theme Studio + all 24/7 loops + sanitized presets (zero secrets or personal paths) | 16.6 MB uncompressed (16.58 MB; ~6.4 MB zip) | 23.5 MB (23.49 MB) + local SQLite repo RAG index | ~45-80 MB daemon RSS + ~120-220 MB while Desktop WebView2 window is open | 512 MB (optional local LLMs like Bonsai/Qwen separate) |

See [Setup and service options](docs/SETUP.md#package-footprints-and-ram) for profile selection notes.

## Collaborator testing guide

From a clean checkout, run `python -I -B -X utf8 tools/verify.py --suite core`. This runs the locked Rust workspace, the documentation link checker and product tests. [Contributing](CONTRIBUTING.md)

## Repository map

- [Rust workspace](rust/) and [desktop app](desktop/)
- [Android companion](android/README.md), [Android Orbis app](android/fw-app/) and [iOS source](ios/)
- [Examples](examples/) and [wire contracts](docs/contracts/v1/)
- [Release workflow](.github/workflows/release.yml) and [CI checks](.github/workflows/ci.yml)

## Reference

[Architecture](docs/ARCHITECTURE.md) · [Provider configuration](docs/PROVIDERS_SCHEMA.md) · [Releases](https://github.com/AriJaeKim/orbis/releases)

## Local heartbeat traces

Set `ORBIS_LOCAL_TRACE=1` in the daemon environment to record heartbeat timings.
Recording is off by default. Restart without the variable to stop recording.
Run `fleet-watch diagnostics --trace latest` or replace `latest` with a numeric
trace ID. Use `--skill-dir DIR` for a custom root. This terminal view is separate
from JSON and ZIP exports and reads only `daemon/telemetry.sqlite` on local disk.
Each heartbeat flushes its batch. The store retains up to 100,000 spans across
the newest 24 hours of event time, with 10-second summaries per operation and
provider. The viewer displays up to 512 spans per trace.

## License & Thanks

Orbis is open-source software licensed under the [MIT License](LICENSE). See [NOTICE](NOTICE) for third-party notices and [Special Thanks](THANKS.md) for the people and projects behind Orbis.

Special thanks to **hackcasual**, **My Wife**, and **Chris Dawson**

If Orbis saves you quota or time, you can support development via [GitHub Sponsors](https://github.com/sponsors/AriJaeKim).
