# Orbis Application Architecture Map

Generated from repository source. Edit `tools/generate_architecture_map.py` and regenerate.
See the [Feature Catalog](FEATURE_CATALOG.md) for capabilities and [Architecture](ARCHITECTURE.md) for design context.

## System Topology Diagram

```mermaid
flowchart TD
    Clients["Web UI / Android / Desktop Tauri"] --> Proxy["Local / Tailscale reverse proxy"]
    Proxy --> Daemon["fw-daemon · HTTP / IPC"]
    CLI["fleet-watch CLI"] --> Daemon
    MCP["fw-mcp · stdio"] --> Daemon
    Daemon --> Host["Web Host"]
    Daemon --> Router["Prompt Router"]
    Daemon --> Delegates["Delegates"]
    Daemon --> Schedules["Schedules"]
    Daemon --> RAG["RAG Engine"]
    Daemon --> Meters["Meters / Pacing"]
    Daemon --> Bridge["T3 Bridge · HTTP / WebSocket"]
    Schedules --> Router
    Delegates --> Router
    RAG --> Router
    Meters --> Router
    Router --> Providers["External / local providers · Claude / Codex / Gemini (AGY) / Qwen4 / Bonsai / Colab"]
    Bridge --> Providers
```

The proxy is optional. Local clients can connect directly. The CLI and MCP server also read local state.

## Rust Workspace Crates & Binaries

Paths are relative to each `rust/crates/<crate>/src/`. Module counts exclude main and lib roots.
Line counts include inline tests.

| Crate | Targets | Module files | Entry points and largest sources (lines) |
| --- | --- | --- | --- |
| fw-cli | `lib fw_cli`, `bin fleet-watch` | 22 | `lib.rs (1137)`, `main.rs (15)`, `doctor.rs (2047)`, `providers.rs (1184)`, `path_safety.rs (1003)` |
| fw-contract | `lib fw_contract` | 3 | `lib.rs (195)`, `work.rs (537)`, `settings.rs (227)`, `payload.rs (178)` |
| fw-core | `lib fw_core` | 60 | `lib.rs (56)`, `maximize_usage.rs (2906)`, `standalone_cutover.rs (2155)`, `rag_compact.rs (1933)` |
| fw-daemon | `lib fw_daemon`, `bin fw-daemon`, `bin fw-golden`, `bin fw-golden-worker` | 609 | `lib.rs (160)`, `main.rs (433)`, `web_host_routes.rs (10409)`, `http.rs (10378)`, `rag_sqlite.rs (2896)` |
| fw-hooks | `lib fw_hooks`, `bin fw-hook-shim` | 23 | `lib.rs (26)`, `main.rs (240)`, `team_gate.rs (2496)`, `handoff_snapshot.rs (2231)`, `core_compat/storage.rs (1585)` |
| fw-mcp | `lib fw_mcp`, `bin fw-mcp` | 50 | `lib.rs (46)`, `main.rs (273)`, `tools/team_gate.rs (1798)`, `tools/delegate_tools.rs (1506)`, `tools/usage_history.rs (1434)` |
| fw-meters | `lib fw_meters` | 19 | `lib.rs (36)`, `process.rs (811)`, `ledger.rs (767)`, `meter.rs (638)` |

## Daemon HTTP / WebSocket API Surface

Start at `fw-daemon/src/http.rs` for dispatch and `web_host_routes.rs` for web handlers.
The table includes referenced constants and literal paths. Trailing slashes mark prefixes for
dynamic resources. Core routes use the suffix parser in `cores.rs`.
Webhook URL redaction in `webhook_triggers.rs` recognizes /api/hooks/, /v1/hooks/.
These formats are listed separately from HTTP dispatch.
Check the handler for verbs, suffixes and access rules.
`GET /v1/events/stream` uses server-sent events (SSE). WebSocket references in the web host
concern upstream connections.

### Typed v1 payloads

The core request and response types live in `rust/crates/fw-contract/src/`. The OpenAPI 3.1
generator builds component schemas and operation references together with `schemars`.
Regenerate from the repository root in this order.

```sh
cargo run --locked --manifest-path rust/Cargo.toml -p fw-contract --example openapi
python -I -X utf8 tools/generate_v1_clients.py
```

