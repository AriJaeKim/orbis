# Orbis Feature Catalog

Generated from repository source. Some capabilities depend on build flags, configuration or access. See the [Architecture Map](ARCHITECTURE_MAP.md) for dispatch, storage and system topology.

## Executive Feature Summary

| Surface | Count |
| --- | --- |
| Workspace crates | 7 |
| API route families | 82 |
| Route literals and prefixes | 247 |
| MCP tools | 51 |
| CLI commands | 13 |
| Web tabs | 5 |
| Settings groups | 53 |
| Desktop views | 8 |
| Desktop panels | 31 |
| Test suites (files) | 338 |

Workspace · `fw-cli`, `fw-contract`, `fw-core`, `fw-daemon`, `fw-hooks`, `fw-mcp`, `fw-meters`

Route families follow the architecture map. Each namespace groups single-segment paths under `(root)`. Trailing slashes indicate dynamic prefixes. The tables below group paths by task.

## Feature Reality Scorecard & Open Gaps

These counts describe source wiring. Deployment and runtime behavior require separate checks. Each surface counts once per inventory. Tauri commands need registration and a reachable literal call (including known bridges). Caller-only names indicate drift. API families need dispatch and a client request for every literal or prefix. Mixed coverage is partial. A settings group needs a bound control, which can act locally. Dynamic calls can be missed. Hook modes need shim dispatch, compatible CLI events, matching config consumption, an authenticated handler, a mounted editor and custom creation. Curated loops need a resolved Rust prompt, persisted opt-in, authenticated editing and custom creation, and a scheduler that collects due work and executes prompts. Record-only dispatch cannot qualify. Legacy includes duplicate controls and aliases that may still serve callers.

Found client requests for **164 of 247** cataloged routes and reachable mounts for **31 of 31** desktop panels before applying behavioral overrides. Static checks determine **267** entries. Manifest overrides determine **50** entries.

| Surface | Live & Wired | Built / Unwired | Partially Wired / Drifted | Dead / Legacy | Total |
| --- | --- | --- | --- | --- | --- |
| API route families | 39 | 13 | 11 | 19 | 82 |
| MCP tools | 51 | 0 | 0 | 0 | 51 |
| CLI commands | 13 | 0 | 0 | 0 | 13 |
| Web tabs | 3 | 0 | 2 | 0 | 5 |
| Settings groups | 39 | 0 | 12 | 2 | 53 |
| Tauri commands | 40 | 0 | 0 | 0 | 40 |
| Desktop views | 7 | 1 | 0 | 0 | 8 |
| Desktop panels | 24 | 0 | 7 | 0 | 31 |
| Hook modes | 0 | 12 | 0 | 0 | 12 |
| Curated loops | 0 | 13 | 3 | 0 | 16 |
| Mobile shells and screens | 5 | 1 | 0 | 0 | 6 |
| **Total** | 221 | 40 | 35 | 21 | 317 |

<details><summary>Per-surface status matrix (API families omit the leading slash)</summary>

