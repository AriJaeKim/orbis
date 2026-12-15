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
| fw-cli | `lib fw_cli`, `bin fleet-watch` | 18 | `lib.rs (1099)`, `main.rs (15)`, `doctor.rs (2061)`, `providers.rs (1184)`, `path_safety.rs (1003)` |
| fw-contract | `lib fw_contract` | 0 | `lib.rs (164)` |
| fw-core | `lib fw_core` | 60 | `lib.rs (56)`, `maximize_usage.rs (2906)`, `standalone_cutover.rs (2155)`, `rag_compact.rs (1933)` |
| fw-daemon | `lib fw_daemon`, `bin fw-daemon`, `bin fw-golden`, `bin fw-golden-worker` | 550 | `lib.rs (156)`, `main.rs (402)`, `http.rs (13459)`, `web_host_routes.rs (13094)`, `rag_sqlite.rs (2896)` |
| fw-hooks | `lib fw_hooks`, `bin fw-hook-shim` | 22 | `lib.rs (26)`, `main.rs (240)`, `team_gate.rs (2496)`, `handoff_snapshot.rs (2231)`, `core_compat/storage.rs (1585)` |
| fw-mcp | `lib fw_mcp`, `bin fw-mcp` | 50 | `lib.rs (46)`, `main.rs (273)`, `tools/team_gate.rs (1798)`, `tools/delegate_tools.rs (1451)`, `tools/usage_history.rs (1434)` |
| fw-meters | `lib fw_meters` | 18 | `lib.rs (36)`, `process.rs (811)`, `ledger.rs (684)`, `meter.rs (638)` |

## Daemon HTTP / WebSocket API Surface

Start at `fw-daemon/src/http.rs` for dispatch and `web_host_routes.rs` for web handlers.
The table includes referenced constants and literal paths. Trailing slashes mark prefixes for
dynamic resources. Core routes use the suffix parser in `cores.rs`.
Webhook URL redaction in `webhook_triggers.rs` recognizes /api/hooks/, /v1/hooks/.
These formats are listed separately from HTTP dispatch.
Check the handler for verbs, suffixes and access rules.
`GET /v1/events/stream` uses server-sent events (SSE). WebSocket references in the web host
concern upstream connections.