The second command reads `docs/openapi.v1.json` and writes the web route table and both
clients’ `src/generated/v1-client.ts` and `src/generated/v1-contract.ts`. Use `V1Requests` and
`V1Responses` by operation name. Callers still validate incoming data at runtime.

| Family | Route literals |
| --- | --- |
| /api/(root) | `/api/thread`, `/api/thread-output` |
| /api/hooks | `/api/hooks/toggle` |
| /api/local-llm | `/api/local-llm/config`, `/api/local-llm/start`, `/api/local-llm/status`, `/api/local-llm/stop` |
| /v1/(root) | `/v1/adhoc`, `/v1/approvals`, `/v1/attachments`, `/v1/backlog`, `/v1/capabilities`, `/v1/clarify`, `/v1/context-policy`, `/v1/cores`, `/v1/custom-scripts`, `/v1/dashboard`, `/v1/delegates`, `/v1/devices`, `/v1/experiments`, `/v1/feature-requests`, `/v1/file-policy`, `/v1/grants`, `/v1/harnesses`, `/v1/health`, `/v1/hook-timers`, `/v1/license`, `/v1/live`, `/v1/mcp`, `/v1/memory-files`, `/v1/models`, `/v1/pacing`, `/v1/packs`, `/v1/projects`, `/v1/prompt`, `/v1/providers`, `/v1/prs`, `/v1/ready`, `/v1/review-process`, `/v1/reviews`, `/v1/schedules`, `/v1/skills`, `/v1/status`, `/v1/thread-output`, `/v1/threads`, `/v1/toggles`, `/v1/token-economics`, `/v1/transcribe`, `/v1/verify`, `/v1/worktrees` |
| /v1/adhoc | `/v1/adhoc/` |
| /v1/auth | `/v1/auth/login`, `/v1/auth/logout`, `/v1/auth/reset`, `/v1/auth/status` |
| /v1/auto | `/v1/auto/classify`, `/v1/auto/policy` |
| /v1/backlog | `/v1/backlog/`, `/v1/backlog/bookmarks`, `/v1/backlog/status-summary` |
| /v1/coach | `/v1/coach/lessons`, `/v1/coach/lessons/propose`, `/v1/coach/lessons/verify`, `/v1/coach/tick` |
| /v1/colab | `/v1/colab/clear-lock`, `/v1/colab/pacing`, `/v1/colab/probe`, `/v1/colab/settings`, `/v1/colab/start`, `/v1/colab/status`, `/v1/colab/stop` |
| /v1/cores | `/v1/cores/verify` |
| /v1/custom-scripts | `/v1/custom-scripts/`, `/v1/custom-scripts/config` |
| /v1/cutover | `/v1/cutover/readiness`, `/v1/cutover/safe-console-check` |
| /v1/dashboard | `/v1/dashboard/snapshot` |
| /v1/delegates | `/v1/delegates/` |
| /v1/delegation | `/v1/delegation/balance`, `/v1/delegation/balance/policy` |
| /v1/devices | `/v1/devices/` |
| /v1/diagnostics | `/v1/diagnostics/export` |
| /v1/dispatch | `/v1/dispatch/evaluate`, `/v1/dispatch/ledger` |
| /v1/events | `/v1/events/stream` |
| /v1/experiments | `/v1/experiments/`, `/v1/experiments/settings` |
| /v1/export | `/v1/export/configs-md`, `/v1/export/info` |
| /v1/feature-requests | `/v1/feature-requests/` |
| /v1/file-policy | `/v1/file-policy/check`, `/v1/file-policy/session` |
| /v1/fleet | `/v1/fleet/peers` |
| /v1/glasses | `/v1/glasses/hud` |
| /v1/harness | `/v1/harness/prompt` |
| /v1/hook-modules | `/v1/hook-modules/toggle` |
| /v1/hook-timers | `/v1/hook-timers/` |
| /v1/hooks | `/v1/hooks/config`, `/v1/hooks/custom` |
| /v1/import | `/v1/import/service` |
| /v1/integrations | `/v1/integrations/t3`, `/v1/integrations/t3/outputs`, `/v1/integrations/t3/quota-source`, `/v1/integrations/t3/threads`, `/v1/integrations/t3/threads/` |
| /v1/license | `/v1/license/import` |
| /v1/local-llm | `/v1/local-llm/config`, `/v1/local-llm/start`, `/v1/local-llm/status`, `/v1/local-llm/stop` |
| /v1/loops | `/v1/loops/catalog`, `/v1/loops/toggle` |
| /v1/mcp | `/v1/mcp/servers`, `/v1/mcp/servers/` |
| /v1/memory-files | `/v1/memory-files/` |
| /v1/models | `/v1/models/catalog`, `/v1/models/probe`, `/v1/models/refresh`, `/v1/models/registry`, `/v1/models/registry/`, `/v1/models/registry/probe` |
| /v1/packs | `/v1/packs/` |
| /v1/preview | `/v1/preview/html/validate`, `/v1/preview/open`, `/v1/preview/screenshot`, `/v1/preview/status` |
| /v1/projects | `/v1/projects/` |
| /v1/prompt | `/v1/prompt/history`, `/v1/prompt/steer`, `/v1/prompt/trace` |
| /v1/providers | `/v1/providers/auth`, `/v1/providers/capabilities`, `/v1/providers/codex-api`, `/v1/providers/custom`, `/v1/providers/custom/`, `/v1/providers/eval`, `/v1/providers/ingest`, `/v1/providers/outcome`, `/v1/providers/pacing-mode`, `/v1/providers/script`, `/v1/providers/test` |
| /v1/prs | `/v1/prs/`, `/v1/prs/watch`, `/v1/prs/watch/` |
| /v1/rag | `/v1/rag/collections`, `/v1/rag/contents`, `/v1/rag/document`, `/v1/rag/engine`, `/v1/rag/policy`, `/v1/rag/probe`, `/v1/rag/query`, `/v1/rag/rebuild`, `/v1/rag/sync`, `/v1/rag/sync/config`, `/v1/rag/telemetry`, `/v1/rag/threads/search` |
| /v1/regression | `/v1/regression/summary` |
| /v1/reviews | `/v1/reviews/` |
| /v1/schedules | `/v1/schedules/`, `/v1/schedules/preview` |
| /v1/secrets | `/v1/secrets/`, `/v1/secrets/pending`, `/v1/secrets/request` |
| /v1/standalone | `/v1/standalone/cutover` |
| /v1/tailscale | `/v1/tailscale/status` |
| /v1/team | `/v1/team/invite`, `/v1/team/role`, `/v1/team/roster` |
| /v1/telemetry | `/v1/telemetry/resources` |
| /v1/threads | `/v1/threads/` |
| /v1/updater | `/v1/updater/check`, `/v1/updater/remove`, `/v1/updater/restore`, `/v1/updater/status` |
| /v1/wake | `/v1/wake/delivery`, `/v1/wake/inbox`, `/v1/wake/poll`, `/v1/wake/status` |
| /v1/workspace | `/v1/workspace/file`, `/v1/workspace/git`, `/v1/workspace/tree` |
| /v1/worktrees | `/v1/worktrees/`, `/v1/worktrees/prune` |