| Surface | Status | Entries |
| --- | --- | --- |
| API route families | Live & Wired | `api/adhoc`, `api/coach`, `api/export`, `api/fleet`, `api/hooks`, `api/import`, `api/local-llm`, `api/regression`, `api/tailscale`, `v1/auth`, `v1/backlog`, `v1/colab`, `v1/custom-scripts`, `v1/dashboard`, `v1/delegation`, `v1/devices`, `v1/diagnostics`, `v1/events`, `v1/experiments`, `v1/feature-requests`, `v1/file-policy`, `v1/glasses`, `v1/hook-timers`, `v1/license`, `v1/mcp`, `v1/memory-files`, `v1/models`, `v1/packs`, `v1/preview`, `v1/projects`, `v1/rag`, `v1/reviews`, `v1/secrets`, `v1/team`, `v1/telemetry`, `v1/threads`, `v1/updater`, `v1/wake`, `v1/worktrees` |
| API route families | Built / Unwired | `api/custom-scripts`, `api/fw-schedules`, `api/orchestrator`, `api/t3`, `v1/adhoc`, `v1/coach`, `v1/cutover`, `v1/delegates`, `v1/dispatch`, `v1/harness`, `v1/integrations`, `v1/prs`, `v1/standalone` |
| API route families | Partially Wired / Drifted | `api/(root)`, `api/auto`, `api/prompt`, `api/providers`, `api/rag`, `api/workspace`, `v1/(root)`, `v1/loops`, `v1/providers`, `v1/schedules`, `v1/workspace` |
| API route families | Dead / Legacy | `api/colab`, `api/feature-requests`, `api/file-policy`, `api/loops`, `api/memory-files`, `api/models`, `api/projects`, `api/schedules`, `api/standalone`, `api/threads`, `v1/auto`, `v1/export`, `v1/fleet`, `v1/import`, `v1/prompt`, `v1/regression`, `v1/scripts`, `v1/t3`, `v1/tailscale` |
| MCP tools | Live & Wired | `ci_logs`, `ci_rerun`, `collab_fetch`, `collab_headers`, `collab_post`, `collab_read`, `collab_status`, `delegate_task`, `device_action`, `device_list`, `device_screenshot`, `lesson_get`, `lesson_list`, `lesson_match`, `lesson_propose`, `lesson_search`, `lesson_status`, `lesson_verify`, `mcp_server_update`, `orchestrator_capabilities`, `pace_status`, `pr_list`, `pr_unwatch`, `pr_watch`, `preview_open`, `preview_screenshot`, `preview_status`, `project_rules`, `queue_status`, `rag_document`, `rag_search`, `request_secret`, `roster_status`, `schedule_delete`, `schedule_list`, `schedule_task`, `task_cancel`, `task_list`, `task_status`, `team_gate`, `thread_interrupt`, `thread_launch`, `thread_list`, `thread_organize`, `thread_read`, `thread_send`, `usage_history`, `usage_status`, `worktree_create`, `worktree_list`, `worktree_remove` |
| CLI commands | Live & Wired | `auth`, `compact-output`, `diagnostics`, `doctor`, `harness`, `hooks`, `license`, `pace`, `providers`, `status`, `update`, `version`, `watch` |
| Web tabs | Live & Wired | `constellation`, `fleet`, `project` |
| Web tabs | Partially Wired / Drifted | `chats`, `monitor` |
| Settings groups | Live & Wired | `App & Connection`, `Auto Mode Policy & Routing Matrix`, `Auto Task Delegation`, `Backgrounds & Local Wallpaper`, `Built-in SVG Avatars (Zero External URLs)`, `Custom Color Pickers`, `Custom Harnesses`, `Default Text-Gen / Local Model`, `Diagnostics & Reset`, `Drawer Swipes`, `Experience Presets`, `FW Review Process`, `File Visibility & Access`, `Font Size`, `Guide & Help`, `Import & Export`, `Interface Style`, `Live Background & Wallpaper`, `Live Subsystem JSON Inspector`, `Main Console`, `Menu Size`, `Model + Effort Routing`, `Orbis Display & Nodes`, `Orbis Ring Order`, `Overview Blocks`, `Phone Settings`, `Polymath Packs`, `Provider & Compute Blocks`, `Quick Jump & Live Commands`, `Reply defaults`, `Reset Layout (Per Page)`, `Saved Themes`, `Subscription Optimization`, `T3 Code`, `Theme Presets`, `Theme studio`, `Universal Providers (+ Add Any Provider)`, `User Cores`, `Vibe a Theme` |
| Settings groups | Partially Wired / Drifted | `Customizability Prompt`, `Engine Limits & Refill`, `Hook Timers & Custom Scripts`, `Improvement & 24/7 Autopilot Loops`, `Install / Connect Your Own Core`, `License & Build`, `Per-Provider Granularity`, `Pro Operator Envelope`, `Pro Routing Rules`, `Quick Connect`, `RAG Engine Type`, `Safety & Hooks` |
| Settings groups | Dead / Legacy | `Experience Level`, `Providers & Models` |
| Tauri commands | Live & Wired | `activate_license_token`, `check_update_manifest`, `daemon_append_thread_message`, `daemon_cancel_delegate`, `daemon_change_thread`, `daemon_create_delegate`, `daemon_create_thread`, `daemon_get_balance`, `daemon_get_delegate`, `daemon_get_fleet_peers`, `daemon_get_thread`, `daemon_get_thread_page`, `daemon_get_toggles`, `daemon_harness_prompt`, `daemon_list_custom_providers`, `daemon_list_delegates`, `daemon_list_projects`, `daemon_list_threads`, `daemon_panel_request`, `daemon_patch_toggles`, `daemon_poll_events`, `daemon_put_balance_policy`, `daemon_save_custom_provider`, `daemon_save_project`, `daemon_schedule`, `export_diagnostics_bundle`, `export_diagnostics_report`, `get_daemon_license_status`, `get_daemon_live_view`, `get_dashboard_snapshot`, `get_license_details`, `get_license_status`, `get_orbis_snapshot`, `get_provider_config`, `get_providers_pacing`, `get_token_economics`, `get_update_status`, `import_license_json`, `set_provider_pacing_mode`, `verify_license_token` |
| Desktop views | Live & Wired | `Fleet`, `Flowchart`, `Orbit`, `Overview`, `Panels`, `Safety`, `Timeline` |
| Desktop views | Built / Unwired | `Schedules` |
| Desktop panels | Live & Wired | `ApprovalInboxPanel`, `ByokByoSubPanel`, `CommercialOpsPanel`, `ContextWindowPanel`, `FleetGraphPanel`, `HardwareResourceGatesPanel`, `LicenseDiagnosticsPanel`, `LiveChatComposerPanel`, `OrbitConstellationPanel`, `ProRoutingPanel`, `ProjectVisualizerPanel`, `ProviderPacingAndInstallPanel`, `ProvidersPacingPanel`, `QueueBookmarksPanel`, `RagDirectoryPanel`, `RagVisualizerPanel`, `RefillHookPanel`, `ScheduledTasksPanel`, `TeamCloudCollaborationPanel`, `ThemeStudioPanel`, `TimelinePanel`, `UpdatesPanel`, `VisualizerPanel`, `XrealGlassesHudPanel` |
| Desktop panels | Partially Wired / Drifted | `AgentBrainPanel`, `ConnectorsPanel`, `PreToolSettingsPanel`, `ProPowerPanel`, `ProSafetyHooksPanel`, `ProviderConnectPanel`, `RuleBuilderPanel` |
| Hook modes | Built / Unwired | `auto_refill`, `dispatch_gate_hook`, `guard_commands`, `guard_paths`, `guard_protected_branches`, `handoff_snapshot`, `lesson_prompt_inject`, `prompt_cache_guard`, `rag_inject`, `surgical_read_guard`, `usage_hook`, `usage_statusline` |
| Curated loops | Built / Unwired | `competitor_parity`, `design_cohesiveness_auditor`, `docs_links_hygiene`, `model-capability-calibration`, `morning_review_digest`, `online_research`, `oss_competitor_harvest`, `oss_privacy_security`, `polymath_investigation`, `rag_quality`, `smart_glasses_perf`, `ui_design_guide`, `worktree_cleanup` |
| Curated loops | Partially Wired / Drifted | `daemon_meter_health`, `disk_grants_guard`, `dispatch_queue_tick` |
| Mobile shells and screens | Live & Wired | `ConsoleScreen`, `FleetScreen`, `MonitorScreen`, `SettingsScreen`, `com.fleetwatch.app` |
| Mobile shells and screens | Built / Unwired | `cuw.companion` |

