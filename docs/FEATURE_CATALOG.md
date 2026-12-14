# Orbis Feature Catalog

Generated from repository source. Some capabilities depend on build flags, configuration or access. See the [Architecture Map](ARCHITECTURE_MAP.md) for dispatch, storage and system topology.

## Executive Feature Summary

| Surface | Count |
| --- | --- |
| Workspace crates | 6 |
| API route families | 79 |
| Route literals and prefixes | 226 |
| MCP tools | 49 |
| CLI commands | 12 |
| Web tabs | 5 |
| Settings groups | 53 |
| Desktop views | 8 |
| Desktop panels | 31 |
| Test suites (files) | 287 |

Workspace · `fw-cli`, `fw-core`, `fw-daemon`, `fw-hooks`, `fw-mcp`, `fw-meters`

Route families follow the architecture map. Each namespace groups single-segment paths under `(root)`. Trailing slashes indicate dynamic prefixes. The tables below group paths by task.

## Core Platform & Control Plane

| Capability | API entry points |
| --- | --- |
| Attachments & transcription | `/api/attachments`, `/api/transcribe`, `/v1/attachments`, `/v1/transcribe` |
| Authentication & sessions | `/v1/auth/login`, `/v1/auth/logout`, `/v1/auth/reset`, `/v1/auth/status`, `/v1/devices`, `/v1/devices/` |
| Diagnostics & health | `/api/status`, `/v1/diagnostics/export`, `/v1/health`, `/v1/ready`, `/v1/status`, `/v1/telemetry/resources` |
| Feature requests & backlog | `/api/backlog`, `/api/backlog/`, `/api/feature-requests`, `/api/feature-requests/`, `/v1/backlog`, `/v1/backlog/`, `/v1/feature-requests`, `/v1/feature-requests/` |
| Fleet & dashboard | `/api/fleet/peers`, `/api/live`, `/v1/dashboard`, `/v1/dashboard/snapshot`, `/v1/fleet/peers`, `/v1/live` |
| Import & export | `/api/export/configs-md`, `/api/export/info`, `/api/import/service`, `/v1/export/configs-md`, `/v1/export/info`, `/v1/import/service` |
| Licensing | `/v1/license`, `/v1/license/import` |
| PR watch & CI | `/v1/prs`, `/v1/prs/`, `/v1/prs/watch`, `/v1/prs/watch/` |
| Preview | `/v1/preview/html/validate`, `/v1/preview/open`, `/v1/preview/screenshot`, `/v1/preview/status` |
| Runtime switches & capabilities | `/api/toggles`, `/v1/capabilities`, `/v1/toggles` |
| SSE events | `/v1/events/stream` |
| Secrets request flow | `/v1/secrets/`, `/v1/secrets/pending`, `/v1/secrets/request` |
| Standalone cutover | `/api/standalone/cutover`, `/v1/cutover/readiness`, `/v1/cutover/safe-console-check`, `/v1/standalone/cutover` |
| Tailscale & Serve proxy | `/api/tailscale/status`, `/v1/tailscale/status` |
| Updater & rollback | `/v1/updater/check`, `/v1/updater/remove`, `/v1/updater/restore`, `/v1/updater/status` |
| Workspace files & Git | `/api/workspace/file`, `/api/workspace/git`, `/api/workspace/tree`, `/v1/workspace/file`, `/v1/workspace/git`, `/v1/workspace/tree` |
| Worktrees | `/v1/worktrees`, `/v1/worktrees/` |

Use `ci_logs` and `ci_rerun` for watched pull requests.

Source · [auth_store](../rust/crates/fw-daemon/src/auth_store.rs), [tailscale](../rust/crates/fw-daemon/src/tailscale.rs), [updater](../rust/crates/fw-daemon/src/updater.rs), [secrets_prompt](../rust/crates/fw-daemon/src/secrets_prompt.rs), [sse](../rust/crates/fw-daemon/src/sse.rs), [pr_watch](../rust/crates/fw-daemon/src/pr_watch.rs)

## Multi-Agent Orchestration & Routing