## CLI & MCP Surface

| Binary | Under rust/crates | Commands or options |
| --- | --- | --- |
| fleet-watch | fw-cli/src/main.rs → lib.rs | `version`, `status`, `pace`, `watch`, `providers`, `license`, `update`, `diagnostics`, `auth`, `demo`, `doctor`, `hooks`, `harness`, `ops`, `compact-output` |
| fw-daemon | fw-daemon/src/main.rs | `--apply-update`, `--background-run`, `--bundle`, `--config`, `--demo`, `--install-dir`, `--install-service`, `--json`, `--no-task`, `--port`, `--recover-update`, `--reset-update-rollbacks`, `--run`, `--shared-state`, `--skill-dir`, `--staging`, `--start`, `--state-dir`, `--status`, `--stop`, `--version`, `--web-index` |
| fw-mcp | fw-mcp/src/main.rs | `--agent`, `--collab-file`, `--compact-default`, `--defer-tools`, `--help`, `--keep-delivery-receipts`, `--keep-empty-metadata`, `--max-line-bytes`, `--max-output-bytes`, `--max-tool-text-bytes`, `--omit-empty-metadata`, `--queue-file`, `--server-name`, `--skill-dir`, `--sources-config`, `--version` |

| Module under fw-mcp/src/tools | Tools (some configuration-dependent) |
| --- | --- |
| collab_tools.rs | `collab_fetch`, `collab_headers`, `collab_post`, `collab_read`, `collab_status`, `roster_status` |
| delegate_tools.rs | `delegate_task`, `project_rules`, `task_cancel`, `task_list`, `task_status` |
| device_tools.rs | `device_action`, `device_list`, `device_screenshot` |
| lesson_tools.rs | `lesson_get`, `lesson_list`, `lesson_match`, `lesson_propose`, `lesson_search`, `lesson_status`, `lesson_verify` |
| mcp_manager_tools.rs | `mcp_server_update` |
| orchestrator_tools.rs | `orchestrator_capabilities` |
| pace_status.rs | `pace_status` |
| pr_tools.rs | `ci_logs`, `ci_rerun`, `pr_list`, `pr_unwatch`, `pr_watch` |
| preview_tools.rs | `preview_open`, `preview_screenshot`, `preview_status` |
| queue_status.rs | `queue_status` |
| rag_document.rs | `rag_document` |
| rag_search.rs | `rag_search` |
| schedule_tools.rs | `schedule_delete`, `schedule_list`, `schedule_task` |
| secret_tools.rs | `request_secret` |
| team_gate.rs | `team_gate` |
| thread_tools.rs | `thread_interrupt`, `thread_launch`, `thread_list`, `thread_organize`, `thread_read`, `thread_send` |
| usage_history.rs | `usage_history` |
| usage_status.rs | `usage_status` |
| worktree_tools.rs | `worktree_create`, `worktree_list`, `worktree_remove` |