</details>

### Open gaps

The [classifier](../tools/feature_reality.py) checks client requests, command and tool dispatch, control bindings and app mounts. [Hook and loop checks](../tools/catalog_wiring.py) report missing links per item. Review the [manifest](feature_reality_manifest.json) when controls change or a behavioral gap closes. Each override requires a registered route or an exact source excerpt. Remove the override after verifying the fix.

| Surface | Affected entries | Evidence and follow-up |
| --- | --- | --- |
| API route families | `api/orchestrator`, `v1/harness` | [daemon_loop.rs](../rust/crates/fw-daemon/src/runtime/daemon_loop.rs) · Confirm the native harness is enabled for prompt execution. |
| API route families | `v1/delegates` | [daemon_loop.rs](../rust/crates/fw-daemon/src/runtime/daemon_loop.rs) · Confirm a delegate runner is configured. |
| API route families | `v1/prs` | [daemon_loop.rs](../rust/crates/fw-daemon/src/runtime/daemon_loop.rs) · Confirm PR polling is enabled. |
| API route families | 19 entries | [http.rs](../rust/crates/fw-daemon/src/http.rs) · Compatibility and duplicate paths. Check consumers before retiring aliases. |
| API route families | `v1/schedules`, `v1/loops` | [daemon_loop.rs](../rust/crates/fw-daemon/src/runtime/daemon_loop.rs) · Distinguish enrollment, recording and actual execution. |
| Web tabs | `chats` | [index.html](../web/index.html) · Check the error fallback for delegate polling. |
| Web tabs | `monitor` | [index.html](../web/index.html) · Check background polling when the Monitor tab is hidden. |
| Settings groups | `Providers & Models`, `Experience Level` | [index.html](../web/index.html) · Consolidate duplicate controls after checking both entry points. |
| Settings groups | `Engine Limits & Refill` | [index.html](../web/index.html) · Engine preferences persist. Verify runtime enforcement separately. |
| Settings groups | `Pro Routing Rules` | [index.html](../web/index.html) · Routing drafts stay on this device. The daemon auto-routing model uses a separate schema. |
| Settings groups | `RAG Engine Type` | [index.html](../web/index.html) · Verify retrieval uses the selected engine after saving. |
| Settings groups | `Improvement & 24/7 Autopilot Loops` | [service.rs](../rust/crates/fw-daemon/src/schedules/service.rs) · Show enrollment and actual runner state separately from enabled flags. |
| Settings groups | `Hook Timers & Custom Scripts` | [daemon_loop.rs](../rust/crates/fw-daemon/src/runtime/daemon_loop.rs) · Check timer worker enablement separately from script configuration. |
| Settings groups | `Quick Connect` | [index.html](../web/index.html) · Provider installation requires running the displayed script manually. |
| Settings groups | `Safety & Hooks` | [web_host_routes.rs](../rust/crates/fw-daemon/src/web_host_routes.rs) · Verify host registration and enforcement after editing policies. |
| Settings groups | `Install / Connect Your Own Core` | [index.html](../web/index.html) · The browser checks network endpoints via /healthz but cannot verify local binaries or Unix sockets. |
| Settings groups | `License & Build` | [index.html](../web/index.html) · Distinguish local input checks from remote or license verification. |
| Settings groups | `Per-Provider Granularity` | [index.html](../web/index.html) · Distinguish browser preferences from persistent provider writes. |
| Settings groups | `Pro Operator Envelope` | [index.html](../web/index.html) · Surface policy write failures. |
| Settings groups | `Customizability Prompt` | [index.html](../web/index.html) · Distinguish locally saved rules from applied commands. |
| Desktop views | `Schedules` | [daemon_loop.rs](../rust/crates/fw-daemon/src/runtime/daemon_loop.rs) · Requires daemon scheduling to be enabled. |
| Mobile shells and screens | `cuw.companion` | [MainActivity.java](../android/src/cuw/companion/MainActivity.java) · Standalone link launcher. |
| Desktop panels | `ConnectorsPanel` | [panelRegistry.tsx](../desktop/src/panelWorkbench/panelRegistry.tsx) · Connector changes remain local drafts. |
| Desktop panels | `RuleBuilderPanel` | [panelRegistry.tsx](../desktop/src/panelWorkbench/panelRegistry.tsx) · No guard evaluator or save path is available. |
| Desktop panels | `PreToolSettingsPanel` | [panelRegistry.tsx](../desktop/src/panelWorkbench/panelRegistry.tsx) · File policy is live. Rule edits remain local drafts. |
| Desktop panels | `ProSafetyHooksPanel` | [panelRegistry.tsx](../desktop/src/panelWorkbench/panelRegistry.tsx) · Hook timers and scripts are live. The master switch is a local draft. |
| Desktop panels | `AgentBrainPanel` | [panelRegistry.tsx](../desktop/src/panelWorkbench/panelRegistry.tsx) · MCP server changes are live. File and skill edits remain local drafts. |
| Desktop panels | `ProPowerPanel` | [panelRegistry.tsx](../desktop/src/panelWorkbench/panelRegistry.tsx) · Worktree scans are live. Pruning is disabled and rollback is a local preview. |
| Desktop panels | `ProviderConnectPanel` | [panelRegistry.tsx](../desktop/src/panelWorkbench/panelRegistry.tsx) · Reads /v1/providers/auth connection status, but in-app sign-in, Codex API key setup, and local provider probes are not wired in the workbench. |
| Hook modes | `auto_refill`, `dispatch_gate_hook`, `guard_commands`, `guard_paths`, `guard_protected_branches`, `handoff_snapshot`, `lesson_prompt_inject`, `prompt_cache_guard`, `rag_inject`, `surgical_read_guard`, `usage_hook`, `usage_statusline` | Missing or inconsistent evidence for compatible CLI event registration, matching config consumer, authenticated mode handler, mounted hook editor, custom hook creation. |
| Curated loops | `competitor_parity`, `design_cohesiveness_auditor`, `docs_links_hygiene`, `model-capability-calibration`, `morning_review_digest`, `online_research`, `oss_competitor_harvest`, `oss_privacy_security`, `polymath_investigation`, `rag_quality`, `smart_glasses_perf`, `ui_design_guide`, `worktree_cleanup` | Missing or inconsistent evidence for mounted loop editor, custom loop creation, authenticated loop catalog handler, authenticated loop toggle handler. |
| Curated loops | `daemon_meter_health`, `disk_grants_guard`, `dispatch_queue_tick` | Missing or inconsistent evidence for mounted loop editor, custom loop creation, authenticated loop catalog handler, authenticated loop toggle handler, editor reflects the template default before enrollment. |