| Family | Route literals |
| --- | --- |
| /api/(root) | `/api/adhoc`, `/api/attachments`, `/api/backlog`, `/api/clarify`, `/api/cores`, `/api/custom-scripts`, `/api/feature-requests`, `/api/file-policy`, `/api/fw-schedules`, `/api/harnesses`, `/api/live`, `/api/memory-files`, `/api/models`, `/api/projects`, `/api/prompt`, `/api/schedules`, `/api/status`, `/api/thread`, `/api/thread-output`, `/api/threads`, `/api/toggles`, `/api/transcribe` |
| /api/adhoc | `/api/adhoc/` |
| /api/auto | `/api/auto/classify`, `/api/auto/policy` |
| /api/coach | `/api/coach/tick` |
| /api/colab | `/api/colab/pacing` |
| /api/custom-scripts | `/api/custom-scripts/`, `/api/custom-scripts/config` |
| /api/export | `/api/export/configs-md`, `/api/export/info` |
| /api/feature-requests | `/api/feature-requests/` |
| /api/file-policy | `/api/file-policy/check` |
| /api/fleet | `/api/fleet/peers` |
| /api/fw-schedules | `/api/fw-schedules/`, `/api/fw-schedules/preview` |
| /api/hooks | `/api/hooks/toggle` |
| /api/import | `/api/import/service` |
| /api/local-llm | `/api/local-llm/config`, `/api/local-llm/start`, `/api/local-llm/status`, `/api/local-llm/stop` |
| /api/loops | `/api/loops/catalog`, `/api/loops/toggle` |
| /api/memory-files | `/api/memory-files/` |
| /api/models | `/api/models/refresh` |
| /api/orchestrator | `/api/orchestrator/chat` |
| /api/projects | `/api/projects/` |
| /api/prompt | `/api/prompt/history`, `/api/prompt/steer`, `/api/prompt/trace` |
| /api/providers | `/api/providers/auth`, `/api/providers/capabilities`, `/api/providers/codex-api`, `/api/providers/eval`, `/api/providers/outcome`, `/api/providers/script`, `/api/providers/test` |
| /api/rag | `/api/rag/collections`, `/api/rag/contents`, `/api/rag/engine`, `/api/rag/policy`, `/api/rag/probe`, `/api/rag/rebuild`, `/api/rag/sync`, `/api/rag/sync/config`, `/api/rag/threads/search` |
| /api/regression | `/api/regression/summary` |
| /api/schedules | `/api/schedules/`, `/api/schedules/preview` |
| /api/standalone | `/api/standalone/cutover` |
| /api/t3 | `/api/t3/outputs`, `/api/t3/threads/` |
| /api/tailscale | `/api/tailscale/status` |
| /api/threads | `/api/threads/` |
| /api/workspace | `/api/workspace/file`, `/api/workspace/git`, `/api/workspace/tree` |
| /v1/(root) | `/v1/adhoc`, `/v1/approvals`, `/v1/attachments`, `/v1/backlog`, `/v1/capabilities`, `/v1/clarify`, `/v1/context-policy`, `/v1/cores`, `/v1/custom-scripts`, `/v1/dashboard`, `/v1/delegates`, `/v1/devices`, `/v1/experiments`, `/v1/feature-requests`, `/v1/file-policy`, `/v1/grants`, `/v1/harnesses`, `/v1/health`, `/v1/hook-timers`, `/v1/license`, `/v1/live`, `/v1/mcp`, `/v1/memory-files`, `/v1/models`, `/v1/pacing`, `/v1/packs`, `/v1/projects`, `/v1/providers`, `/v1/prs`, `/v1/ready`, `/v1/review-process`, `/v1/reviews`, `/v1/schedules`, `/v1/scripts`, `/v1/status`, `/v1/threads`, `/v1/toggles`, `/v1/token-economics`, `/v1/transcribe`, `/v1/verify`, `/v1/worktrees` |
| /v1/adhoc | `/v1/adhoc/` |
| /v1/auth | `/v1/auth/login`, `/v1/auth/logout`, `/v1/auth/reset`, `/v1/auth/status` |
| /v1/auto | `/v1/auto/classify`, `/v1/auto/policy` |
| /v1/backlog | `/v1/backlog/`, `/v1/backlog/bookmarks`, `/v1/backlog/status-summary` |
| /v1/coach | `/v1/coach/lessons`, `/v1/coach/lessons/propose`, `/v1/coach/lessons/verify`, `/v1/coach/tick` |
| /v1/colab | `/v1/colab/clear-lock`, `/v1/colab/pacing`, `/v1/colab/probe`, `/v1/colab/settings`, `/v1/colab/start`, `/v1/colab/status`, `/v1/colab/stop` |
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
| /v1/hook-timers | `/v1/hook-timers/` |
| /v1/import | `/v1/import/service` |
| /v1/integrations | `/v1/integrations/t3`, `/v1/integrations/t3/outputs`, `/v1/integrations/t3/quota-source`, `/v1/integrations/t3/threads`, `/v1/integrations/t3/threads/` |
| /v1/license | `/v1/license/import` |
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
| /v1/scripts | `/v1/scripts/`, `/v1/scripts/config` |
| /v1/secrets | `/v1/secrets/`, `/v1/secrets/pending`, `/v1/secrets/request` |
| /v1/standalone | `/v1/standalone/cutover` |
| /v1/t3 | `/v1/t3/quota` |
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
| fleet-watch | fw-cli/src/main.rs → lib.rs | `version`, `status`, `pace`, `watch`, `providers`, `license`, `update`, `diagnostics`, `auth`, `doctor`, `hooks`, `harness`, `compact-output` |
| fw-daemon | fw-daemon/src/main.rs | `--apply-update`, `--background-run`, `--bundle`, `--config`, `--install-dir`, `--install-service`, `--json`, `--no-task`, `--port`, `--recover-update`, `--reset-update-rollbacks`, `--run`, `--shared-state`, `--skill-dir`, `--staging`, `--start`, `--state-dir`, `--status`, `--stop`, `--version`, `--web-index` |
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

Main tabs (first button) · `chats L15032`, `project L15033`, `constellation L15034`, `monitor L15043`, `fleet L15044`

### Named scripts