## Web UI Architecture

`web/index.html` uses one-based line numbers below. Search by ID after local edits.

Main tabs (first button) · `chats L15059`, `project L15060`, `constellation L15061`, `monitor L15070`, `fleet L15071`

### Dashboard assets in document order

`assets/pace_goal.js`, `assets/backlog_panel.js`, `assets/oss_onboarding.js`, `assets/schedule-compute.js`, `assets/model_catalog_panel.js`, `assets/review_process_ui.js`, `assets/fleet_graph.js`, `assets/fleet_visualizer.js`, `assets/notify_bubble_prefs.js`, `assets/model_sheet_catalog.js`, `assets/model_sheet_gestures.js`, `assets/model_sheet.js`, `assets/pinned_blocks.js`, `assets/clarify_flow.js`, `assets/project_overview.js`, `assets/project_create.js`, `assets/default_overview.js`, `assets/orbis_ux_fixes.js`, `assets/safe_attach_menu.js`, `assets/collapsible_bottom_nav.js`, `assets/webview_quick_wins.js`, `assets/orch_thinking_pipeline.js`, `assets/tools_mic_attach.js`, `assets/header_and_gestures_polish.js`, `assets/eight_item_polish.js`, `assets/t3_visuals_and_secrets.js`, `assets/ops_panels.js`, `assets/safety_hooks_panel.js`, `assets/chats_delegate_recovery.js`, `assets/monitor_visibility_gate.js`, `assets/settings_persistence_bridge.js`, `assets/customizability_router.js`, `assets/hooks_loops_controller.js`, `assets/runtime_badges.js`

### Named scripts