## Core Platform & Control Plane

| Capability | API entry points |
| --- | --- |
| Attachments & transcription | `/api/attachments`, `/api/transcribe`, `/v1/attachments`, `/v1/transcribe` |
| Authentication & sessions | `/v1/auth/login`, `/v1/auth/logout`, `/v1/auth/reset`, `/v1/auth/status`, `/v1/devices`, `/v1/devices/` |
| Diagnostics & health | `/api/status`, `/v1/diagnostics/export`, `/v1/health`, `/v1/ready`, `/v1/status`, `/v1/telemetry/resources` |
| Feature requests & backlog | `/api/backlog`, `/api/feature-requests`, `/api/feature-requests/`, `/v1/backlog`, `/v1/backlog/`, `/v1/backlog/bookmarks`, `/v1/backlog/status-summary`, `/v1/feature-requests`, `/v1/feature-requests/` |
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
| Worktrees | `/v1/worktrees`, `/v1/worktrees/`, `/v1/worktrees/prune` |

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
| Multi-provider adapters & models | `/api/local-llm/config`, `/api/local-llm/start`, `/api/local-llm/status`, `/api/local-llm/stop`, `/api/models`, `/api/models/refresh`, `/api/providers/auth`, `/api/providers/capabilities`, `/api/providers/codex-api`, `/api/providers/eval`, `/api/providers/outcome`, `/api/providers/script`, `/api/providers/test`, `/v1/models`, `/v1/models/catalog`, `/v1/models/probe`, `/v1/models/refresh`, `/v1/models/registry`, `/v1/models/registry/`, `/v1/models/registry/probe`, `/v1/providers`, `/v1/providers/auth`, `/v1/providers/capabilities`, `/v1/providers/codex-api`, `/v1/providers/custom`, `/v1/providers/custom/`, `/v1/providers/eval`, `/v1/providers/ingest`, `/v1/providers/outcome`, `/v1/providers/script`, `/v1/providers/test` |
| Polymath Packs | `/v1/packs`, `/v1/packs/` |
| Prompt router, steering & queue | `/api/adhoc`, `/api/adhoc/`, `/api/clarify`, `/api/orchestrator/chat`, `/api/prompt`, `/api/prompt/history`, `/api/prompt/steer`, `/api/prompt/trace`, `/v1/adhoc`, `/v1/adhoc/`, `/v1/clarify`, `/v1/prompt/history`, `/v1/prompt/steer`, `/v1/prompt/trace` |
| Schedules | `/api/fw-schedules`, `/api/fw-schedules/`, `/api/fw-schedules/preview`, `/api/schedules`, `/api/schedules/`, `/api/schedules/preview`, `/v1/schedules`, `/v1/schedules/`, `/v1/schedules/preview` |
| T3 bridge | `/api/t3/outputs`, `/api/t3/threads/`, `/v1/integrations/t3`, `/v1/integrations/t3/outputs`, `/v1/integrations/t3/quota-source`, `/v1/integrations/t3/threads`, `/v1/integrations/t3/threads/`, `/v1/t3/quota` |
| Threads & output | `/api/thread`, `/api/thread-output`, `/api/threads`, `/api/threads/`, `/v1/threads`, `/v1/threads/` |
| Wake delivery | `/v1/wake/delivery`, `/v1/wake/inbox`, `/v1/wake/poll`, `/v1/wake/status` |