| Script ID | Inclusive lines | Direct window assignments |
| --- | --- | --- |
| fwNetwork | 19–131 | `__fwSessionAutoRefreshInstalled` |
| fwVisibleTimers | 133–179 | — |
| fwPressHold | 187–274 | `__fwCreatePressHold` |
| fwScaleBoot | 14728–14777 | — |
| providerHelpScript | 14954–14996 | — |
| chatContextScript | 15202–15244 | — |
| paceGoalScript | 20959–21156 | — |
| fwAiRoutingScript | 21157–21570 | `__fwAiRoutingNotify` |
| fwReviewProcessScript | 21601–21601 | — |
| fwW4ControlsSuite | 44253–45659 | — |
| fwTokenEconChartsScript | 45728–46242 | — |
| fwUxW2Script | 46243–48058 | `__fwResetSection`, `__fwResetSectionKeys` |
| fwUx5Script | 48059–48634 | — |
| fwUxW3Script | 48740–49483 | — |
| fwUxW4Script | 49486–50900 | `__fwW4` |
| fwRagVisualScript | 51537–52728 | `__fwLastLiveRag` |
| fwW5Script | 52729–54990 | `__fw5PulseOn` |
| fwNotifyBubblePrefs | 54992–55175 | — |
| fwProjectsOverhaulScript | 55177–56884 | `__fwHasOpenOverlay`, `__fwPullToRefreshInstalled` |
| fwUxPolishWaveScript | 56887–57317 | `__fwExtractVisualSpec`, `__fwIsSafeMediaUrl`, `__fwIsValidThreadLinkId`, `__fwLoadSandboxedVisual`, `__fwSyncGuideDismissState` |
| fwSubThreadStatus | 57362–57440 | — |
| fwThreadInspectorScript | 57441–59762 | `__fwAdhocFetchEpoch`, `__fwAllAdhocThreads`, `__fwAllDelegates`, `__fwColabRuntime`, `__fwFetchSubs`, `__fwHandleMenuBack`, `__fwLastCoachLoop`, `__fwOpenSubagentInspector`, `__fwOrchSubagents`, `__fwProviderCardHold`, `__fwSetOrchThreadsMinimized` |
| fwImportExportScript | 59898–60504 | — |
| fwTourScript | 60584–61568 | — |
| fwScaleControls | 61569–61652 | — |
| fwModelSheetScript | 62158–63032 | `__fwExplicitComposerTarget`, `__fwRefreshModelSheet` |
| fwVizGuideAndPmFlowScript | 63037–63526 | — |
| fwPinnedBlocksScript | 63529–63755 | — |
| fwMainChatT3DrawersScript | 63758–64202 | `__fwLoadRightFiles`, `__fwLoadRightGit` |
| fwClarifyFlowScript | 64205–64528 | — |
| fwProjectCreateScript | 64555–65242 | `__fwPromptRouting` |
| fwDefaultOverviewSpecScript | 65318–65508 | — |
| fwOrbisUxFixesScript | 65626–65882 | — |
| fwSafeAttachMenuScript | 66081–66264 | — |
| fwModeTailoredComposerScript | 66265–66341 | — |
| fwT3MarkdownRendererScript | 66344–66498 | — |
| fwSteerQueueScript | 66500–66959 | `__fwSteerQueue`, `__fwSteerQueueMode`, `__fwSteerQueuePref` |
| mainConsoleRouteScript | 66989–67065 | `__fwMainConsoleRoute` |
| sideChatScript | 67067–67223 | `__fwSideChat` |
| fwFleetMeshScript | 67228–67859 | — |
| fwWebviewQuickWinsScript | 73978–74168 | `__fwSetDesktopSidebarCollapsed` |
| fwOrchThinkingPipelineScript | 74841–75278 | `__fwRefreshOrchPipeline`, `__fwSyncFloatingAgentPill` |
| fwServerOrigins | 75309–75329 | — |
| fwWaveDEControlsScript | 75330–75833 | — |
| fwWaveABCLogoScript | 76629–79876 | `__fwRefreshVectorCatalog` |
| fwCustomConfigScript | 79916–80710 | `__fwOpenCustomConfigModal`, `__fwRenderCustomConfigs` |
| fwAutoModePr4UiScript | 81435–81862 | `__fwAutoModePr4Wired` |
| fwUiPolishPass2Script | 82897–82974 | `__fwUiPolishPass2Wired` |
| fwOrbisTraceOrbitScript | 82977–86483 | — |
| fwPass3OrbitTimelineScript | 86486–87787 | `__fwFlushOfflinePrompts`, `__fwIsConnectionOffline`, `__fwPass3OrbitTimelineWired`, `__fwPendingOfflinePrompts`, `__fwQueueOfflinePrompt`, `__fwTailscaleOffline` |
| fwPass4PhonePolishScript | 88052–88160 | — |
| fwFinalBootRevealScript | 88161–88185 | — |
| fwToolsMicAttach20261210Script | 88329–88704 | `__fwSaveBacklogOn` |
| fwMessageBubbles | 88864–88998 | `__fwMessageBubblePoll` |
| pqTlsSettings | 88999–89039 | — |
| fwPhoneSettings20261210 | 89040–89157 | — |
| fwDesktopDrawersResizerScript | 89924–90093 | `__fwResetDrawerWidths` |
| fwPolishBatch10Items20261210Script | 90096–90162 | `__fwSyncScrollBottomBtn` |
| fwHeaderAndGesturesPolish20261210Script | 90165–90381 | — |
| fwFourItemMicropass20261210Script | 90490–90556 | — |
| fwOrbisKpiCompactObserver20261210 | 90559–90579 | — |
| fwEightItemPolish20261210Script | 90582–90953 | `__fwSyncCompactChatsBubble` |
| studioWallpaperControls | 91185–91209 | — |
| fwLiveWallpaper20261210Script | 91210–91955 | — |
| fwAutoReloadWatcher | 91956–92027 | — |
| fwT3VisualsAndSecretsScript | 92028–92278 | `__fwPollPendingSecrets` |
| orchReplyDisclosure | 92883–92996 | — |
| userCoreEditor | 92997–93122 | — |
| environmentProfiles | 93351–93470 | — |
| fwSettingsSearchScript | 93472–93502 | — |
| fwParallelLanesScript | 93504–93629 | — |