| Capability | API entry points |
| --- | --- |
| 24/7 improvement loops | `/api/loops/catalog`, `/api/loops/toggle`, `/v1/loops/catalog`, `/v1/loops/toggle` |
| Auto-delegation & resource guards | `/api/auto/classify`, `/api/auto/policy`, `/v1/auto/classify`, `/v1/auto/policy`, `/v1/delegates`, `/v1/delegates/` |
| Coach loop & lessons | `/api/coach/tick`, `/v1/coach/lessons`, `/v1/coach/lessons/propose`, `/v1/coach/lessons/verify`, `/v1/coach/tick` |
| Custom harnesses | `/api/harnesses`, `/v1/harness/prompt`, `/v1/harnesses` |
| Dispatch evaluation & ledger | `/v1/dispatch/evaluate`, `/v1/dispatch/ledger` |
| Experiments | `/v1/experiments`, `/v1/experiments/`, `/v1/experiments/settings` |
| MCP servers | `/v1/mcp`, `/v1/mcp/servers`, `/v1/mcp/servers/` |
| Multi-provider adapters & models | `/api/local-llm/config`, `/api/local-llm/start`, `/api/local-llm/status`, `/api/local-llm/stop`, `/api/models`, `/api/models/refresh`, `/api/providers/auth`, `/api/providers/capabilities`, `/api/providers/codex-api`, `/api/providers/eval`, `/api/providers/outcome`, `/api/providers/script`, `/api/providers/test`, `/v1/models/catalog`, `/v1/models/refresh`, `/v1/models/registry`, `/v1/models/registry/`, `/v1/models/registry/probe`, `/v1/providers`, `/v1/providers/auth`, `/v1/providers/capabilities`, `/v1/providers/codex-api`, `/v1/providers/custom`, `/v1/providers/custom/`, `/v1/providers/eval`, `/v1/providers/ingest`, `/v1/providers/outcome`, `/v1/providers/script`, `/v1/providers/test` |
| Polymath Packs | `/v1/packs`, `/v1/packs/` |
| Prompt router, steering & queue | `/api/adhoc`, `/api/adhoc/`, `/api/clarify`, `/api/orchestrator/chat`, `/api/prompt`, `/api/prompt/history`, `/api/prompt/steer`, `/api/prompt/trace`, `/v1/adhoc`, `/v1/adhoc/`, `/v1/clarify`, `/v1/prompt/history`, `/v1/prompt/steer`, `/v1/prompt/trace` |
| Schedules | `/api/fw-schedules`, `/api/fw-schedules/`, `/api/fw-schedules/preview`, `/api/schedules`, `/api/schedules/`, `/api/schedules/preview`, `/v1/schedules`, `/v1/schedules/`, `/v1/schedules/preview` |
| T3 bridge | `/v1/integrations/t3`, `/v1/integrations/t3/quota-source`, `/v1/integrations/t3/threads`, `/v1/integrations/t3/threads/`, `/v1/t3/quota` |
| Threads & output | `/api/thread`, `/api/thread-output`, `/api/threads`, `/api/threads/`, `/v1/threads`, `/v1/threads/` |
| Wake delivery | `/v1/wake/delivery`, `/v1/wake/inbox`, `/v1/wake/poll`, `/v1/wake/status` |

Built-in harness adapters · `ClaudeCode`, `CodexCli`, `GeminiCli`, `Antigravity`, `Freehand`, `OpenCode`, `Pi`

Starter packs · `music`, `math`, `science`, `racing`, `video_games`

Source · [http/delegate_guards](../rust/crates/fw-daemon/src/http/delegate_guards.rs), [queued_run_order](../rust/crates/fw-daemon/src/queued_run_order.rs), [auto_router](../rust/crates/fw-daemon/src/auto_router.rs), [schedule_runner](../rust/crates/fw-daemon/src/schedule_runner.rs), [t3_integration](../rust/crates/fw-daemon/src/t3_integration.rs)

## Token Economics, Meters & Pacing

| Capability | API entry points |
| --- | --- |
| Colab pacing | `/api/colab/pacing`, `/v1/colab/pacing` |
| Colab runtime | `/v1/colab/settings`, `/v1/colab/start`, `/v1/colab/status`, `/v1/colab/stop` |
| Delegation balance policy | `/v1/delegation/balance`, `/v1/delegation/balance/policy` |
| Pacing modes | `/v1/pacing`, `/v1/providers/pacing-mode` |
| Usage meters & token economics | `/v1/token-economics` |