Built-in harness adapters · `ClaudeCode`, `CodexCli`, `GeminiCli`, `Antigravity`, `Freehand`, `OpenCode`, `Pi`

Starter packs · `music`, `math`, `science`, `racing`, `video_games`

Source · [http/delegate_guards](../rust/crates/fw-daemon/src/http/delegate_guards.rs), [queued_run_order](../rust/crates/fw-daemon/src/queued_run_order.rs), [auto_router](../rust/crates/fw-daemon/src/auto_router.rs), [schedule_runner](../rust/crates/fw-daemon/src/schedule_runner.rs), [t3_integration](../rust/crates/fw-daemon/src/t3_integration.rs)

## Token Economics, Meters & Pacing

| Capability | API entry points |
| --- | --- |
| Colab pacing | `/api/colab/pacing`, `/v1/colab/pacing` |
| Colab runtime | `/v1/colab/clear-lock`, `/v1/colab/probe`, `/v1/colab/settings`, `/v1/colab/start`, `/v1/colab/status`, `/v1/colab/stop` |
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
| Retrieval & collections | `/api/rag/collections`, `/api/rag/contents`, `/api/rag/engine`, `/api/rag/policy`, `/api/rag/probe`, `/api/rag/rebuild`, `/v1/rag/collections`, `/v1/rag/contents`, `/v1/rag/document`, `/v1/rag/engine`, `/v1/rag/policy`, `/v1/rag/probe`, `/v1/rag/query`, `/v1/rag/rebuild`, `/v1/rag/telemetry` |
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
| Hooks, timers & scripts | `/api/custom-scripts`, `/api/custom-scripts/`, `/api/custom-scripts/config`, `/api/hooks/toggle`, `/v1/custom-scripts`, `/v1/custom-scripts/`, `/v1/custom-scripts/config`, `/v1/hook-timers`, `/v1/hook-timers/`, `/v1/scripts`, `/v1/scripts/`, `/v1/scripts/config` |
| Review process | `/v1/review-process`, `/v1/reviews`, `/v1/reviews/` |
| Verification gates & regression | `/api/regression/summary`, `/v1/regression/summary`, `/v1/verify` |

