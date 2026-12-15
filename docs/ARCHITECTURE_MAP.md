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
| fw-cli | `lib fw_cli`, `bin fleet-watch` | 17 | `lib.rs (1095)`, `main.rs (15)`, `doctor.rs (2061)`, `providers.rs (1184)`, `path_safety.rs (1003)` |
| fw-core | `lib fw_core` | 53 | `lib.rs (53)`, `maximize_usage.rs (2906)`, `standalone_cutover.rs (2155)`, `rag_compact.rs (1895)` |
| fw-daemon | `lib fw_daemon`, `bin fw-daemon`, `bin fw-golden`, `bin fw-golden-worker` | 464 | `lib.rs (143)`, `main.rs (402)`, `web_host_routes.rs (17496)`, `http.rs (17330)`, `rag_sqlite.rs (2951)` |
| fw-hooks | `lib fw_hooks`, `bin fw-hook-shim` | 20 | `lib.rs (24)`, `main.rs (240)`, `team_gate.rs (2496)`, `handoff_snapshot.rs (2231)`, `core_compat/storage.rs (1585)` |
| fw-mcp | `lib fw_mcp`, `bin fw-mcp` | 49 | `lib.rs (46)`, `main.rs (273)`, `tools/team_gate.rs (1798)`, `tools/delegate_tools.rs (1451)`, `tools/usage_history.rs (1434)` |
| fw-meters | `lib fw_meters` | 17 | `lib.rs (36)`, `process.rs (811)`, `ledger.rs (684)`, `meter.rs (638)` |

## Daemon HTTP / WebSocket API Surface

Start at `fw-daemon/src/http.rs` for dispatch and `web_host_routes.rs` for web handlers.
The table includes referenced constants and literal paths. Trailing slashes mark prefixes for
dynamic resources. Check the handler for verbs, suffixes and access rules.
`GET /v1/events/stream` uses server-sent events (SSE). WebSocket references in the web host
concern upstream connections.

| Family | Route literals |
| --- | --- |
| /api/(root) | `/api/adhoc`, `/api/attachments`, `/api/backlog`, `/api/clarify`, `/api/custom-scripts`, `/api/feature-requests`, `/api/file-policy`, `/api/fw-schedules`, `/api/harnesses`, `/api/live`, `/api/memory-files`, `/api/models`, `/api/projects`, `/api/prompt`, `/api/schedules`, `/api/status`, `/api/thread`, `/api/thread-output`, `/api/threads`, `/api/toggles`, `/api/transcribe` |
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
| /v1/(root) | `/v1/adhoc`, `/v1/attachments`, `/v1/backlog`, `/v1/capabilities`, `/v1/clarify`, `/v1/context-policy`, `/v1/custom-scripts`, `/v1/dashboard`, `/v1/delegates`, `/v1/devices`, `/v1/experiments`, `/v1/feature-requests`, `/v1/file-policy`, `/v1/grants`, `/v1/harnesses`, `/v1/health`, `/v1/hook-timers`, `/v1/license`, `/v1/live`, `/v1/mcp`, `/v1/memory-files`, `/v1/pacing`, `/v1/packs`, `/v1/projects`, `/v1/providers`, `/v1/prs`, `/v1/ready`, `/v1/review-process`, `/v1/reviews`, `/v1/schedules`, `/v1/scripts`, `/v1/status`, `/v1/threads`, `/v1/toggles`, `/v1/token-economics`, `/v1/transcribe`, `/v1/verify`, `/v1/worktrees` |
| /v1/adhoc | `/v1/adhoc/` |
| /v1/auth | `/v1/auth/login`, `/v1/auth/logout`, `/v1/auth/reset`, `/v1/auth/status` |
| /v1/auto | `/v1/auto/classify`, `/v1/auto/policy` |
| /v1/backlog | `/v1/backlog/`, `/v1/backlog/status-summary` |
| /v1/coach | `/v1/coach/lessons`, `/v1/coach/lessons/propose`, `/v1/coach/lessons/verify`, `/v1/coach/tick` |
| /v1/colab | `/v1/colab/clear-lock`, `/v1/colab/pacing`, `/v1/colab/settings`, `/v1/colab/start`, `/v1/colab/status`, `/v1/colab/stop` |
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
| /v1/harness | `/v1/harness/prompt` |
| /v1/hook-timers | `/v1/hook-timers/` |
| /v1/import | `/v1/import/service` |
| /v1/integrations | `/v1/integrations/t3`, `/v1/integrations/t3/outputs`, `/v1/integrations/t3/quota-source`, `/v1/integrations/t3/threads`, `/v1/integrations/t3/threads/` |
| /v1/license | `/v1/license/import` |
| /v1/loops | `/v1/loops/catalog`, `/v1/loops/toggle` |
| /v1/mcp | `/v1/mcp/servers`, `/v1/mcp/servers/` |
| /v1/memory-files | `/v1/memory-files/` |
| /v1/models | `/v1/models/catalog`, `/v1/models/refresh`, `/v1/models/registry`, `/v1/models/registry/`, `/v1/models/registry/probe` |
| /v1/packs | `/v1/packs/` |
| /v1/preview | `/v1/preview/html/validate`, `/v1/preview/open`, `/v1/preview/screenshot`, `/v1/preview/status` |
| /v1/projects | `/v1/projects/` |
| /v1/prompt | `/v1/prompt/history`, `/v1/prompt/steer`, `/v1/prompt/trace` |
| /v1/providers | `/v1/providers/auth`, `/v1/providers/capabilities`, `/v1/providers/codex-api`, `/v1/providers/custom`, `/v1/providers/custom/`, `/v1/providers/eval`, `/v1/providers/ingest`, `/v1/providers/outcome`, `/v1/providers/pacing-mode`, `/v1/providers/script`, `/v1/providers/test` |
| /v1/prs | `/v1/prs/`, `/v1/prs/watch`, `/v1/prs/watch/` |
| /v1/rag | `/v1/rag/collections`, `/v1/rag/contents`, `/v1/rag/engine`, `/v1/rag/policy`, `/v1/rag/probe`, `/v1/rag/query`, `/v1/rag/rebuild`, `/v1/rag/sync`, `/v1/rag/sync/config`, `/v1/rag/threads/search` |
| /v1/regression | `/v1/regression/summary` |
| /v1/reviews | `/v1/reviews/` |
| /v1/schedules | `/v1/schedules/`, `/v1/schedules/preview` |
| /v1/scripts | `/v1/scripts/`, `/v1/scripts/config` |
| /v1/secrets | `/v1/secrets/`, `/v1/secrets/pending`, `/v1/secrets/request` |
| /v1/standalone | `/v1/standalone/cutover` |
| /v1/t3 | `/v1/t3/quota` |
| /v1/tailscale | `/v1/tailscale/status` |
| /v1/telemetry | `/v1/telemetry/resources` |
| /v1/threads | `/v1/threads/` |
| /v1/updater | `/v1/updater/check`, `/v1/updater/remove`, `/v1/updater/restore`, `/v1/updater/status` |
| /v1/wake | `/v1/wake/delivery`, `/v1/wake/inbox`, `/v1/wake/poll`, `/v1/wake/status` |
| /v1/workspace | `/v1/workspace/file`, `/v1/workspace/git`, `/v1/workspace/tree` |
| /v1/worktrees | `/v1/worktrees/`, `/v1/worktrees/prune` |