| Script ID | Inclusive lines | Direct window assignments |
| --- | --- | --- |
| fwNetwork | 22–158 | `__fwSessionAutoRefreshInstalled` |
| fwVisibleTimers | 160–206 | — |
| fwPressHold | 214–301 | `__fwCreatePressHold` |
| fwScaleBoot | 14755–14804 | — |
| providerHelpScript | 14981–15023 | — |
| chatContextScript | 15229–15271 | — |
| paceGoalScript | 20970–20970 | — |
| fwAiRoutingScript | 20971–21384 | `__fwAiRoutingNotify` |
| fwReviewProcessScript | 21416–21416 | — |
| fwW4ControlsSuite | 44121–45527 | — |
| fwTokenEconChartsScript | 45596–46110 | — |
| fwUxW2Script | 46111–47973 | `__fwResetSection`, `__fwResetSectionKeys` |
| fwUx5Script | 47974–48576 | — |
| fwUxW3Script | 48683–48683 | — |
| fwUxW4Script | 48686–50100 | `__fwW4` |
| fwRagVisualScript | 50737–51928 | `__fwLastLiveRag` |
| fwW5Script | 51929–54190 | `__fw5PulseOn` |
| fwNotifyBubblePrefs | 54192–54192 | — |
| fwProjectsOverhaulScript | 54194–55901 | `__fwHasOpenOverlay`, `__fwPullToRefreshInstalled` |
| fwUxPolishWaveScript | 55904–56334 | `__fwExtractVisualSpec`, `__fwIsSafeMediaUrl`, `__fwIsValidThreadLinkId`, `__fwLoadSandboxedVisual`, `__fwSyncGuideDismissState` |
| fwSubThreadStatus | 56379–56457 | — |
| fwThreadInspectorScript | 56458–58789 | `__fwAdhocFetchEpoch`, `__fwAllAdhocThreads`, `__fwAllDelegates`, `__fwColabRuntime`, `__fwFetchSubs`, `__fwHandleMenuBack`, `__fwLastCoachLoop`, `__fwOpenSubagentInspector`, `__fwOrchSubagents`, `__fwProviderCardHold`, `__fwSetOrchThreadsMinimized` |
| fwImportExportScript | 58925–59531 | — |
| fwTourScript | 59611–60595 | — |
| fwScaleControls | 60596–60679 | — |
| fwModelSheetScript | 60801–60801 | `__fwExplicitComposerTarget`, `__fwRefreshModelSheet` |
| fwVizGuideAndPmFlowScript | 60806–61295 | — |
| fwPinnedBlocksScript | 61298–61298 | — |
| fwMainChatT3DrawersScript | 61301–61745 | `__fwLoadRightFiles`, `__fwLoadRightGit` |
| fwClarifyFlowScript | 61748–61748 | — |
| fwProjectCreateScript | 61776–61776 | `__fwPromptRouting` |
| fwDefaultOverviewSpecScript | 61852–61852 | — |
| fwOrbisUxFixesScript | 61970–61970 | — |
| fwSafeAttachMenuScript | 62169–62169 | — |
| fwModeTailoredComposerScript | 62170–62246 | — |
| fwT3MarkdownRendererScript | 62249–62403 | — |
| fwSteerQueueScript | 62405–62872 | `__fwSteerQueue`, `__fwSteerQueueMode`, `__fwSteerQueuePref` |
| mainConsoleRouteScript | 62902–62978 | `__fwMainConsoleRoute` |
| sideChatScript | 62980–63136 | `__fwSideChat` |
| fwFleetMeshScript | 63141–63772 | — |
| fwWebviewQuickWinsScript | 68559–68559 | `__fwSetDesktopSidebarCollapsed` |
| fwOrchThinkingPipelineScript | 68564–68564 | `__fwRefreshOrchPipeline`, `__fwSyncFloatingAgentPill` |
| fwServerOrigins | 68595–68615 | — |
| fwWaveDEControlsScript | 68616–69112 | — |
| fwWaveABCLogoScript | 69194–72444 | `__fwRefreshVectorCatalog` |
| fwCustomConfigScript | 72484–73373 | `__fwOpenCustomConfigModal`, `__fwRenderCustomConfigs` |
| fwAutoModePr4UiScript | 73455–73905 | `__fwAutoModePr4Wired` |
| fwUiPolishPass2Script | 74940–75017 | `__fwUiPolishPass2Wired` |
| fwOrbisTraceOrbitScript | 75020–78526 | — |
| fwPass3OrbitTimelineScript | 78529–79830 | `__fwFlushOfflinePrompts`, `__fwIsConnectionOffline`, `__fwPass3OrbitTimelineWired`, `__fwPendingOfflinePrompts`, `__fwQueueOfflinePrompt`, `__fwTailscaleOffline` |
| fwPass4PhonePolishScript | 79832–79940 | — |
| fwFinalBootRevealScript | 79941–79965 | — |
| fwToolsMicAttach20261210Script | 80109–80109 | `__fwSaveBacklogOn` |
| fwMessageBubbles | 80269–80403 | `__fwMessageBubblePoll` |
| pqTlsSettings | 80404–80444 | — |
| fwPhoneSettings20261210 | 80445–80562 | — |
| fwDesktopDrawersResizerScript | 80621–80790 | `__fwResetDrawerWidths` |
| fwPolishBatch10Items20261210Script | 80793–80859 | `__fwSyncScrollBottomBtn` |
| fwHeaderAndGesturesPolish20261210Script | 80862–80862 | — |
| fwFourItemMicropass20261210Script | 80971–81037 | — |
| fwOrbisKpiCompactObserver20261210 | 81040–81060 | — |
| fwEightItemPolish20261210Script | 81063–81063 | `__fwSyncCompactChatsBubble` |
| studioWallpaperControls | 81295–81319 | — |
| fwLiveWallpaper20261210Script | 81320–82065 | — |
| fwAutoReloadWatcher | 82066–82137 | — |
| fwT3VisualsAndSecretsScript | 82138–82138 | `__fwPollPendingSecrets` |
| orchReplyDisclosure | 82183–82296 | — |
| userCoreEditor | 82297–82422 | — |
| environmentProfiles | 82651–82770 | — |
| fwSettingsSearchScript | 82772–82802 | — |
| fwParallelLanesScript | 82804–82929 | — |

