# Orbis Application Architecture Map

Generated from repository source. Edit `tools/generate_architecture_map.py` and regenerate.
See the [Feature Catalog](FEATURE_CATALOG.md) for capabilities and [Architecture](ARCHITECTURE.md) for design context.

## System Topology Diagram

```mermaid
flowchart TD
    Clients["Web UI / Android / iOS / Expo / Tauri"] --> Proxy["Local / Tailscale reverse proxy"]
    Proxy --> Daemon["fw-daemon · HTTP / IPC"]
    CLI["fleet-watch CLI"] --> Daemon
    MCP["fw-mcp · stdio"] --> Daemon
    Daemon --> Host["Web Host"]
    Daemon --> Router["Prompt Router"]
    Daemon --> Delegates["Delegates"]
    Daemon --> Schedules["Schedules"]
    Daemon --> RAG["RAG Engine"]
    Daemon --> Meters["Meters / Pacing"]
    Daemon --> Bridge["T3 bridge · SQLite reads / CLI delivery"]
    Schedules --> Router
    Delegates --> Router
    RAG --> Router
    Meters --> Router
    Router --> Providers["External / local providers · Claude / Codex / Gemini (AGY) / Qwen4 / Bonsai / Colab"]
    Bridge --> ClientCLI["T3 Code"]
```

The proxy is optional. Local clients can connect directly. The CLI and MCP server also read local state.

## Rust Workspace Crates & Binaries

Paths are relative to each `rust/crates/<crate>/src/`. Module counts exclude main and lib roots.
Line counts include inline tests.

| Crate | Targets | Module files | Entry points and largest sources (lines) |
| --- | --- | --- | --- |
| fw-cli | `lib fw_cli`, `bin fleet-watch` | 22 | `lib.rs (1137)`, `main.rs (15)`, `doctor.rs (2047)`, `providers.rs (1184)`, `path_safety.rs (1003)` |
| fw-contract | `lib fw_contract` | 7 | `lib.rs (213)`, `work.rs (583)`, `delegation_contract.rs (545)`, `settings.rs (227)` |
| fw-core | `lib fw_core` | 62 | `lib.rs (58)`, `maximize_usage.rs (2906)`, `standalone_cutover.rs (2155)`, `rag_compact.rs (1933)` |
| fw-daemon | `lib fw_daemon`, `bin fw-daemon`, `bin fw-golden`, `bin fw-golden-worker` | 637 | `lib.rs (162)`, `main.rs (433)`, `web_host_routes.rs (10539)`, `http.rs (10448)`, `rag_sqlite.rs (2896)` |
| fw-hooks | `lib fw_hooks`, `bin fw-hook-shim` | 24 | `lib.rs (27)`, `main.rs (96)`, `team_gate.rs (2514)`, `handoff_snapshot.rs (2231)`, `core_compat/storage.rs (1585)` |
| fw-mcp | `lib fw_mcp`, `bin fw-mcp` | 54 | `lib.rs (46)`, `main.rs (273)`, `tools/team_gate.rs (1798)`, `tools/delegate_tools.rs (1539)`, `tools/usage_history.rs (1434)` |
| fw-meters | `lib fw_meters` | 19 | `lib.rs (36)`, `process.rs (811)`, `ledger.rs (767)`, `meter.rs (638)` |

## Daemon HTTP API Surface

Start at `fw-daemon/src/http.rs` for dispatch and `web_host_routes.rs` for web handlers.
The table follows `http/resource_lookup.rs`, `http/method_policy.rs`, browser auth and the
desktop, experiment, model drift, review profile and custom core handlers. It covers
the /v1 and /api namespaces, including aliases. Braces mark dynamic segments.
The typed OpenAPI contract covers a subset of these operations.
Webhook URL redaction in `webhook_triggers.rs` recognizes /api/hooks/, /v1/hooks/.
These formats are listed separately from HTTP dispatch.
Check each handler for access rules and accepted parameter values.
`GET /v1/events/stream` uses server-sent events (SSE). WebSocket references in the web host
concern upstream connections.

**62 API families / 227 paths / 295 operations**. Each operation pairs a method with a path template. HEAD is excluded. Single-segment paths share the namespace's root family.