## CLI & MCP Surface

| Binary | Under rust/crates | Commands or options |
| --- | --- | --- |
| fleet-watch | fw-cli/src/main.rs → lib.rs | `version`, `status`, `pace`, `watch`, `providers`, `license`, `update`, `diagnostics`, `auth`, `doctor`, `harness`, `compact-output` |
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

Main tabs (first button) · `chats L15020`, `project L15021`, `constellation L15022`, `monitor L15031`, `fleet L15032`

### Named scripts

| Script ID | Inclusive lines | Direct window assignments |
| --- | --- | --- |
| fwNetwork | 19–119 | `__fwSessionAutoRefreshInstalled` |
| fwVisibleTimers | 121–167 | — |
| fwPressHold | 175–262 | `__fwCreatePressHold` |
| fwScaleBoot | 14716–14765 | — |
| providerHelpScript | 14942–14984 | — |
| chatContextScript | 15190–15232 | — |
| paceGoalScript | 20947–21144 | — |
| fwAiRoutingScript | 21145–21558 | `__fwAiRoutingNotify` |
| fwReviewProcessScript | 21586–21586 | — |
| fwW4ControlsSuite | 44234–45640 | — |
| fwTokenEconChartsScript | 45709–46223 | — |
| fwUxW2Script | 46224–48037 | `__fwResetSection`, `__fwResetSectionKeys` |
| fwUx5Script | 48038–48613 | — |
| fwUxW3Script | 48719–49462 | — |
| fwUxW4Script | 49465–50815 | `__fwW4` |
| fwRagVisualScript | 51452–52645 | `__fwLastLiveRag` |
| fwW5Script | 52646–54907 | `__fw5PulseOn` |
| fwNotifyBubblePrefs | 54909–55092 | — |
| fwProjectsOverhaulScript | 55094–56801 | `__fwHasOpenOverlay`, `__fwPullToRefreshInstalled` |
| fwUxPolishWaveScript | 56804–57234 | `__fwExtractVisualSpec`, `__fwIsSafeMediaUrl`, `__fwIsValidThreadLinkId`, `__fwLoadSandboxedVisual`, `__fwSyncGuideDismissState` |
| fwSubThreadStatus | 57279–57357 | — |
| fwThreadInspectorScript | 57358–59671 | `__fwAdhocFetchEpoch`, `__fwAllAdhocThreads`, `__fwAllDelegates`, `__fwFetchSubs`, `__fwHandleMenuBack`, `__fwLastCoachLoop`, `__fwOpenSubagentInspector`, `__fwOrchSubagents`, `__fwProviderCardHold`, `__fwSetOrchThreadsMinimized` |
| fwImportExportScript | 59807–60413 | — |
| fwTourScript | 60493–61477 | — |
| fwScaleControls | 61478–61561 | — |
| fwModelSheetScript | 62067–62941 | `__fwExplicitComposerTarget`, `__fwRefreshModelSheet` |
| fwVizGuideAndPmFlowScript | 62946–63435 | — |
| fwPinnedBlocksScript | 63438–63664 | — |
| fwMainChatT3DrawersScript | 63667–64111 | `__fwLoadRightFiles`, `__fwLoadRightGit` |
| fwClarifyFlowScript | 64114–64437 | — |
| fwProjectCreateScript | 64464–65151 | `__fwPromptRouting` |
| fwDefaultOverviewSpecScript | 65227–65417 | — |
| fwOrbisUxFixesScript | 65620–65876 | — |
| fwSafeAttachMenuScript | 66155–66338 | — |
| fwModeTailoredComposerScript | 66339–66415 | — |
| fwT3MarkdownRendererScript | 66418–66572 | — |
| fwSteerQueueScript | 66697–67156 | `__fwSteerQueue`, `__fwSteerQueueMode`, `__fwSteerQueuePref` |
| mainConsoleRouteScript | 67186–67262 | `__fwMainConsoleRoute` |
| sideChatScript | 67264–67420 | `__fwSideChat` |
| fwFleetMeshScript | 67425–68056 | — |
| fwWebviewQuickWinsScript | 74133–74323 | `__fwSetDesktopSidebarCollapsed` |
| fwOrchThinkingPipelineScript | 74996–75433 | `__fwRefreshOrchPipeline`, `__fwSyncFloatingAgentPill` |
| fwServerOrigins | 75464–75484 | — |
| fwWaveDEControlsScript | 75485–75988 | — |
| fwWaveABCLogoScript | 76784–80065 | `__fwRefreshVectorCatalog` |
| fwCustomConfigScript | 80105–80884 | `__fwOpenCustomConfigModal`, `__fwRenderCustomConfigs` |
| fwAutoModePr4UiScript | 81609–82036 | `__fwAutoModePr4Wired` |
| fwUiPolishPass2Script | 83071–83148 | `__fwUiPolishPass2Wired` |
| fwOrbisTraceOrbitScript | 84052–87558 | — |
| fwPass3OrbitTimelineScript | 87561–88862 | `__fwFlushOfflinePrompts`, `__fwIsConnectionOffline`, `__fwPass3OrbitTimelineWired`, `__fwPendingOfflinePrompts`, `__fwQueueOfflinePrompt`, `__fwTailscaleOffline` |
| fwPass4PhonePolishScript | 89127–89235 | — |
| fwFinalBootRevealScript | 89236–89260 | — |
| fwToolsMicAttach20261210Script | 89404–89779 | `__fwSaveBacklogOn` |
| fwMessageBubbles | 89939–90073 | `__fwMessageBubblePoll` |
| pqTlsSettings | 90074–90114 | — |
| fwPhoneSettings20261210 | 90115–90232 | — |
| fwDesktopDrawersResizerScript | 90999–91168 | `__fwResetDrawerWidths` |
| fwPolishBatch10Items20261210Script | 91171–91237 | `__fwSyncScrollBottomBtn` |
| fwHeaderAndGesturesPolish20261210Script | 91240–91456 | — |
| fwFourItemMicropass20261210Script | 91565–91631 | — |
| fwOrbisKpiCompactObserver20261210 | 91634–91654 | — |
| fwEightItemPolish20261210Script | 91657–92028 | `__fwSyncCompactChatsBubble` |
| studioWallpaperControls | 92260–92284 | — |
| fwLiveWallpaper20261210Script | 92285–93030 | — |
| fwAutoReloadWatcher | 93031–93102 | — |
| fwT3VisualsAndSecretsScript | 93103–93353 | `__fwPollPendingSecrets` |
| orchReplyDisclosure | 93958–94071 | — |
| userCoreEditor | 94072–94197 | — |
| environmentProfiles | 94426–94545 | — |
| fwSettingsSearchScript | 94547–94577 | — |
| fwParallelLanesScript | 94579–94704 | — |