### Settings groups

| Label | First line |
| --- | --- |
| Reply defaults | 17844 |
| App & Connection | 17865 |
| Experience Presets | 17925 |
| Overview Blocks | 18014 |
| Subscription Optimization | 18024 |
| File Visibility & Access | 18051 |
| Quick Jump & Live Commands | 18076 |
| Phone Settings | 18090 |
| T3 Code | 18155 |
| Interface Style | 18164 |
| Font Size | 18187 |
| Menu Size | 18202 |
| Theme studio | 18216 |
| Theme Presets | 18242 |
| Vibe a Theme | 18285 |
| Backgrounds & Local Wallpaper | 18314 |
| Live Background & Wallpaper | 18348 |
| Custom Color Pickers | 18392 |
| Saved Themes | 18411 |
| Built-in SVG Avatars (Zero External URLs) | 18432 |
| Universal Providers (+ Add Any Provider) | 18465 |
| Providers & Models | 18562 |
| Custom Harnesses | 18574 |
| Polymath Packs | 18601 |
| FW Review Process | 18618 |
| Provider & Compute Blocks | 18640 |
| Main Console | 18810 |
| Default Text-Gen / Local Model | 18833 |
| Orbis Display & Nodes | 18858 |
| Orbis Ring Order | 18888 |
| User Cores | 18949 |
| Install / Connect Your Own Core | 18968 |
| RAG Engine Type | 19010 |
| Improvement & 24/7 Autopilot Loops | 19034 |
| Safety & Hooks | 19055 |
| Hook Timers & Custom Scripts | 19131 |
| Live Subsystem JSON Inspector | 19168 |
| Pro Operator Envelope | 19187 |
| Auto Task Delegation | 19351 |
| Customizability Prompt | 19388 |
| Diagnostics & Reset | 19405 |
| Guide & Help | 19422 |
| License & Build | 19440 |
| Model + Effort Routing | 21241 |
| Engine Limits & Refill | 47804 |
| Pro Routing Rules | 47828 |
| Quick Connect | 48372 |
| Per-Provider Granularity | 48377 |
| Import & Export | 59508 |
| Reset Layout (Per Page) | 68024 |
| Drawer Swipes | 68163 |
| Auto Mode Policy & Routing Matrix | 73581 |

### Global contracts

Direct assignments across all scripts, including anonymous blocks. Prefix each with `window.`.

`__fw5PulseOn`, `__fwActiveChatThreadId`, `__fwActivePromptId`, `__fwAdhocFetchEpoch`, `__fwAdoptWorkingTurn`, `__fwAiRoutingNotify`, `__fwAllAdhocThreads`, `__fwAllDelegates`