| Family | Path | Methods |
| --- | --- | --- |
| /api/(root) | `/api/thread` | GET |
| /api/(root) | `/api/thread-output` | GET |
| /api/hooks | `/api/hooks/toggle` | POST |
| /api/local-llm | `/api/local-llm/config` | PUT |
| /api/local-llm | `/api/local-llm/start` | POST |
| /api/local-llm | `/api/local-llm/status` | GET |
| /api/local-llm | `/api/local-llm/stop` | POST |
| /v1/(root) | `/v1/adhoc` | GET, POST |
| /v1/(root) | `/v1/agent-rules` | GET, PUT |
| /v1/(root) | `/v1/approvals` | GET |
| /v1/(root) | `/v1/attachments` | POST |
| /v1/(root) | `/v1/backlog` | GET, POST |
| /v1/(root) | `/v1/capabilities` | GET |
| /v1/(root) | `/v1/clarify` | POST |
| /v1/(root) | `/v1/connectors` | GET, PUT |
| /v1/(root) | `/v1/context-policy` | GET, PUT |
| /v1/(root) | `/v1/cores` | GET, POST |
| /v1/(root) | `/v1/custom-scripts` | GET, POST |
| /v1/(root) | `/v1/dashboard` | GET |
| /v1/(root) | `/v1/delegates` | GET, POST |
| /v1/(root) | `/v1/devices` | GET |
| /v1/(root) | `/v1/experiments` | GET, POST |
| /v1/(root) | `/v1/feature-requests` | GET, POST |
| /v1/(root) | `/v1/file-policy` | GET, POST |
| /v1/(root) | `/v1/grants` | GET, PUT |
| /v1/(root) | `/v1/harnesses` | DELETE, GET, POST |
| /v1/(root) | `/v1/health` | GET |
| /v1/(root) | `/v1/hook-timers` | GET, POST |
| /v1/(root) | `/v1/license` | GET |
| /v1/(root) | `/v1/live` | GET |
| /v1/(root) | `/v1/mcp` | GET |
| /v1/(root) | `/v1/memory-files` | GET |
| /v1/(root) | `/v1/models` | GET |
| /v1/(root) | `/v1/pacing` | GET |
| /v1/(root) | `/v1/packs` | GET, POST |
| /v1/(root) | `/v1/projects` | GET, POST |
| /v1/(root) | `/v1/prompt` | POST |
| /v1/(root) | `/v1/providers` | GET |
| /v1/(root) | `/v1/prs` | GET |
| /v1/(root) | `/v1/ready` | GET |
| /v1/(root) | `/v1/review-process` | GET, PUT |
| /v1/(root) | `/v1/reviews` | POST |
| /v1/(root) | `/v1/schedules` | GET, POST |
| /v1/(root) | `/v1/skills` | GET, PUT |
| /v1/(root) | `/v1/status` | GET |
| /v1/(root) | `/v1/thread-output` | GET |
| /v1/(root) | `/v1/threads` | GET, POST |
| /v1/(root) | `/v1/toggles` | GET, PATCH, POST |
| /v1/(root) | `/v1/token-economics` | GET |
| /v1/(root) | `/v1/transcribe` | POST |
| /v1/(root) | `/v1/verify` | POST |
| /v1/(root) | `/v1/worktrees` | GET, POST |
| /v1/adhoc | `/v1/adhoc/{id}` | DELETE, GET |
| /v1/approvals | `/v1/approvals/{id}/decide` | POST |
| /v1/auth | `/v1/auth/login` | POST |
| /v1/auth | `/v1/auth/logout` | POST |
| /v1/auth | `/v1/auth/reset` | POST |
| /v1/auth | `/v1/auth/status` | GET |
| /v1/auto | `/v1/auto/classify` | POST |
| /v1/auto | `/v1/auto/policy` | GET, PUT |
| /v1/backlog | `/v1/backlog/bookmarks` | GET, PUT |
| /v1/backlog | `/v1/backlog/status-summary` | GET |
| /v1/backlog | `/v1/backlog/{id}/close` | POST |
| /v1/coach | `/v1/coach/lessons` | GET |
| /v1/coach | `/v1/coach/lessons/propose` | POST |
| /v1/coach | `/v1/coach/lessons/verify` | POST |
| /v1/coach | `/v1/coach/tick` | POST |
| /v1/colab | `/v1/colab/clear-lock` | POST |
| /v1/colab | `/v1/colab/pacing` | GET |
| /v1/colab | `/v1/colab/probe` | GET |
| /v1/colab | `/v1/colab/settings` | PATCH |
| /v1/colab | `/v1/colab/start` | POST |
| /v1/colab | `/v1/colab/status` | GET |
| /v1/colab | `/v1/colab/stop` | POST |
| /v1/connectors | `/v1/connectors/{id}/test` | POST |
| /v1/cores | `/v1/cores/template` | GET |
| /v1/cores | `/v1/cores/verify` | POST |
| /v1/cores | `/v1/cores/{id}` | DELETE, PATCH |
| /v1/cores | `/v1/cores/{id}/duplicate` | POST |
| /v1/custom-scripts | `/v1/custom-scripts/config` | GET, PUT |
| /v1/custom-scripts | `/v1/custom-scripts/{id}` | DELETE, GET, PATCH, PUT |
| /v1/custom-scripts | `/v1/custom-scripts/{id}/run` | POST |
| /v1/cutover | `/v1/cutover/readiness` | GET |
| /v1/cutover | `/v1/cutover/safe-console-check` | POST |
| /v1/dashboard | `/v1/dashboard/snapshot` | GET |
| /v1/delegates | `/v1/delegates/{id}` | GET |
| /v1/delegates | `/v1/delegates/{id}/cancel` | POST |
| /v1/delegates | `/v1/delegates/{id}/logs` | GET |
| /v1/delegation | `/v1/delegation/balance` | GET |
| /v1/delegation | `/v1/delegation/balance/policy` | PUT |
| /v1/devices | `/v1/devices/{id}/action` | POST |
| /v1/devices | `/v1/devices/{id}/screenshot` | POST |
| /v1/diagnostics | `/v1/diagnostics/export` | POST |
| /v1/dispatch | `/v1/dispatch/evaluate` | POST |
| /v1/dispatch | `/v1/dispatch/ledger` | GET, PATCH, POST |
| /v1/dispatch | `/v1/dispatch/t3` | POST |
| /v1/events | `/v1/events/stream` | GET |
| /v1/experiments | `/v1/experiments/settings` | GET, PUT |
| /v1/experiments | `/v1/experiments/{id}` | DELETE, GET, PUT |
| /v1/experiments | `/v1/experiments/{id}/record-epoch` | POST |
| /v1/export | `/v1/export/configs-md` | POST |
| /v1/export | `/v1/export/info` | POST |
| /v1/feature-requests | `/v1/feature-requests/{id}` | DELETE, PATCH |
| /v1/file-policy | `/v1/file-policy/check` | POST |
| /v1/file-policy | `/v1/file-policy/session` | GET |
| /v1/fleet | `/v1/fleet/peers` | GET |
| /v1/glasses | `/v1/glasses/hud` | GET |
| /v1/harness | `/v1/harness/prompt` | POST |
| /v1/hook-modules | `/v1/hook-modules/toggle` | POST |
| /v1/hook-timers | `/v1/hook-timers/{id}` | DELETE, GET, PATCH |
| /v1/hook-timers | `/v1/hook-timers/{id}/logs` | GET |
| /v1/hook-timers | `/v1/hook-timers/{id}/run` | POST |
| /v1/hooks | `/v1/hooks/config` | POST |
| /v1/hooks | `/v1/hooks/custom` | GET, POST |
| /v1/hooks | `/v1/hooks/guard-preview` | POST |
| /v1/hooks | `/v1/hooks/guard-rules` | POST |
| /v1/hooks | `/v1/hooks/pretool-rules` | GET, PUT |
| /v1/hooks | `/v1/hooks/safety` | POST |
| /v1/import | `/v1/import/service` | POST |
| /v1/integrations | `/v1/integrations/t3` | GET |
| /v1/integrations | `/v1/integrations/t3/outputs` | GET |
| /v1/integrations | `/v1/integrations/t3/quota-source` | GET |
| /v1/integrations | `/v1/integrations/t3/threads` | GET, POST |
| /v1/integrations | `/v1/integrations/t3/threads/{id}` | GET |
| /v1/integrations | `/v1/integrations/t3/threads/{id}/send` | POST |
| /v1/license | `/v1/license/import` | POST |
| /v1/local-llm | `/v1/local-llm/config` | PUT |
| /v1/local-llm | `/v1/local-llm/start` | POST |
| /v1/local-llm | `/v1/local-llm/status` | GET |
| /v1/local-llm | `/v1/local-llm/stop` | POST |
| /v1/loops | `/v1/loops/catalog` | GET |
| /v1/loops | `/v1/loops/toggle` | POST |
| /v1/mcp | `/v1/mcp/servers` | POST |
| /v1/mcp | `/v1/mcp/servers/{id}` | DELETE |
| /v1/media | `/v1/media/local` | GET |
| /v1/memory-files | `/v1/memory-files/{id}` | GET, PUT |
| /v1/models | `/v1/models/catalog` | GET |
| /v1/models | `/v1/models/drift` | GET |
| /v1/models | `/v1/models/drift/config` | PATCH |
| /v1/models | `/v1/models/drift/outcome` | POST |
| /v1/models | `/v1/models/probe` | POST |
| /v1/models | `/v1/models/refresh` | POST |
| /v1/models | `/v1/models/registry` | GET, POST |
| /v1/models | `/v1/models/registry/probe` | POST |
| /v1/models | `/v1/models/registry/{id}` | DELETE, PUT |
| /v1/packs | `/v1/packs/{id}` | DELETE, PUT |
| /v1/packs | `/v1/packs/{id}/export` | POST |
| /v1/preview | `/v1/preview/html/validate` | POST |
| /v1/preview | `/v1/preview/open` | POST |
| /v1/preview | `/v1/preview/screenshot` | POST |
| /v1/preview | `/v1/preview/status` | GET |
| /v1/projects | `/v1/projects/{id}` | DELETE, GET, PATCH |
| /v1/projects | `/v1/projects/{id}/design-doc` | GET, POST, PUT |
| /v1/projects | `/v1/projects/{id}/rules` | GET |
| /v1/projects | `/v1/projects/{project_id}/memory` | GET, POST |
| /v1/projects | `/v1/projects/{project_id}/memory/{id}` | DELETE, PATCH |
| /v1/prompt | `/v1/prompt/history` | GET |
| /v1/prompt | `/v1/prompt/steer` | GET, POST |
| /v1/prompt | `/v1/prompt/trace` | GET |
| /v1/providers | `/v1/providers/auth` | GET |
| /v1/providers | `/v1/providers/capabilities` | GET |
| /v1/providers | `/v1/providers/codex-api` | POST |
| /v1/providers | `/v1/providers/custom` | GET, POST |
| /v1/providers | `/v1/providers/custom/{id}` | DELETE |
| /v1/providers | `/v1/providers/eval` | POST |
| /v1/providers | `/v1/providers/ingest` | POST |
| /v1/providers | `/v1/providers/outcome` | POST |
| /v1/providers | `/v1/providers/pacing-mode` | POST |
| /v1/providers | `/v1/providers/script` | POST |
| /v1/providers | `/v1/providers/test` | POST |
| /v1/prs | `/v1/prs/watch` | POST |
| /v1/prs | `/v1/prs/watch/{id}` | DELETE |
| /v1/prs | `/v1/prs/{id}/ci-logs` | GET |
| /v1/prs | `/v1/prs/{id}/ci-rerun` | POST |
| /v1/rag | `/v1/rag/collections` | GET, POST |
| /v1/rag | `/v1/rag/contents` | GET |
| /v1/rag | `/v1/rag/document` | POST |
| /v1/rag | `/v1/rag/engine` | GET, POST |
| /v1/rag | `/v1/rag/policy` | GET, POST, PUT |
| /v1/rag | `/v1/rag/probe` | GET |
| /v1/rag | `/v1/rag/query` | GET, POST |
| /v1/rag | `/v1/rag/rebuild` | GET, POST |
| /v1/rag | `/v1/rag/sync` | GET, POST |
| /v1/rag | `/v1/rag/sync/config` | POST |
| /v1/rag | `/v1/rag/telemetry` | GET |
| /v1/rag | `/v1/rag/threads/search` | GET, POST |
| /v1/regression | `/v1/regression/summary` | GET |
| /v1/review-process | `/v1/review-process/profiles` | POST |
| /v1/review-process | `/v1/review-process/profiles/{id}` | DELETE, PUT |
| /v1/reviews | `/v1/reviews/{id}` | GET |
| /v1/schedules | `/v1/schedules/preview` | POST |
| /v1/schedules | `/v1/schedules/{id}` | DELETE, GET, PATCH |
| /v1/schedules | `/v1/schedules/{id}/run` | POST |
| /v1/schedules | `/v1/schedules/{id}/runs/{run}/artifact` | GET |
| /v1/secrets | `/v1/secrets/pending` | GET |
| /v1/secrets | `/v1/secrets/request` | POST |
| /v1/secrets | `/v1/secrets/{id}/cancel` | POST |
| /v1/secrets | `/v1/secrets/{id}/consume` | POST |
| /v1/secrets | `/v1/secrets/{id}/submit` | POST |
| /v1/standalone | `/v1/standalone/cutover` | GET |
| /v1/tailscale | `/v1/tailscale/status` | GET |
| /v1/team | `/v1/team/invite` | POST |
| /v1/team | `/v1/team/role` | POST |
| /v1/team | `/v1/team/roster` | GET |
| /v1/telemetry | `/v1/telemetry/resources` | GET |
| /v1/threads | `/v1/threads/import-handoff` | POST |
| /v1/threads | `/v1/threads/{id}` | DELETE, GET, PATCH |
| /v1/threads | `/v1/threads/{id}/archive` | POST |
| /v1/threads | `/v1/threads/{id}/clear` | POST |
| /v1/threads | `/v1/threads/{id}/handoff` | POST |
| /v1/threads | `/v1/threads/{id}/interrupt` | POST |
| /v1/threads | `/v1/threads/{id}/messages` | POST |
| /v1/threads | `/v1/threads/{id}/tail` | GET |
| /v1/updater | `/v1/updater/check` | POST |
| /v1/updater | `/v1/updater/remove` | POST |
| /v1/updater | `/v1/updater/restore` | POST |
| /v1/updater | `/v1/updater/status` | GET |
| /v1/wake | `/v1/wake/delivery` | POST |
| /v1/wake | `/v1/wake/inbox` | GET |
| /v1/wake | `/v1/wake/poll` | POST |
| /v1/wake | `/v1/wake/status` | GET |
| /v1/workspace | `/v1/workspace/file` | GET |
| /v1/workspace | `/v1/workspace/git` | GET |
| /v1/workspace | `/v1/workspace/tree` | GET |
| /v1/worktrees | `/v1/worktrees/prune` | POST |
| /v1/worktrees | `/v1/worktrees/{id}` | DELETE |
| /v1/worktrees | `/v1/worktrees/{id}/diff` | GET |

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
| dispatch_evaluate.rs | `dispatch_evaluate` |
| dispatch_t3.rs | `dispatch_t3` |
| lesson_tools.rs | `lesson_get`, `lesson_list`, `lesson_match`, `lesson_propose`, `lesson_search`, `lesson_status`, `lesson_verify` |
| mcp_manager_tools.rs | `mcp_server_update` |
| orchestrator_tools.rs | `orchestrator_capabilities` |
| pace_status.rs | `pace_status` |
| pr_tools.rs | `ci_logs`, `ci_rerun`, `pr_list`, `pr_unwatch`, `pr_watch` |
| preview_tools.rs | `preview_open`, `preview_screenshot`, `preview_status` |
| project_memory.rs | `project_memory_delete`, `project_memory_list`, `project_memory_upsert` |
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