### Settings groups

| Label | First line |
| --- | --- |
| Reply defaults | 17790 |
| App & Connection | 17811 |
| Experience Presets | 17871 |
| Overview Blocks | 17960 |
| Subscription Optimization | 17970 |
| File Visibility & Access | 17997 |
| Quick Jump & Live Commands | 18022 |
| Phone Settings | 18036 |
| T3 Code | 18101 |
| Interface Style | 18110 |
| Font Size | 18133 |
| Menu Size | 18148 |
| Theme studio | 18162 |
| Theme Presets | 18188 |
| Vibe a Theme | 18231 |
| Backgrounds & Local Wallpaper | 18260 |
| Live Background & Wallpaper | 18294 |
| Custom Color Pickers | 18338 |
| Saved Themes | 18357 |
| Built-in SVG Avatars (Zero External URLs) | 18378 |
| Universal Providers (+ Add Any Provider) | 18411 |
| Providers & Models | 18508 |
| Custom Harnesses | 18514 |
| Polymath Packs | 18541 |
| FW Review Process | 18558 |
| Provider & Compute Blocks | 18590 |
| Main Console | 18760 |
| Default Text-Gen / Local Model | 18783 |
| Orbis Display & Nodes | 18808 |
| Orbis Ring Order | 18838 |
| User Cores | 18899 |
| Install / Connect Your Own Core | 18918 |
| RAG Engine Type | 18960 |
| Improvement & 24/7 Autopilot Loops | 18982 |
| Safety & Hooks | 19003 |
| Hook Timers & Custom Scripts | 19079 |
| Live Subsystem JSON Inspector | 19116 |
| Pro Operator Envelope | 19135 |
| Auto Task Delegation | 19299 |
| Customizability Prompt | 19336 |
| Diagnostics & Reset | 19353 |
| Guide & Help | 19370 |
| License & Build | 19388 |
| Experience Level | 19424 |
| Model + Effort Routing | 21415 |
| Engine Limits & Refill | 47881 |
| Pro Routing Rules | 47894 |
| Quick Connect | 48423 |
| Per-Provider Granularity | 48428 |
| Import & Export | 60390 |
| Reset Layout (Per Page) | 73236 |
| Drawer Swipes | 73375 |
| Auto Mode Policy & Routing Matrix | 81715 |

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