Accepted provider pacing modes · `auto`, `normal`, `catch_up`, `slow`, `burn`, `hold`

Source · [meters](../rust/crates/fw-daemon/src/meters.rs), [token_economics](../rust/crates/fw-daemon/src/token_economics.rs), [balance_input](../rust/crates/fw-daemon/src/balance_input.rs), [colab_pacing](../rust/crates/fw-daemon/src/colab_pacing.rs)

Web Settings includes **Subscription Optimization**.

## RAG, Knowledge & Memory

| Capability | API entry points |
| --- | --- |
| Context policy | `/v1/context-policy` |
| Incremental sync | `/api/rag/sync`, `/api/rag/sync/config`, `/v1/rag/sync`, `/v1/rag/sync/config` |
| Memory files | `/api/memory-files`, `/api/memory-files/`, `/v1/memory-files`, `/v1/memory-files/` |
| Projects | `/api/projects`, `/api/projects/`, `/v1/projects`, `/v1/projects/` |
| Retrieval & collections | `/api/rag/collections`, `/api/rag/contents`, `/api/rag/engine`, `/api/rag/policy`, `/api/rag/probe`, `/api/rag/rebuild`, `/v1/rag/collections`, `/v1/rag/contents`, `/v1/rag/engine`, `/v1/rag/policy`, `/v1/rag/probe`, `/v1/rag/query`, `/v1/rag/rebuild` |
| Thread search | `/api/rag/threads/search`, `/v1/rag/threads/search` |

Source · [rag_indexer](../rust/crates/fw-daemon/src/rag_indexer.rs), [rag_sqlite](../rust/crates/fw-daemon/src/rag_sqlite.rs), [rag_vector_provider](../rust/crates/fw-daemon/src/rag_vector_provider.rs), [dynamic_rag](../rust/crates/fw-daemon/src/dynamic_rag.rs), [thread_rag](../rust/crates/fw-daemon/src/thread_rag.rs)

SQLite FTS5 supports lexical lookup.

Hybrid RRF combines ranked results with compact int8 vector search.

The project page exposes **Project Rules**.

## Governance, Safety & Review

| Capability | API entry points |
| --- | --- |
| File visibility policy | `/api/file-policy`, `/api/file-policy/check`, `/v1/file-policy`, `/v1/file-policy/check`, `/v1/file-policy/session` |
| Grants | `/v1/grants` |
| Hooks, timers & scripts | `/api/hooks/toggle`, `/v1/custom-scripts`, `/v1/custom-scripts/`, `/v1/custom-scripts/config`, `/v1/hook-timers`, `/v1/hook-timers/`, `/v1/scripts`, `/v1/scripts/`, `/v1/scripts/config` |
| Review process | `/v1/review-process`, `/v1/reviews`, `/v1/reviews/` |
| Verification gates & regression | `/api/regression/summary`, `/v1/regression/summary`, `/v1/verify` |

Source · [file_policy](../rust/crates/fw-daemon/src/file_policy.rs), [hook_timers](../rust/crates/fw-daemon/src/hook_timers.rs), [grants](../rust/crates/fw-daemon/src/grants.rs), [review_process](../rust/crates/fw-daemon/src/review_process.rs), [regression](../rust/crates/fw-daemon/src/regression.rs)

OSS and privacy gates · `test_oss_metadata`, `test_oss_privacy_guard`

### Test suites

| Suite | Files | Discovery |
| --- | --- | --- |
| Python | 46 | `tests/test_*.py` |
| Web & shell scripts | 48 | `tests/**/*.test.*` |
| Rust integration | 44 | `rust/crates/*/tests/*.rs` |
| Desktop | 140 | `desktop/src/**/*.test.*` |
| Mobile | 1 | `mobile/tests/*.test.*` |
| Android Java | 7 | `android/*/test/**/*Test.java` |
| Android JS | 1 | `android/*/test/*.test.js` |

Counts exclude inline Rust tests and nested integration helpers.

## Client Surfaces

### Web tabs & Settings groups

Tab IDs · `chats`, `project`, `constellation`, `monitor`, `fleet`