Tab IDs (first button, Orbis uses the constellation ID) · `chats L15069`, `project L15070`, `constellation L15071`, `monitor L15080`, `fleet L15081`

### Dashboard assets in document order

`assets/pace_goal.js`, `assets/backlog_panel.js`, `assets/oss_onboarding.js`, `assets/chat_execution.js`, `assets/schedule-compute.js`, `assets/schedule-run.js`, `assets/thread_media.js`, `assets/model_catalog_panel.js`, `assets/operator_panel.js`, `assets/model_drift_panel.js`, `assets/pr_watch_panel.js`, `assets/review_process_ui.js`, `assets/fleet_graph.js`, `assets/fleet_visualizer.js`, `assets/notify_bubble_prefs.js`, `assets/project_memory_panel.js`, `assets/model_sheet_catalog.js`, `assets/model_sheet_gestures.js`, `assets/model_sheet.js`, `assets/pinned_blocks.js`, `assets/clarify_flow.js`, `assets/project_overview.js`, `assets/project_create.js`, `assets/default_overview.js`, `assets/orbis_ux_fixes.js`, `assets/safe_attach_menu.js`, `assets/collapsible_bottom_nav.js`, `assets/webview_quick_wins.js`, `assets/orch_thinking_pipeline.js`, `assets/tools_mic_attach.js`, `assets/header_and_gestures_polish.js`, `assets/eight_item_polish.js`, `assets/t3_visuals_and_secrets.js`, `assets/ops_panels.js`, `assets/safety_hooks_panel.js`, `assets/chats_delegate_recovery.js`, `assets/monitor_visibility_gate.js`, `assets/settings_persistence_bridge.js`, `assets/customizability_router.js`, `assets/hooks_loops_controller.js`, `assets/runtime_badges.js`, `assets/agent_rules_editor.js`