`__fwRefreshModelSheet`, `__fwRefreshOrchPipeline`, `__fwRefreshSideChats`, `__fwRefreshSidebarWorkers`, `__fwRefreshSubsConsole`, `__fwRefreshVectorCatalog`, `__fwRegisterAdhocThread`, `__fwRenderColabControlsHtml`

`__fwRenderCustomConfigs`, `__fwReplyT3`, `__fwResetDrawerWidths`, `__fwResetSection`, `__fwResetSectionKeys`, `__fwRestorePollUiState`, `__fwRestoringPollUiState`, `__fwSaveBacklogOn`

`__fwSavedMainConsoleHtml`, `__fwSelectRightDrawerTab`, `__fwSessionAutoRefreshInstalled`, `__fwSetComposerTarget`, `__fwSetDesktopSidebarCollapsed`, `__fwSetOrchThreadsMinimized`, `__fwShowOlderEphemeralThreads`, `__fwSideChat`

`__fwSteerQueue`, `__fwSteerQueueMode`, `__fwSteerQueuePref`, `__fwStopColabWatch`, `__fwSuppressToggleUntilMs`, `__fwSwipeAxisLock`, `__fwSyncAdhocThreads`, `__fwSyncCompactChatsBubble`

`__fwSyncComposerButtons`, `__fwSyncFloatingAgentPill`, `__fwSyncGuideDismissState`, `__fwSyncOrchTargetFromComposer`, `__fwSyncScrollBottomBtn`, `__fwT3Agents`, `__fwTailscaleOffline`, `__fwToggleRightDrawer`

`__fwUiPolishPass2Wired`, `__fwW4`, `__fwWatchColabStart`, `__fwWorkingTurns`

## Desktop (Tauri) & Android/Mobile Shells

- Desktop starts at `desktop/src/main.tsx` → `App.tsx`. Top-level directories include `__tests__`, `components`, `panelWorkbench`, `styles`.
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
| Web | 54 files matching `tests/*.test.cjs` and `tests/*.test.mjs` |
| Live daemon E2E | `tests/test_live_daemon_regression.py` starts a built `fw-daemon` on a loopback port with a temporary state directory and checks the HTTP and dashboard contract |
| Desktop | 144 files matching `desktop/src/**/*.test.*` |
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