| Catalog category | Settings labels |
| --- | --- |
| Appearance & layout | `Interface Style`, `Font Size`, `Menu Size`, `Theme studio`, `Theme Presets`, `Vibe a Theme`, `Backgrounds & Local Wallpaper`, `Live Background & Wallpaper`, `Custom Color Pickers`, `Saved Themes`, `Built-in SVG Avatars (Zero External URLs)`, `Orbis Display & Nodes`, `Orbis Ring Order`, `Reset Layout (Per Page)`, `Drawer Swipes` |
| Automation & governance | `File Visibility & Access`, `FW Review Process`, `Improvement & 24/7 Autopilot Loops`, `Safety & Hooks`, `Hook Timers & Custom Scripts`, `Auto Task Delegation`, `Auto Mode Policy & Routing Matrix` |
| Connections & operations | `App & Connection`, `Phone Settings`, `T3 Code`, `Live Subsystem JSON Inspector`, `Pro Operator Envelope`, `Diagnostics & Reset`, `License & Build`, `Quick Connect`, `Import & Export` |
| General & experience | `Reply defaults`, `Experience Presets`, `Overview Blocks`, `Quick Jump & Live Commands`, `Main Console`, `Customizability Prompt`, `Guide & Help`, `Experience Level` |
| Providers & routing | `Subscription Optimization`, `Universal Providers (+ Add Any Provider)`, `Providers & Models`, `Custom Harnesses`, `Polymath Packs`, `Provider & Compute Blocks`, `Default Text-Gen / Local Model`, `User Cores`, `Install / Connect Your Own Core`, `RAG Engine Type`, `Model + Effort Routing`, `Engine Limits & Refill`, `Pro Routing Rules`, `Per-Provider Granularity` |

### Desktop Tauri views, panels & components

Navigation · `Overview`, `Timeline`, `Orbit`, `Flowchart`, `Safety`, `Fleet`, `Schedules`, `Panels`

Panels are components whose names end in `Panel`. Paths are relative to `desktop/src`.

| Folder | TSX components |
| --- | --- |
| . | `App`, `Banners`, `CollapsibleCard`, `FleetGraphPanel`, `LicenseDiagnosticsPanel`, `ModeSwitcher`, `NavTabs`, `OnboardingModal`, `ProviderConfigEditor`, `ProvidersPacingPanel`, `QueueBookmarksPanel`, `RichText`, `SettingsPrimitives`, `ThreadActionScope`, `ThreadsToggleButton`, `ThreadsWorkspace`, `UpdatesPanel` |
| components | `CommandPalette`, `CoreGateWaterfall`, `FleetMeshSharingCard`, `MasterDetailPane`, `RagCorpusStrip`, `ReplyDisclosure`, `StateViews`, `SubagentInspectorDrawer`, `TufteMicroCharts` |
| components/add-provider | `AddProviderModal` |
| components/agent-brain | `AgentBrainPanel` |
| components/approval-inbox | `ApprovalInboxPanel` |
| components/auto-task-routing | `AutoTaskRoutingSettings` |
| components/burn-mode-models | `BurnModeModelsCard` |
| components/cloud-hud | `TeamCloudCollaborationPanel`, `XrealGlassesHudPanel` |
| components/colab-controls | `ColabControlsCard` |
| components/commercial-ops | `ByokByoSubPanel`, `CommercialOpsPanel`, `HealthProbeAndSupportCard`, `Layer3MeterReceiptsCard` |
| components/connectors | `ConnectorsPanel` |
| components/dashboard-grid | `DraggableDashboardGrid`, `ShippedFeedCard` |
| components/dynamic-rag | `DynamicRagSettingsCard` |
| components/fleet-telemetry-bar | `FleetTelemetryBar` |
| components/layout-canvas | `DesktopLayoutCanvas` |
| components/license | `LicenseCard` |
| components/live-chat | `LiveChatComposerPanel` |
| components/miro-flowchart | `MiroFlowchartCanvas` |
| components/onboarding | `CohortFeedbackModal`, `ProviderConnectCard` |
| components/operator-controls | `ContextWindowPanel`, `HardwareResourceGatesPanel`, `ProSafetyHooksPanel` |
| components/orbis-flowchart | `OrbisFlowchartView` |
| components/orbit | `OrbitAndFleetGuideModal`, `OrbitConstellationPanel` |
| components/orchestrator-page | `CopyEntryButton`, `OrchestratorPage`, `SideChatsStrip` |
| components/pretool-settings | `PreToolSettingsPanel` |
| components/pro-power | `AirGapAndRollbackCard`, `ProPowerPanel`, `QuietHoursAutonomyCard`, `StorageSweeperCard`, `TokenEfficiencyAndResetsCard` |
| components/pro-routing | `ModelPickers`, `ProRoutingPanel` |
| components/project-create | `NewProjectModal` |
| components/project-visualizer | `ProjectVisualizerPanel` |
| components/provider-connect | `ProviderConnectPanel` |
| components/provider-pacing | `ProviderPacingAndInstallPanel` |
| components/rag-directory | `RagDirectoryPanel` |
| components/rag-trace | `RagTraceCard` |
| components/rag-visualizer | `RagVisualizerPanel` |
| components/refill-hook | `RefillHookPanel` |
| components/rule-builder | `RuleBuilderPanel` |
| components/scheduled-tasks | `ScheduleForm`, `ScheduledTasksPanel` |
| components/settings-shell | `WideSettingsShell` |
| components/tailscale-qr | `TailscalePairingCard`, `TailscaleQrCard` |
| components/theme-studio | `CompanionWidget`, `ThemeStudioPanel` |
| components/timeline | `AgentWorkSwimlanes`, `MaximizeUsageControl`, `PrioritizationMvpBoard`, `TimelinePanel` |
| components/token-economics | `TokenEconomicsCard` |
| components/visualizer | `MultiVisualizerDeck`, `VisualizerPanel` |
| panelWorkbench | `PanelWorkbench` |