### Named scripts

| Script ID | Inclusive lines | Direct window assignments |
| --- | --- | --- |
| fwNetwork | 22–158 | `__fwSessionAutoRefreshInstalled` |
| fwVisibleTimers | 160–206 | — |
| fwPressHold | 214–301 | `__fwCreatePressHold` |
| fwScaleBoot | 14765–14814 | — |
| providerHelpScript | 14991–15033 | — |
| chatContextScript | 15247–15289 | — |
| paceGoalScript | 21021–21021 | — |
| fwAiRoutingScript | 21022–21435 | `__fwAiRoutingNotify` |
| fwReviewProcessScript | 21474–21474 | — |
| fwW4ControlsSuite | 44330–45736 | — |
| fwTokenEconChartsScript | 45805–46327 | — |
| fwUxW2Script | 46328–48263 | `__fwResetSection`, `__fwResetSectionKeys` |
| fwUx5Script | 48264–48874 | — |
| fwUxW3Script | 48981–48981 | — |
| fwUxW4Script | 48984–50435 | `__fwRunNativeSchedule`, `__fwW4` |
| fwRagVisualScript | 51072–52263 | `__fwLastLiveRag` |
| fwW5Script | 52264–54534 | `__fw5PulseOn` |
| fwNotifyBubblePrefs | 54536–54536 | — |
| fwProjectsOverhaulScript | 54539–56247 | `__fwHasOpenOverlay`, `__fwPullToRefreshInstalled` |
| fwUxPolishWaveScript | 56250–56682 | `__fwExtractVisualSpec`, `__fwIsSafeMediaUrl`, `__fwIsValidThreadLinkId`, `__fwLoadSandboxedVisual`, `__fwSyncGuideDismissState` |
| fwSubThreadStatus | 56727–56855 | — |
| fwThreadInspectorScript | 56856–59227 | `__fwAdhocFetchEpoch`, `__fwAllAdhocThreads`, `__fwAllDelegates`, `__fwColabRuntime`, `__fwFetchSubs`, `__fwHandleMenuBack`, `__fwLastCoachLoop`, `__fwOpenSubagentInspector`, `__fwOrchSubagents`, `__fwProviderCardHold`, `__fwSetOrchThreadsMinimized` |
| fwImportExportScript | 59363–59969 | — |
| fwTourScript | 60049–61033 | — |
| fwScaleControls | 61034–61117 | — |
| fwModelSheetScript | 61239–61239 | `__fwExplicitComposerTarget`, `__fwRefreshModelSheet` |
| fwVizGuideAndPmFlowScript | 61244–61742 | — |
| fwPinnedBlocksScript | 61745–61745 | — |
| fwMainChatT3DrawersScript | 61748–62200 | `__fwLoadRightFiles`, `__fwLoadRightGit` |
| fwClarifyFlowScript | 62203–62203 | — |
| fwProjectCreateScript | 62231–62231 | `__fwPromptRouting` |
| fwDefaultOverviewSpecScript | 62307–62307 | — |
| fwOrbisUxFixesScript | 62425–62425 | — |
| fwSafeAttachMenuScript | 62624–62624 | — |
| fwModeTailoredComposerScript | 62625–62701 | — |
| fwT3MarkdownRendererScript | 62704–62858 | — |
| fwSteerQueueScript | 62860–63327 | `__fwSteerQueue`, `__fwSteerQueueMode`, `__fwSteerQueuePref` |
| mainConsoleRouteScript | 63357–63433 | `__fwMainConsoleRoute` |
| sideChatScript | 63435–63591 | `__fwSideChat` |
| fwFleetMeshScript | 63596–64227 | — |
| fwWebviewQuickWinsScript | 69079–69079 | `__fwRenderDrawerButton`, `__fwSetDesktopSidebarCollapsed` |
| fwOrchThinkingPipelineScript | 69084–69084 | `__fwRefreshOrchPipeline`, `__fwSyncFloatingAgentPill` |
| fwServerOrigins | 69115–69135 | — |
| fwWaveDEControlsScript | 69136–69632 | — |
| fwWaveABCLogoScript | 69714–72949 | `__fwRefreshVectorCatalog` |
| fwCustomConfigScript | 72989–73878 | `__fwOpenCustomConfigModal`, `__fwRenderCustomConfigs` |
| fwAutoModePr4UiScript | 73960–74410 | `__fwAutoModePr4Wired` |
| fwUiPolishPass2Script | 75445–75522 | `__fwUiPolishPass2Wired` |
| fwOrbisTraceOrbitScript | 75525–79031 | — |
| fwPass3OrbitTimelineScript | 79034–80335 | `__fwFlushOfflinePrompts`, `__fwIsConnectionOffline`, `__fwPass3OrbitTimelineWired`, `__fwPendingOfflinePrompts`, `__fwQueueOfflinePrompt`, `__fwTailscaleOffline` |
| fwPass4PhonePolishScript | 80337–80445 | — |
| fwFinalBootRevealScript | 80446–80470 | — |
| fwToolsMicAttach20261210Script | 80629–80629 | `__fwSaveBacklogOn` |
| fwMessageBubbles | 80789–80923 | `__fwMessageBubblePoll` |
| pqTlsSettings | 80924–80964 | — |
| fwPhoneSettings20261210 | 80965–81082 | — |
| fwDesktopDrawersResizerScript | 81141–81310 | `__fwResetDrawerWidths` |
| fwPolishBatch10Items20261210Script | 81313–81379 | `__fwSyncScrollBottomBtn` |
| fwHeaderAndGesturesPolish20261210Script | 81382–81382 | — |
| fwFourItemMicropass20261210Script | 81491–81557 | — |
| fwOrbisKpiCompactObserver20261210 | 81560–81580 | — |
| fwEightItemPolish20261210Script | 81583–81583 | `__fwSyncCompactChatsBubble` |
| studioWallpaperControls | 81815–81839 | — |
| fwLiveWallpaper20261210Script | 81840–82585 | — |
| fwAutoReloadWatcher | 82586–82657 | — |
| fwT3VisualsAndSecretsScript | 82658–82658 | `__fwPollPendingSecrets` |
| orchReplyDisclosure | 82707–82820 | — |
| userCoreEditor | 82821–82946 | — |
| environmentProfiles | 83173–83292 | — |
| fwSettingsSearchScript | 83294–83324 | — |
| fwParallelLanesScript | 83326–83457 | — |
| fwAgentRulesEditorScript | 83466–83466 | — |