Source · [file_policy](../rust/crates/fw-daemon/src/file_policy.rs), [hook_timers](../rust/crates/fw-daemon/src/hook_timers.rs), [grants](../rust/crates/fw-daemon/src/grants.rs), [review_process](../rust/crates/fw-daemon/src/review_process.rs), [regression](../rust/crates/fw-daemon/src/regression.rs)

OSS and privacy gates · `test_oss_metadata`, `test_oss_privacy_guard`

### Test suites

| Suite | Files | Discovery |
| --- | --- | --- |
| Python | 60 | `tests/test_*.py` |
| Web & shell scripts | 66 | `tests/**/*.test.*` |
| Rust integration | 48 | `rust/crates/*/tests/*.rs` |
| Desktop | 155 | `desktop/src/**/*.test.*` |
| Mobile | 1 | `mobile/tests/*.test.*` |
| Android Java | 7 | `android/*/test/**/*Test.java` |
| Android JS | 1 | `android/*/test/*.test.js` |

Counts exclude inline Rust tests and nested integration helpers.

## Other API surfaces

| Capability | API entry points |
| --- | --- |
| approvals | `/v1/approvals` |
| cores | `/api/cores`, `/v1/cores` |
| glasses | `/v1/glasses/hud` |
| team | `/v1/team/invite`, `/v1/team/role`, `/v1/team/roster` |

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
| components/rag-directory | `RagDirectoryPanel`, `RagDirectoryRows` |
| components/rag-trace | `RagTraceCard` |
| components/rag-visualizer | `RagVisualizerPanel` |
| components/refill-hook | `RefillHookPanel` |
| components/rule-builder | `RuleBuilderPanel`, `RuleBuilderPreviews` |
| components/scheduled-tasks | `ImprovementLoops`, `ScheduleForm`, `ScheduledTasksPanel` |
| components/settings-shell | `WideSettingsShell` |
| components/tailscale-qr | `TailscalePairingCard`, `TailscaleQrCard` |
| components/theme-studio | `CompanionWidget`, `ThemeStudioPanel` |
| components/timeline | `AgentWorkSwimlanes`, `MaximizeUsageControl`, `PrioritizationMvpBoard`, `TimelinePanel` |
| components/token-economics | `TokenEconomicsCard` |
| components/visualizer | `MultiVisualizerDeck`, `VisualizerPanel` |
| panelWorkbench | `HostSummary`, `LiveFeed`, `PanelWorkbench` |