`__fwAllThreads`, `__fwApplySuggestPromptsState`, `__fwAutoModePr4Wired`, `__fwBindColabControls`, `__fwBootFailSafeTimer`, `__fwBootPrefs`, `__fwBootTab`, `__fwCapturePollUiState`

`__fwCloseLeftDrawer`, `__fwCloseRightDrawer`, `__fwColabActionBusy`, `__fwColabClearLockAction`, `__fwColabControlsInit`, `__fwColabPacingAt`, `__fwColabPacingCache`, `__fwColabPacingFetching`

`__fwColabRuntime`, `__fwColabSelectedTier`, `__fwColabStartAction`, `__fwColabStatusAt`, `__fwColabStatusFetching`, `__fwColabStatusGen`, `__fwColabStatusPromise`, `__fwColabStopAction`

`__fwColabTierUserPicked`, `__fwColabWatchEveryMs`, `__fwColabWatchMaxMs`, `__fwColabWatchTimer`, `__fwColabWatchToken`, `__fwCompactThreadLabel`, `__fwCreatePressHold`, `__fwCurrentT3`

`__fwDrawerScheduledSort`, `__fwEngCopyDelegated`, `__fwEnsureConversationThread`, `__fwExplicitComposerTarget`, `__fwExtractVisualSpec`, `__fwFetchSubs`, `__fwFinishBoot`, `__fwFinishedThreads`

`__fwFlushOfflinePrompts`, `__fwFormatColabErr`, `__fwHandleMenuBack`, `__fwHandleNlModelRoute`, `__fwHasComposerAttachments`, `__fwHasOpenOverlay`, `__fwHooksLoopsController`, `__fwIsConnectionOffline`

`__fwIsSafeMediaUrl`, `__fwIsSlowConnection`, `__fwIsSuggestPromptsOn`, `__fwIsValidThreadLinkId`, `__fwLastCoachLoop`, `__fwLastLiveRag`, `__fwLastOrchStatus`, `__fwLastPromptText`

`__fwLastUserInteractionMs`, `__fwLivePollEpoch`, `__fwLivePollEpochBound`, `__fwLiveSnapshot`, `__fwLoadChatThread`, `__fwLoadRightFiles`, `__fwLoadRightGit`, `__fwLoadSandboxedVisual`

`__fwMainConsoleRoute`, `__fwMarkLiveHeartbeat`, `__fwMessageBubblePoll`, `__fwOpenCustomConfigModal`, `__fwOpenLeftDrawer`, `__fwOpenRightDrawer`, `__fwOpenSidebarWorkersTab`, `__fwOpenSubagentInspector`

`__fwOrbDragging`, `__fwOrbit`, `__fwOrbitLastTraceKind`, `__fwOrbitTraceTs`, `__fwOrchAddEntry`, `__fwOrchDispatchPrompt`, `__fwOrchIsRunning`, `__fwOrchIsRunningHere`

`__fwOrchPromptActive`, `__fwOrchRunningThreadId`, `__fwOrchSteer`, `__fwOrchSubagents`, `__fwParseNlModelRoute`, `__fwPass3OrbitTimelineWired`, `__fwPendingOfflinePrompts`, `__fwPollInteractionGraceMs`

`__fwPollPendingSecrets`, `__fwPromptRouting`, `__fwProviderCardHold`, `__fwPullToRefreshInstalled`, `__fwQueueOfflinePrompt`, `__fwRecordFinishedThread`, `__fwRecordLocalThreadMessage`, `__fwRefreshChatThreadsList`

`__fwRefreshColabStatus`, `__fwRefreshFallbackCatalog`, `__fwRefreshModelSheet`, `__fwRefreshOrchPipeline`, `__fwRefreshSideChats`, `__fwRefreshSidebarWorkers`, `__fwRefreshSubsConsole`, `__fwRefreshVectorCatalog`

`__fwRegisterAdhocThread`, `__fwReloadModelCatalog`, `__fwRenderColabControlsHtml`, `__fwRenderCustomConfigs`, `__fwReplyT3`, `__fwResetDrawerWidths`, `__fwResetSection`, `__fwResetSectionKeys`