### Settings groups

| Label | First line |
| --- | --- |
| Reply defaults | 17890 |
| App & Connection | 17911 |
| Experience Presets | 17971 |
| Overview Blocks | 18060 |
| Subscription Optimization | 18070 |
| File Visibility & Access | 18097 |
| Quick Jump & Live Commands | 18122 |
| Phone Settings | 18136 |
| T3 Code | 18201 |
| Interface Style | 18210 |
| Font Size | 18233 |
| Menu Size | 18248 |
| Theme studio | 18262 |
| Theme Presets | 18288 |
| Vibe a Theme | 18331 |
| Backgrounds & Local Wallpaper | 18360 |
| Live Background & Wallpaper | 18394 |
| Custom Color Pickers | 18438 |
| Saved Themes | 18457 |
| Built-in SVG Avatars (Zero External URLs) | 18478 |
| Universal Providers (+ Add Any Provider) | 18511 |
| Providers & Models | 18608 |
| Custom Harnesses | 18620 |
| Polymath Packs | 18647 |
| FW Review Process | 18664 |
| Provider & Compute Blocks | 18686 |
| Main Console | 18856 |
| Model Drift | 18878 |
| PR Watch & CI Logs | 18879 |
| Default Text-Gen / Local Model | 18881 |
| Orbis Display & Nodes | 18906 |
| Orbis Ring Order | 18936 |
| User Cores | 18997 |
| Install / Connect Your Own Core | 19016 |
| RAG Engine Type | 19058 |
| Improvement & 24/7 Autopilot Loops | 19082 |
| Safety & Hooks | 19103 |
| Hook Timers & Custom Scripts | 19179 |
| Live Subsystem JSON Inspector | 19216 |
| Pro Operator Envelope | 19235 |
| Auto Task Delegation | 19399 |
| Customizability Prompt | 19436 |
| Diagnostics & Reset | 19453 |
| Guide & Help | 19470 |
| License & Build | 19488 |
| Model + Effort Routing | 21292 |
| Engine Limits & Refill | 48094 |
| Pro Routing Rules | 48118 |
| Quick Connect | 48662 |
| Per-Provider Granularity | 48667 |
| Import & Export | 59946 |
| Reset Layout (Per Page) | 68544 |
| Drawer Swipes | 68683 |
| Auto Mode Policy & Routing Matrix | 74086 |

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