### Android APK & Mobile Expo shells

| Shell | Package or screens | Entry point |
| --- | --- | --- |
| Android APK | `cuw.companion` | `android/build_apk.py` |
| Android APK | `com.fleetwatch.app` | `android/fw-app/build_fw_apk.py` |
| Mobile Expo | `ConsoleScreen`, `FleetScreen`, `MonitorScreen`, `SettingsScreen` | `mobile/src/App.tsx` |

### `fleet-watch` commands

`version`, `status`, `pace`, `watch`, `providers`, `license`, `update`, `diagnostics`, `auth`, `doctor`, `hooks`, `harness`, `compact-output`

### `fw-mcp` tools by capability

| Capability | Tool names |
| --- | --- |
| Collab | `collab_fetch`, `collab_headers`, `collab_post`, `collab_read`, `collab_status`, `roster_status` |
| Delegate | `delegate_task`, `project_rules`, `task_cancel`, `task_list`, `task_status` |
| Device | `device_action`, `device_list`, `device_screenshot` |
| Lesson | `lesson_get`, `lesson_list`, `lesson_match`, `lesson_propose`, `lesson_search`, `lesson_status`, `lesson_verify` |
| Mcp Manager | `mcp_server_update` |
| Orchestrator | `orchestrator_capabilities` |
| Pace Status | `pace_status` |
| Pr | `ci_logs`, `ci_rerun`, `pr_list`, `pr_unwatch`, `pr_watch` |
| Preview | `preview_open`, `preview_screenshot`, `preview_status` |
| Queue Status | `queue_status` |
| Rag Document | `rag_document` |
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