### Settings groups

| Label | First line |
| --- | --- |
| Reply defaults | 17802 |
| App & Connection | 17823 |
| Experience Presets | 17883 |
| Overview Blocks | 17972 |
| Subscription Optimization | 17982 |
| File Visibility & Access | 18009 |
| Quick Jump & Live Commands | 18034 |
| Phone Settings | 18048 |
| T3 Code | 18113 |
| Interface Style | 18122 |
| Font Size | 18145 |
| Menu Size | 18160 |
| Theme studio | 18174 |
| Theme Presets | 18200 |
| Vibe a Theme | 18243 |
| Backgrounds & Local Wallpaper | 18272 |
| Live Background & Wallpaper | 18306 |
| Custom Color Pickers | 18350 |
| Saved Themes | 18369 |
| Built-in SVG Avatars (Zero External URLs) | 18390 |
| Universal Providers (+ Add Any Provider) | 18423 |
| Providers & Models | 18520 |
| Custom Harnesses | 18526 |
| Polymath Packs | 18553 |
| FW Review Process | 18570 |
| Provider & Compute Blocks | 18602 |
| Main Console | 18772 |
| Default Text-Gen / Local Model | 18795 |
| Orbis Display & Nodes | 18820 |
| Orbis Ring Order | 18850 |
| User Cores | 18911 |
| Install / Connect Your Own Core | 18930 |
| RAG Engine Type | 18972 |
| Improvement & 24/7 Autopilot Loops | 18994 |
| Safety & Hooks | 19015 |
| Hook Timers & Custom Scripts | 19091 |
| Live Subsystem JSON Inspector | 19128 |
| Pro Operator Envelope | 19147 |
| Auto Task Delegation | 19311 |
| Customizability Prompt | 19348 |
| Diagnostics & Reset | 19365 |
| Guide & Help | 19382 |
| License & Build | 19400 |
| Experience Level | 19436 |
| Model + Effort Routing | 21427 |
| Engine Limits & Refill | 47900 |
| Pro Routing Rules | 47915 |
| Quick Connect | 48444 |
| Per-Provider Granularity | 48449 |
| Import & Export | 60481 |
| Reset Layout (Per Page) | 73081 |
| Drawer Swipes | 73220 |
| Auto Mode Policy & Routing Matrix | 81541 |

### Global contracts

Direct assignments across all scripts, including anonymous blocks. Prefix each with `window.`.

`__fw5PulseOn`, `__fwActiveChatThreadId`, `__fwActivePromptId`, `__fwAdhocFetchEpoch`, `__fwAdoptWorkingTurn`, `__fwAiRoutingNotify`, `__fwAllAdhocThreads`, `__fwAllDelegates`

`__fwAllThreads`, `__fwApplySuggestPromptsState`, `__fwAutoModePr4Wired`, `__fwBindColabControls`, `__fwBootFailSafeTimer`, `__fwBootPrefs`, `__fwBootTab`, `__fwCapturePollUiState`

`__fwCloseLeftDrawer`, `__fwCloseRightDrawer`, `__fwColabActionBusy`, `__fwColabClearLockAction`, `__fwColabControlsInit`, `__fwColabPacingAt`, `__fwColabPacingCache`, `__fwColabPacingFetching`

`__fwColabRuntime`, `__fwColabSelectedTier`, `__fwColabStartAction`, `__fwColabStatusAt`, `__fwColabStatusFetching`, `__fwColabStatusGen`, `__fwColabStatusPromise`, `__fwColabStopAction`

`__fwColabTierUserPicked`, `__fwColabWatchEveryMs`, `__fwColabWatchMaxMs`, `__fwColabWatchTimer`, `__fwColabWatchToken`, `__fwCompactThreadLabel`, `__fwCreatePressHold`, `__fwCurrentT3`