`__fwPollPendingSecrets`, `__fwPromptRouting`, `__fwProviderCardHold`, `__fwPullToRefreshInstalled`, `__fwQueueOfflinePrompt`, `__fwReadT3Subs`, `__fwRecordFinishedThread`, `__fwRecordLocalThreadMessage`

`__fwRefreshChatThreadsList`, `__fwRefreshColabStatus`, `__fwRefreshFallbackCatalog`, `__fwRefreshInbox`, `__fwRefreshModelSheet`, `__fwRefreshOrchPipeline`, `__fwRefreshSideChats`, `__fwRefreshSidebarWorkers`

`__fwRefreshSubsConsole`, `__fwRefreshVectorCatalog`, `__fwRegisterAdhocThread`, `__fwReloadModelCatalog`, `__fwRenderColabControlsHtml`, `__fwRenderCustomConfigs`, `__fwRenderDrawerButton`, `__fwReplyT3`

`__fwResetDrawerWidths`, `__fwResetSection`, `__fwResetSectionKeys`, `__fwRestorePollUiState`, `__fwRestoringPollUiState`, `__fwRunNativeSchedule`, `__fwSafetyHooksPanel`, `__fwSaveBacklogOn`

`__fwSavedMainConsoleHtml`, `__fwSelectRightDrawerTab`, `__fwSessionAutoRefreshInstalled`, `__fwSetComposerTarget`, `__fwSetDesktopSidebarCollapsed`, `__fwSetOrchThreadsMinimized`, `__fwShowOlderEphemeralThreads`, `__fwSideChat`