`__fwRestorePollUiState`, `__fwRestoringPollUiState`, `__fwSafetyHooksPanel`, `__fwSaveBacklogOn`, `__fwSavedMainConsoleHtml`, `__fwSelectRightDrawerTab`, `__fwSessionAutoRefreshInstalled`, `__fwSetComposerTarget`

`__fwSetDesktopSidebarCollapsed`, `__fwSetOrchThreadsMinimized`, `__fwShowOlderEphemeralThreads`, `__fwSideChat`, `__fwSteerQueue`, `__fwSteerQueueMode`, `__fwSteerQueuePref`, `__fwStopColabWatch`

`__fwSuppressToggleUntilMs`, `__fwSwipeAxisLock`, `__fwSyncAdhocThreads`, `__fwSyncCompactChatsBubble`, `__fwSyncComposerButtons`, `__fwSyncFloatingAgentPill`, `__fwSyncGuideDismissState`, `__fwSyncOrchTargetFromComposer`

`__fwSyncScrollBottomBtn`, `__fwT3Agents`, `__fwTailscaleOffline`, `__fwThreadClearEpoch`, `__fwToggleRightDrawer`, `__fwUiPolishPass2Wired`, `__fwW4`, `__fwWatchColabStart`

`__fwWorkingTurns`

## Desktop (Tauri) & Android/Mobile Shells

- Desktop starts at `desktop/src/main.tsx` → `App.tsx`. Top-level directories include `__tests__`, `components`, `generated`, `panelWorkbench`, `styles`, `timeline`.
- Native entry at `desktop/src-tauri/src/main.rs`. Follow `lib.rs` and `daemon_client.rs` for daemon calls.
- Android APK build entrypoints include `android/build_apk.py`, `android/fw-app/build_fw_apk.py`. Each shell has its own AndroidManifest.xml.
- Mobile starts at `mobile/index.ts` → `mobile/src/App.tsx`. Build profiles live in `mobile/eas.json`.

## RAG & Storage Architecture

| Relative state location | Responsibility |
| --- | --- |
| `config.json` | The daemon_rag_sync section controls the opt-in incremental ticker. |
| `daemon/local-api.json` | Local connection discovery. Keep its contents private. |
| `index/symbols.sqlite3` | Registered roots, files, symbols and FTS5 search. |
| `index/docs.sqlite3` | Document chunks and lexical lookup. |

1. `rag_indexer.rs` scans registered roots. `rag_indexer/purge.rs` removes withdrawn documents and unused managed vectors. Check `GET /v1/rag/sync` for progress and skipped ticks.
2. `rag_sqlite.rs` reads the SQLite indexes. Keep WAL and shared-memory sidecars with a live database.
3. `rag_vector_provider.rs` handles vector retrieval. A local loopback embedder supplies query vectors for compact int8 shard search.
4. `dynamic_rag.rs` combines ranked candidates with reciprocal rank fusion (RRF) in hybrid mode. `fw-core/src/rag_compact.rs` defines the compact format.

## Test Suites & CI Verification Gates

| Scope | Discovery or command |
| --- | --- |
| Rust workspace | `cargo test --manifest-path rust/Cargo.toml --workspace --locked` |
| Web | 69 files matching `tests/*.test.cjs` and `tests/*.test.mjs` |
| Live daemon E2E | `tests/test_live_daemon_regression.py` starts a built `fw-daemon` on a loopback port with a temporary state directory and checks the HTTP and dashboard contract |
| Desktop | 161 files matching `desktop/src/**/*.test.*` |
| OSS metadata and privacy | 2 files matching `tests/test_oss_*.py` |
| CORE | `python -I -B -X utf8 tools/verify.py --suite core` on the proposed commit |

See `.github/workflows/ci.yml` for the PR matrix. Focused map checks cover only this reference.

## How Continuous Updates Work

Run from the repository root after changing a mapped surface.

```sh
python -I -B -X utf8 tools/generate_architecture_map.py
python -I -B -X utf8 tools/generate_architecture_map.py --check
```

Commit the refreshed document with the source change. The Python test suite checks drift.
Both check modes compare exact bytes because the map has no timestamp or commit ID.
For a daily scheduler, run the generator with `--out <registered-root>/docs/ARCHITECTURE_MAP.md`
and check that path with `--check --out`. The next enabled RAG sync picks up changed Markdown.