`__fwDrawerScheduledSort`, `__fwEngCopyDelegated`, `__fwEnsureConversationThread`, `__fwExplicitComposerTarget`, `__fwExtractVisualSpec`, `__fwFetchSubs`, `__fwFinishBoot`, `__fwFinishedThreads`

`__fwFlushOfflinePrompts`, `__fwFormatColabErr`, `__fwHandleMenuBack`, `__fwHandleNlModelRoute`, `__fwHasOpenOverlay`, `__fwIsConnectionOffline`, `__fwIsSafeMediaUrl`, `__fwIsSlowConnection`

`__fwIsSuggestPromptsOn`, `__fwIsValidThreadLinkId`, `__fwLastCoachLoop`, `__fwLastLiveRag`, `__fwLastOrchStatus`, `__fwLastPromptText`, `__fwLastUserInteractionMs`, `__fwLivePollEpoch`

`__fwLivePollEpochBound`, `__fwLiveSnapshot`, `__fwLoadChatThread`, `__fwLoadRightFiles`, `__fwLoadRightGit`, `__fwLoadSandboxedVisual`, `__fwMainConsoleRoute`, `__fwMarkLiveHeartbeat`

`__fwMessageBubblePoll`, `__fwOpenCustomConfigModal`, `__fwOpenLeftDrawer`, `__fwOpenRightDrawer`, `__fwOpenSidebarWorkersTab`, `__fwOpenSubagentInspector`, `__fwOrbDragging`, `__fwOrbit`

`__fwOrbitLastTraceKind`, `__fwOrbitTraceTs`, `__fwOrchAddEntry`, `__fwOrchDispatchPrompt`, `__fwOrchIsRunning`, `__fwOrchIsRunningHere`, `__fwOrchPromptActive`, `__fwOrchRunningThreadId`

`__fwOrchSteer`, `__fwOrchSubagents`, `__fwParseNlModelRoute`, `__fwPass3OrbitTimelineWired`, `__fwPendingOfflinePrompts`, `__fwPollInteractionGraceMs`, `__fwPollPendingSecrets`, `__fwPromptRouting`

`__fwProviderCardHold`, `__fwPullToRefreshInstalled`, `__fwQueueOfflinePrompt`, `__fwRecordFinishedThread`, `__fwRecordLocalThreadMessage`, `__fwRefreshChatThreadsList`, `__fwRefreshColabStatus`, `__fwRefreshFallbackCatalog`

`__fwRefreshModelSheet`, `__fwRefreshOrchPipeline`, `__fwRefreshSideChats`, `__fwRefreshSidebarWorkers`, `__fwRefreshSubsConsole`, `__fwRefreshVectorCatalog`, `__fwRegisterAdhocThread`, `__fwReloadModelCatalog`

`__fwRenderColabControlsHtml`, `__fwRenderCustomConfigs`, `__fwReplyT3`, `__fwResetDrawerWidths`, `__fwResetSection`, `__fwResetSectionKeys`, `__fwRestorePollUiState`, `__fwRestoringPollUiState`

`__fwSaveBacklogOn`, `__fwSavedMainConsoleHtml`, `__fwSelectRightDrawerTab`, `__fwSessionAutoRefreshInstalled`, `__fwSetComposerTarget`, `__fwSetDesktopSidebarCollapsed`, `__fwSetOrchThreadsMinimized`, `__fwShowOlderEphemeralThreads`

`__fwSideChat`, `__fwSteerQueue`, `__fwSteerQueueMode`, `__fwSteerQueuePref`, `__fwStopColabWatch`, `__fwSuppressToggleUntilMs`, `__fwSwipeAxisLock`, `__fwSyncAdhocThreads`

`__fwSyncCompactChatsBubble`, `__fwSyncComposerButtons`, `__fwSyncFloatingAgentPill`, `__fwSyncGuideDismissState`, `__fwSyncOrchTargetFromComposer`, `__fwSyncScrollBottomBtn`, `__fwT3Agents`, `__fwTailscaleOffline`

`__fwThreadClearEpoch`, `__fwToggleRightDrawer`, `__fwUiPolishPass2Wired`, `__fwW4`, `__fwWatchColabStart`, `__fwWorkingTurns`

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
| Web | 65 files matching `tests/*.test.cjs` and `tests/*.test.mjs` |
| Live daemon E2E | `tests/test_live_daemon_regression.py` starts a built `fw-daemon` on a loopback port with a temporary state directory and checks the HTTP and dashboard contract |
| Desktop | 155 files matching `desktop/src/**/*.test.*` |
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