`__fwSteerQueue`, `__fwSteerQueueMode`, `__fwSteerQueuePref`, `__fwStopColabWatch`, `__fwSuppressToggleUntilMs`, `__fwSwipeAxisLock`, `__fwSyncAdhocThreads`, `__fwSyncCompactChatsBubble`

`__fwSyncComposerButtons`, `__fwSyncFloatingAgentPill`, `__fwSyncGuideDismissState`, `__fwSyncOrchTargetFromComposer`, `__fwSyncScrollBottomBtn`, `__fwT3Agents`, `__fwTailscaleOffline`, `__fwThreadClearEpoch`

`__fwToggleRightDrawer`, `__fwUiPolishPass2Wired`, `__fwW4`, `__fwWatchColabStart`, `__fwWorkingTurns`

## Desktop (Tauri) & Android/Mobile Shells

- Desktop starts at `desktop/src/main.tsx` → `App.tsx`. Top-level directories include `__tests__`, `components`, `generated`, `panelWorkbench`, `styles`, `timeline`.
- Native entry at `desktop/src-tauri/src/main.rs`. Follow `lib.rs` and `daemon_client.rs` for daemon calls.
- Android APK build entrypoints include `android/build_apk.py`, `android/fw-app/build_fw_apk.py`. Each shell has its own AndroidManifest.xml.
- The iOS WebView shell starts at `ios/FleetWatchApp/Sources/FleetWatchApp.swift` and embeds the web UI in WKWebView.
- Expo Mobile starts at `mobile/index.ts` → `mobile/src/App.tsx`. Build profiles live in `mobile/eas.json`.