### Android APK & Mobile Expo shells

| Shell | Package or screens | Entry point |
| --- | --- | --- |
| Android APK | `cuw.companion` | `android/build_apk.py` |
| Android APK | `com.fleetwatch.app` | `android/fw-app/build_fw_apk.py` |
| Mobile Expo | `ConsoleScreen`, `FleetScreen`, `MonitorScreen`, `SettingsScreen` | `mobile/src/App.tsx` |

### `fleet-watch` commands

`version`, `status`, `pace`, `watch`, `providers`, `license`, `update`, `diagnostics`, `auth`, `doctor`, `harness`, `compact-output`

### `fw-mcp` tools by capability

| Capability | Tool names |
| --- | --- |
| Collab | `collab_fetch`, `collab_headers`, `collab_post`, `collab_read`, `collab_status`, `roster_status` |
| Delegate | `delegate_task`, `task_cancel`, `task_list`, `task_status` |
| Device | `device_action`, `device_list`, `device_screenshot` |
| Lesson | `lesson_get`, `lesson_list`, `lesson_match`, `lesson_propose`, `lesson_search`, `lesson_status`, `lesson_verify` |
| Mcp Manager | `mcp_server_update` |
| Orchestrator | `orchestrator_capabilities` |
| Pace Status | `pace_status` |
| Pr | `ci_logs`, `ci_rerun`, `pr_list`, `pr_unwatch`, `pr_watch` |
| Preview | `preview_open`, `preview_screenshot`, `preview_status` |
| Queue Status | `queue_status` |
| Rag Search | `rag_search` |
| Schedule | `schedule_delete`, `schedule_list`, `schedule_task` |
| Secret | `request_secret` |
| Team Gate | `team_gate` |
| Thread | `thread_interrupt`, `thread_launch`, `thread_list`, `thread_organize`, `thread_read`, `thread_send` |
| Usage History | `usage_history` |
| Usage Status | `usage_status` |
| Worktree | `worktree_create`, `worktree_list`, `worktree_remove` |

## How Continuous Updates Work

Run from the repository root and commit the regenerated catalog with the source change.

```sh
python -I -B -X utf8 tools/generate_feature_catalog.py
python -I -B -X utf8 tools/generate_feature_catalog.py --check
```

Python test discovery checks the committed bytes. Update the shared scanners when declaration
formats change. New route topics appear under Other API surfaces until categorized.

For a daily scheduler, use `--out <registered-root>/docs/FEATURE_CATALOG.md` and verify that
path with `--check --out`. The next enabled RAG sync indexes changed Markdown.