## RAG & Storage Architecture

| Relative state location | Responsibility |
| --- | --- |
| `config.json` | The daemon_rag_sync section controls the opt-in incremental ticker. |
| `daemon/local-api.json` | Local connection discovery. Keep its contents private. |
| `index/symbols.sqlite3` | Registered roots, files, symbols and FTS5 search. |
| `index/docs.sqlite3` | Document chunks and lexical lookup. Private project memories use a separate table in this database. |

1. `rag_indexer.rs` scans registered roots. `rag_indexer/purge.rs` removes withdrawn documents and unused managed vectors. Check `GET /v1/rag/sync` for progress and skipped ticks.
2. `rag_sqlite.rs` reads the SQLite indexes. Keep WAL and shared-memory sidecars with a live database.
3. `rag_vector_provider.rs` handles vector retrieval. A local loopback embedder supplies query vectors for compact int8 shard search.
4. `dynamic_rag.rs` combines ranked candidates with reciprocal rank fusion (RRF) in hybrid mode. `fw-core/src/rag_compact.rs` defines the compact format.

## Test Suites & CI Verification Gates

| Scope | Discovery or command |
| --- | --- |
| Rust workspace | `cargo test --manifest-path rust/Cargo.toml --workspace --locked` |
| Web | 78 files matching `tests/*.test.*` |
| Android web settings | `tests/fw_android/phone_settings.test.js` is counted separately from Web. |
| Live daemon E2E | `tests/test_live_daemon_regression.py` starts a built `fw-daemon` on a loopback port with a temporary state directory and checks the HTTP and dashboard contract |
| Desktop | 162 files matching `desktop/src/**/*.test.*` |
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
