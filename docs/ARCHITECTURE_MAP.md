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
    Router --> Pacing["Never hold / slow / auto - slow admits one worker on an idle host, auto follows pace and host load"]
    Router --> Providers["External / local providers · Claude / Codex / Gemini (AGY) / Qwen4 / Bonsai / Colab"]
    Bridge --> ClientCLI["T3 Code"]
```

The proxy is optional. Local clients can connect directly. The CLI and MCP server also read local state.

## Rust Workspace Crates & Binaries

Paths are relative to each `rust/crates/<crate>/src/`. Module counts exclude main and lib roots.
Line counts include inline tests.

| Crate | Targets | Module files | Entry points and largest sources (lines) |
| --- | --- | --- | --- |
| fw-cli | `lib fw_cli`, `bin fleet-watch` | 26 | `lib.rs (1146)`, `main.rs (15)`, `doctor.rs (2061)`, `providers.rs (1184)`, `path_safety.rs (1003)` |
| fw-contract | `lib fw_contract` | 24 | `lib.rs (352)`, `thread_api.rs (749)`, `work.rs (705)`, `delegation_contract.rs (545)` |
| fw-core | `lib fw_core` | 110 | `lib.rs (74)`, `maximize_usage.rs (2906)`, `standalone_cutover.rs (2155)`, `rag_compact.rs (2133)` |
| fw-daemon | `lib fw_daemon`, `bin fw-daemon`, `bin fw-golden`, `bin fw-golden-worker` | 1059 | `lib.rs (184)`, `main.rs (534)`, `web_host_routes.rs (10432)`, `http.rs (9988)`, `rag_sqlite.rs (2932)` |
| fw-hooks | `lib fw_hooks`, `bin fw-hook-shim` | 42 | `lib.rs (32)`, `main.rs (135)`, `team_gate.rs (2514)`, `handoff_snapshot.rs (2155)`, `core_compat/storage.rs (1599)` |
| fw-mcp | `lib fw_mcp`, `bin fw-mcp` | 68 | `lib.rs (47)`, `main.rs (297)`, `tools/team_gate.rs (1807)`, `tools/delegate_tools.rs (1578)`, `tools/usage_history.rs (1434)` |
| fw-meters | `lib fw_meters` | 23 | `lib.rs (41)`, `process.rs (841)`, `ledger.rs (767)`, `meter.rs (647)` |

## Daemon HTTP API Surface

Start at `fw-daemon/src/http.rs` for dispatch and `web_host_routes.rs` for web handlers.
The table follows `http/resource_lookup.rs`, `http/method_policy.rs`, browser auth and the
desktop, experiment, model drift, review profile and custom core handlers. It covers
the /v1 and /api namespaces, including aliases. Braces mark dynamic segments.
The typed OpenAPI contract covers a subset of these operations.
Webhook URL redaction in `webhook_triggers.rs` recognizes /v1/hooks/.
These formats are listed separately from HTTP dispatch.
Check each handler for access rules and accepted parameter values.
`GET /v1/events/stream` uses server-sent events (SSE). WebSocket references in the web host
concern upstream connections.

**68 API families / 283 paths / 368 operations**. Each operation pairs a method with a path template. HEAD is excluded. Single-segment paths share the namespace's root family.

| Family | Path | Methods |
| --- | --- | --- |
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
| /v1/(root) | `/v1/doctor` | GET |
| /v1/(root) | `/v1/estop` | DELETE, GET, POST |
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
| /v1/(root) | `/v1/messages` | GET, POST |
| /v1/(root) | `/v1/models` | GET |
| /v1/(root) | `/v1/pacing` | GET |
| /v1/(root) | `/v1/pack-removals` | GET, POST |
| /v1/(root) | `/v1/packs` | GET, POST |
| /v1/(root) | `/v1/peers` | GET, POST |
| /v1/(root) | `/v1/projects` | GET, POST |
| /v1/(root) | `/v1/prompt` | POST |
| /v1/(root) | `/v1/providers` | GET |
| /v1/(root) | `/v1/prs` | GET |
| /v1/(root) | `/v1/ready` | GET |
| /v1/(root) | `/v1/review-process` | GET, PUT |
| /v1/(root) | `/v1/reviews` | POST |
| /v1/(root) | `/v1/runtime-requests` | GET, POST |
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
| /v1/(root) | `/v1/x-watch` | GET, PATCH |
| /v1/adhoc | `/v1/adhoc/{id}` | DELETE, GET |
| /v1/approvals | `/v1/approvals/{id}/decide` | POST |
| /v1/auth | `/v1/auth/init` | POST |
| /v1/auth | `/v1/auth/login` | POST |
| /v1/auth | `/v1/auth/logout` | POST |
| /v1/auth | `/v1/auth/reset` | POST |
| /v1/auth | `/v1/auth/status` | GET |
| /v1/auto | `/v1/auto/classify` | POST |
| /v1/auto | `/v1/auto/policy` | GET, PUT |
| /v1/backlog | `/v1/backlog/bookmarks` | GET, PUT |
| /v1/backlog | `/v1/backlog/claim-next` | POST |
| /v1/backlog | `/v1/backlog/split-slice` | POST |
| /v1/backlog | `/v1/backlog/status-summary` | GET |
| /v1/backlog | `/v1/backlog/{id}/claim` | POST |
| /v1/backlog | `/v1/backlog/{id}/close` | POST |
| /v1/backlog | `/v1/backlog/{id}/complete` | POST |
| /v1/backlog | `/v1/backlog/{id}/heartbeat` | POST |
| /v1/backlog | `/v1/backlog/{id}/release` | POST |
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
| /v1/hooks | `/v1/hooks/health` | GET |
| /v1/hooks | `/v1/hooks/pretool-rules` | GET, PUT |
| /v1/hooks | `/v1/hooks/repair` | POST |
| /v1/hooks | `/v1/hooks/safety` | POST |
| /v1/hooks | `/v1/hooks/write-scan` | GET, PUT |
| /v1/import | `/v1/import/service` | POST |
| /v1/integrations | `/v1/integrations/t3` | GET |
| /v1/integrations | `/v1/integrations/t3/attachments/{id}` | GET |
| /v1/integrations | `/v1/integrations/t3/outputs` | GET |
| /v1/integrations | `/v1/integrations/t3/quota-source` | GET |
| /v1/integrations | `/v1/integrations/t3/threads` | GET, POST |
| /v1/integrations | `/v1/integrations/t3/threads/{id}` | GET |
| /v1/integrations | `/v1/integrations/t3/threads/{id}/messages/{message_id}` | GET |
| /v1/integrations | `/v1/integrations/t3/threads/{id}/send` | POST |
| /v1/license | `/v1/license/import` | POST |
| /v1/local-llm | `/v1/local-llm/config` | PUT |
| /v1/local-llm | `/v1/local-llm/start` | POST |
| /v1/local-llm | `/v1/local-llm/status` | GET |
| /v1/local-llm | `/v1/local-llm/stop` | POST |
| /v1/loops | `/v1/loops/catalog` | GET |
| /v1/loops | `/v1/loops/toggle` | POST |
| /v1/mcp | `/v1/mcp/servers` | POST |
| /v1/mcp | `/v1/mcp/servers/{id}` | DELETE, PATCH |
| /v1/media | `/v1/media/local` | GET |
| /v1/memory-files | `/v1/memory-files/{id}` | GET, PUT |
| /v1/messages | `/v1/messages/dead-targets` | GET |
| /v1/messages | `/v1/messages/dead-targets/clear` | POST |
| /v1/messages | `/v1/messages/deliveries` | GET |
| /v1/messages | `/v1/messages/deliveries/{id}/discard` | POST |
| /v1/messages | `/v1/messages/deliveries/{id}/replay` | POST |
| /v1/messages | `/v1/messages/loop-guard` | GET, PUT |
| /v1/messages | `/v1/messages/{id}/ack` | POST |
| /v1/models | `/v1/models/catalog` | GET |
| /v1/models | `/v1/models/drift` | GET |
| /v1/models | `/v1/models/drift/config` | PATCH |
| /v1/models | `/v1/models/drift/outcome` | POST |
| /v1/models | `/v1/models/probe` | POST |
| /v1/models | `/v1/models/refresh` | POST |
| /v1/models | `/v1/models/registry` | GET, POST |
| /v1/models | `/v1/models/registry/probe` | POST |
| /v1/models | `/v1/models/registry/{id}` | DELETE, PUT |
| /v1/pack-removals | `/v1/pack-removals/{id}` | DELETE |
| /v1/packs | `/v1/packs/{id}` | DELETE, PUT |
| /v1/packs | `/v1/packs/{id}/export` | POST |
| /v1/packs | `/v1/packs/{id}/waivers` | PUT |
| /v1/pairing | `/v1/pairing/approve` | POST |
| /v1/pairing | `/v1/pairing/begin` | POST |
| /v1/pairing | `/v1/pairing/disconnect` | POST |
| /v1/pairing | `/v1/pairing/sessions` | GET |
| /v1/peers | `/v1/peers/pairing-code` | POST |
| /v1/preview | `/v1/preview/html/validate` | POST |
| /v1/preview | `/v1/preview/open` | POST |
| /v1/preview | `/v1/preview/screenshot` | POST |
| /v1/preview | `/v1/preview/status` | GET |
| /v1/projects | `/v1/projects/{id}` | DELETE, GET, PATCH |
| /v1/projects | `/v1/projects/{id}/design-doc` | GET, POST, PUT |
| /v1/projects | `/v1/projects/{id}/rules` | GET |
| /v1/projects | `/v1/projects/{project_id}/memory` | GET, POST |
| /v1/projects | `/v1/projects/{project_id}/memory/{id}` | DELETE, PATCH |
| /v1/prompt | `/v1/prompt/budget` | GET |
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
| /v1/prs | `/v1/prs/links` | POST |
| /v1/prs | `/v1/prs/links/{id}` | DELETE |
| /v1/prs | `/v1/prs/settings` | PUT |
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
| /v1/review-process | `/v1/review-process/commit` | POST |
| /v1/review-process | `/v1/review-process/profiles` | POST |
| /v1/review-process | `/v1/review-process/profiles/{id}` | DELETE, PUT |
| /v1/review-process | `/v1/review-process/receipts/{id}` | GET |
| /v1/review-process | `/v1/review-process/reveal` | POST |
| /v1/reviews | `/v1/reviews/{id}` | GET |
| /v1/runtime-requests | `/v1/runtime-requests/{id}/cancel` | POST |
| /v1/runtime-requests | `/v1/runtime-requests/{id}/consume` | POST |
| /v1/schedules | `/v1/schedules/blueprints` | GET, POST |
| /v1/schedules | `/v1/schedules/blueprints/{id}` | DELETE, PUT |
| /v1/schedules | `/v1/schedules/blueprints/{id}/instantiate` | POST |
| /v1/schedules | `/v1/schedules/incidents` | GET |
| /v1/schedules | `/v1/schedules/incidents/{id}` | PATCH |
| /v1/schedules | `/v1/schedules/preview` | POST |
| /v1/schedules | `/v1/schedules/{id}` | DELETE, GET, PATCH |
| /v1/schedules | `/v1/schedules/{id}/notepad` | DELETE, GET, PUT |
| /v1/schedules | `/v1/schedules/{id}/run` | POST |
| /v1/schedules | `/v1/schedules/{id}/runs/{run}/artifact` | GET |
| /v1/secrets | `/v1/secrets/pending` | GET |
| /v1/secrets | `/v1/secrets/request` | POST |
| /v1/secrets | `/v1/secrets/{id}/cancel` | POST |
| /v1/secrets | `/v1/secrets/{id}/consume` | POST |
| /v1/secrets | `/v1/secrets/{id}/submit` | POST |
| /v1/slot-refill | `/v1/slot-refill/pools` | GET |
| /v1/standalone | `/v1/standalone/cutover` | GET |
| /v1/tailscale | `/v1/tailscale/status` | GET |
| /v1/team | `/v1/team/invite` | POST |
| /v1/team | `/v1/team/role` | POST |
| /v1/team | `/v1/team/roster` | GET |
| /v1/telemetry | `/v1/telemetry/resources` | GET |
| /v1/threads | `/v1/threads/import-handoff` | POST |
| /v1/threads | `/v1/threads/{id}` | DELETE, GET, PATCH |
| /v1/threads | `/v1/threads/{id}/archive` | POST |
| /v1/threads | `/v1/threads/{id}/bookmark` | GET, POST |
| /v1/threads | `/v1/threads/{id}/clear` | POST |
| /v1/threads | `/v1/threads/{id}/handoff` | POST |
| /v1/threads | `/v1/threads/{id}/health` | GET |
| /v1/threads | `/v1/threads/{id}/interrupt` | POST |
| /v1/threads | `/v1/threads/{id}/lifecycle/evaluate` | POST |
| /v1/threads | `/v1/threads/{id}/messages` | POST |
| /v1/threads | `/v1/threads/{id}/profile` | GET, PATCH |
| /v1/threads | `/v1/threads/{id}/restore` | POST |
| /v1/threads | `/v1/threads/{id}/tail` | GET |
| /v1/token-efficiency | `/v1/token-efficiency/apply` | POST |
| /v1/token-efficiency | `/v1/token-efficiency/rollback` | POST |
| /v1/token-efficiency | `/v1/token-efficiency/status` | GET |
| /v1/turns | `/v1/turns/events` | GET |
| /v1/turns | `/v1/turns/settlement` | GET |
| /v1/ui | `/v1/ui/theme` | GET, PATCH |
| /v1/updater | `/v1/updater/check` | POST |
| /v1/updater | `/v1/updater/remove` | POST |
| /v1/updater | `/v1/updater/restart-cancel` | POST |
| /v1/updater | `/v1/updater/restart-force` | POST |
| /v1/updater | `/v1/updater/restart-when-idle` | POST |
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
| fleet-watch | fw-cli/src/main.rs → lib.rs | `version`, `status`, `pace`, `watch`, `providers`, `license`, `update`, `diagnostics`, `auth`, `demo`, `doctor`, `token-efficiency`, `hooks`, `harness`, `ops`, `backlog`, `compact-output` |
| fw-daemon | fw-daemon/src/main.rs | `--apply-update`, `--background-run`, `--bundle`, `--config`, `--deadline-s`, `--demo`, `--doctor`, `--install-dir`, `--install-service`, `--json`, `--no-task`, `--port`, `--recover-update`, `--relaunch-after`, `--reset-update-rollbacks`, `--restart-when-idle`, `--run`, `--shared-state`, `--skill-dir`, `--staging`, `--start`, `--state-dir`, `--status`, `--stop`, `--version`, `--web`, `--web-index` |
| fw-mcp | fw-mcp/src/main.rs | `--agent`, `--collab-file`, `--compact-default`, `--defer-tools`, `--help`, `--keep-delivery-receipts`, `--keep-empty-metadata`, `--max-line-bytes`, `--max-output-bytes`, `--max-tool-text-bytes`, `--omit-empty-metadata`, `--queue-file`, `--server-name`, `--skill-dir`, `--sources-config`, `--tool-profile`, `--version` |

| Module under fw-mcp/src/tools | Tools (some configuration-dependent) |
| --- | --- |
| backlog_tools.rs | `backlog_claim`, `backlog_claim_next`, `backlog_complete`, `backlog_heartbeat`, `backlog_release` |
| collab_tools.rs | `collab_fetch`, `collab_headers`, `collab_post`, `collab_read`, `collab_status`, `roster_status` |
| delegate_tools.rs | `delegate_task`, `project_rules`, `task_cancel`, `task_list`, `task_status` |
| device_tools.rs | `device_action`, `device_list`, `device_screenshot` |
| dispatch_evaluate.rs | `dispatch_evaluate` |
| dispatch_t3.rs | `dispatch_t3` |
| environment_link.rs | `environment_link` |
| html_render_tools.rs | `html_preview`, `html_render` |
| lesson_tools.rs | `lesson_get`, `lesson_list`, `lesson_match`, `lesson_propose`, `lesson_search`, `lesson_status`, `lesson_verify` |
| mcp_manager_tools.rs | `mcp_server_update` |
| message_tools.rs | `message_ack`, `message_poll`, `message_send` |
| orchestrator_tools.rs | `orchestrator_capabilities` |
| pace_status.rs | `pace_status` |
| pr_tools.rs | `ci_logs`, `ci_rerun`, `link_pull_request`, `pr_list`, `pr_unwatch`, `pr_watch`, `unlink_pull_request`, `unwatch_pull_request`, `watch_pull_request` |
| preview_tools.rs | `preview_open`, `preview_screenshot`, `preview_status` |
| project_memory.rs | `project_memory_delete`, `project_memory_list`, `project_memory_upsert` |
| queue_status.rs | `queue_status` |
| rag_document.rs | `rag_document` |
| rag_search.rs | `rag_search` |
| schedule_tools.rs | `schedule_delete`, `schedule_list`, `schedule_notepad`, `schedule_task` |
| secret_tools.rs | `request_secret` |
| team_gate.rs | `team_gate` |
| theme_tools.rs | `theme_set` |
| thread_tools.rs | `create_threads`, `thread_interrupt`, `thread_launch`, `thread_list`, `thread_organize`, `thread_read`, `thread_send` |
| usage_history.rs | `usage_history` |
| usage_status.rs | `usage_status` |
| worktree_tools.rs | `worktree_create`, `worktree_list`, `worktree_remove` |

## Web UI Architecture

`web/index.html` uses one-based line numbers below. Search by ID after local edits.

Tab IDs (first button, Orbis uses the constellation ID) · `chats L15376`, `project L15377`, `constellation L15378`, `monitor L15387`, `fleet L15388`

### Dashboard assets in document order

`assets/boot_requests.js`, `assets/connect_guide.js`, `assets/state_classes.js`, `assets/peer_nodes.js`, `assets/project_pools.js`, `assets/pace_goal.js`, `assets/generated/pacing-modes.js`, `assets/ai_routing.js`, `assets/backlog_panel.js`, `assets/oss_onboarding.js`, `assets/peer_failover.js`, `assets/connect_onboarding.js`, `assets/runtime_approvals.js`, `assets/pairing_approval.js`, `assets/onboarding_cards.js`, `assets/auth_init_card.js`, `assets/chat_execution.js`, `assets/chat_viewport.js`, `assets/thread_transcript.js`, `assets/t3_sent_badges.js`, `assets/subthreads_tray.js`, `assets/thread_pages.js`, `assets/event_stream_cursor.js`, `assets/delegate_events.js`, `assets/schedule-compute.js`, `assets/dispatch_preview.js`, `assets/schedule-run.js`, `assets/schedule-state.js`, `assets/thread_documents.js`, `assets/thread_media.js`, `assets/rich_text_markdown.js`, `assets/model_catalog_panel.js`, `assets/operator_panel.js`, `assets/model_drift_panel.js`, `assets/pr_watch_panel.js`, `assets/prompt_budget_panel.js`, `assets/automation_blueprints.js`, `assets/schedule_incidents.js`, `assets/memory_pressure_banner.js`, `assets/x_watch_panel.js`, `assets/restart_panel.js`, `assets/gpu_memory.js`, `assets/write_scan_panel.js`, `assets/pack_provenance.js`, `assets/turn_events_panel.js`, `assets/context_lifecycle_panel.js`, `assets/host_labels.js`, `assets/thread_main_model.js`, `assets/thread_mailbox_panel.js`, `assets/review_process_ui.js`, `assets/mcp_servers_panel.js`, `assets/fleet_graph.js`, `assets/fleet_visualizer.js`, `assets/notify_bubble_prefs.js`, `assets/project_memory_panel.js`, `assets/project_orchestrator.js`, `assets/model_sheet_catalog.js`, `assets/model_sheet_gestures.js`, `assets/model_sheet.js`, `assets/pinned_blocks.js`, `assets/clarify_flow.js`, `assets/project_overview.js`, `assets/project_create.js`, `assets/default_overview.js`, `assets/orbis_ux_fixes.js`, `assets/safe_attach_menu.js`, `assets/collapsible_bottom_nav.js`, `assets/webview_quick_wins.js`, `assets/slash_score.js`, `assets/command_palette.js`, `assets/orch_thinking_pipeline.js`, `assets/tools_mic_attach.js`, `assets/header_and_gestures_polish.js`, `assets/eight_item_polish.js`, `assets/settings_sections.js`, `assets/t3_visuals_and_secrets.js`, `assets/monitor_visibility_gate.js`, `assets/delivery_panel.js`, `assets/ops_panels.js`, `assets/safety_hooks_panel.js`, `assets/estop_banner.js`, `assets/chats_delegate_recovery.js`, `assets/settings_persistence_bridge.js`, `assets/customizability_router.js`, `assets/hooks_loops_controller.js`, `assets/runtime_badges.js`, `assets/agent_rules_editor.js`, `assets/safety_guardrails_panel.js`, `assets/t3_text_threads.js`, `assets/ui_theme_sync.js`, `assets/remote_access_status.js`

### Named scripts

| Script ID | Inclusive lines | Direct window assignments |
| --- | --- | --- |
| fwNetwork | 28–227 | `__fwSessionAutoRefreshInstalled` |
| fwVisibleTimers | 230–307 | — |
| fwPressHold | 315–402 | `__fwCreatePressHold` |
| fwScaleBoot | 15052–15101 | — |
| providerHelpScript | 15298–15340 | — |
| chatContextScript | 15554–15596 | — |
| paceGoalScript | 21725–21725 | — |
| fwPacingModesScript | 21726–21726 | — |
| fwAiRoutingScript | 21727–21727 | `__fwAiRoutingNotify` |
| fwReviewProcessScript | 21795–21795 | — |
| fwMcpServersScript | 21796–21796 | — |
| fwW4ControlsSuite | 46139–47616 | — |
| fwTokenEconChartsScript | 47685–48300 | — |
| fwUxW2Script | 48301–50288 | `__fwResetSection`, `__fwResetSectionKeys` |
| fwUx5Script | 50289–50947 | — |
| fwUxW3Script | 51060–51060 | — |
| fwUxW4Script | 51063–52554 | `__fwRefreshScheduleModels`, `__fwRunNativeSchedule`, `__fwW4` |
| fwRagVisualScript | 53191–54382 | `__fwLastLiveRag` |
| fwW5Script | 54383–56658 | `__fw5PulseOn` |
| fwNotifyBubblePrefs | 56660–56660 | — |
| fwProjectsOverhaulScript | 56664–58678 | `__fwHasOpenOverlay`, `__fwPullToRefreshInstalled` |
| fwUxPolishWaveScript | 58681–59193 | `__fwBuildSandboxedSrcdoc`, `__fwCreateSandboxedVisualCardEl`, `__fwExtractVisualSpec`, `__fwIsSafeMediaUrl`, `__fwIsValidThreadLinkId`, `__fwLoadSandboxedVisual`, `__fwMediaImageSource`, `__fwSyncGuideDismissState` |
| fwSubThreadStatus | 59238–59373 | — |
| fwThreadInspectorScript | 59374–61709 | `__fwAdhocFetchEpoch`, `__fwAllAdhocThreads`, `__fwAllDelegates`, `__fwColabRuntime`, `__fwFetchSubs`, `__fwHandleMenuBack`, `__fwLastCoachLoop`, `__fwOpenSubagentInspector`, `__fwOrchSubagents`, `__fwProviderCardHold`, `__fwRefreshOrchSubagentStrip`, `__fwSetOrchThreadsMinimized` |
| fwImportExportScript | 61845–62451 | — |
| fwTourScript | 62531–63516 | — |
| fwScaleControls | 63517–63600 | — |
| fwModelSheetScript | 63735–63735 | `__fwExplicitComposerTarget`, `__fwRefreshModelSheet` |
| fwVizGuideAndPmFlowScript | 63740–64247 | — |
| fwPinnedBlocksScript | 64250–64250 | — |
| fwMainChatT3DrawersScript | 64253–64705 | `__fwLoadRightFiles`, `__fwLoadRightGit` |
| fwClarifyFlowScript | 64708–64708 | — |
| fwProjectCreateScript | 64736–64736 | `__fwPromptRouting` |
| fwDefaultOverviewSpecScript | 64812–64812 | — |
| fwOrbisUxFixesScript | 64926–64926 | — |
| fwSafeAttachMenuScript | 65125–65125 | — |
| fwModeTailoredComposerScript | 65126–65202 | — |
| fwT3MarkdownRendererScript | 65207–65400 | — |
| fwSteerQueueScript | 65402–66258 | `__fwSteerQueue`, `__fwSteerQueueMode`, `__fwSteerQueuePref` |
| mainConsoleRouteScript | 66288–66364 | `__fwMainConsoleRoute` |
| sideChatScript | 66366–66571 | `__fwSideChat` |
| fwFleetMeshScript | 66576–67175 | — |
| fwWebviewQuickWinsScript | 73430–73430 | `__fwLayerOccluded`, `__fwRenderDrawerButton`, `__fwSetDesktopSidebarCollapsed`, `__fwToggleLeftSidebar` |
| fwOrchThinkingPipelineScript | 73437–73437 | `__fwRefreshOrchPipeline`, `__fwSyncFloatingAgentPill` |
| fwServerOrigins | 73468–73488 | — |
| fwWaveDEControlsScript | 73489–73976 | — |
| fwWaveABCLogoScript | 74058–77355 | `__fwRefreshVectorCatalog` |
| fwCustomConfigScript | 77395–78570 | `__fwOpenCustomConfigModal`, `__fwRenderCustomConfigs` |
| fwAutoModePr4UiScript | 78659–79111 | `__fwAutoModePr4Wired`, `__fwRenderAdhocChips` |
| fwUiPolishPass2Script | 80157–80235 | `__fwUiPolishPass2Wired` |
| fwOrbisTraceOrbitScript | 80238–83854 | — |
| fwPass3OrbitTimelineScript | 83857–85385 | `__fwFlushOfflinePrompts`, `__fwIsConnectionOffline`, `__fwPass3OrbitTimelineWired`, `__fwPendingOfflinePrompts`, `__fwQueueOfflinePrompt`, `__fwTailscaleOffline` |
| fwPass4PhonePolishScript | 85387–85505 | — |
| fwFinalBootRevealScript | 85506–85530 | — |
| fwToolsMicAttach20261210Script | 85689–85689 | `__fwSaveBacklogOn` |
| fwMessageBubbles | 85849–85988 | `__fwMessageBubblePoll` |
| pqTlsSettings | 85989–86029 | — |
| fwPhoneSettings20261210 | 86030–86147 | — |
| fwDesktopDrawersResizerScript | 86206–86394 | `__fwResetDrawerWidths` |
| fwPolishBatch10Items20261210Script | 86397–86488 | `__fwSyncScrollBottomBtn` |
| fwHeaderAndGesturesPolish20261210Script | 86491–86491 | — |
| fwFourItemMicropass20261210Script | 86600–86683 | — |
| fwOrbisKpiCompactObserver20261210 | 86686–86706 | — |
| fwEightItemPolish20261210Script | 86709–86709 | `__fwSyncCompactChatsBubble` |
| fwSettingsSectionsScript | 86710–86710 | — |
| studioWallpaperControls | 86942–86966 | — |
| fwLiveWallpaper20261210Script | 86967–87712 | — |
| fwAutoReloadWatcher | 87713–87784 | — |
| fwT3VisualsAndSecretsScript | 87785–87785 | `__fwPollPendingSecrets` |
| orchReplyDisclosure | 87856–87991 | — |
| userCoreEditor | 87992–88130 | — |
| environmentProfiles | 88357–88476 | — |
| fwSettingsSearchScript | 88478–88526 | — |
| fwParallelLanesScript | 88528–88689 | — |
| fwAgentRulesEditorScript | 88700–88700 | — |
| fwRemoteAccessStatusScript | 88705–88705 | — |

### Settings groups

| Label | First line |
| --- | --- |
| Peer Nodes | 16210 |
| OSS reuse | 18274 |
| Experience Presets | 18286 |
| Reply defaults | 18379 |
| Subscription Optimization | 18401 |
| App & Connection | 18432 |
| Restart Daemon | 18493 |
| Login & Remote Access | 18498 |
| Overview Blocks | 18514 |
| File Visibility & Access | 18529 |
| Phone Settings | 18578 |
| Interface Style | 18647 |
| Theme Presets | 18671 |
| Font Size | 18736 |
| Menu Size | 18753 |
| Backgrounds & Local Wallpaper | 18769 |
| Built-in SVG Avatars (Zero External URLs) | 18813 |
| Theme Studio | 18844 |
| Vibe a Theme | 18877 |
| Custom Color Pickers | 18912 |
| Saved Themes | 18933 |
| Live Background & Wallpaper | 18951 |
| T3 Code | 18998 |
| Providers & Models | 19019 |
| Custom Harnesses | 19034 |
| MCP Servers | 19069 |
| Polymath Packs | 19120 |
| FW Review Process | 19144 |
| Main Console | 19187 |
| Model Drift | 19217 |
| PR Watch & CI Logs | 19218 |
| Prompt Budget | 19219 |
| Automation Blueprints | 19220 |
| Schedule Incidents | 19221 |
| Account Watch | 19222 |
| Write Scan Waivers | 19223 |
| Turn Events | 19224 |
| Context Lifecycle & Clear/Restore | 19225 |
| Thread Mailbox | 19226 |
| Default Text-Gen / Local Model | 19229 |
| Universal Providers (+ Add Any Provider) | 19251 |
| Orbis Display & Nodes | 19539 |
| Orbis Ring Order | 19571 |
| Auto Task Delegation | 19642 |
| Improvement & 24/7 Autopilot Loops | 19714 |
| RAG Engine Type | 19735 |
| Customizability Prompt | 19759 |
| User Cores | 19820 |
| Safety & Hooks | 19843 |
| Hook Timers & Custom Scripts | 19916 |
| Pro Operator Envelope | 19958 |
| Live Subsystem JSON Inspector | 20126 |
| Diagnostics & Reset | 20151 |
| Guide & Help | 20169 |
| License & Build | 20188 |
| Provider & Compute Blocks | 20245 |
| Install / Connect Your Own Core | 20307 |
| Quick Jump & Live Commands | 20354 |
| Model + Effort Routing | 21727 |
| Engine Limits & Refill | 50115 |
| Pro Routing Rules | 50139 |
| Quick Connect | 50727 |
| Per-Provider Granularity | 50732 |
| Import & Export | 62428 |
| Reset Layout (Per Page) | 72895 |
| Drawer Swipes | 73034 |
| Auto Mode Policy & Routing Matrix | 78785 |

### Global contracts

Direct assignments across all scripts, including anonymous blocks. Prefix each with `window.`.

`__fw5PulseOn`, `__fwActiveChatThreadId`, `__fwActivePromptId`, `__fwAdhocFetchEpoch`, `__fwAdoptWorkingTurn`, `__fwAiRoutingNotify`, `__fwAllAdhocThreads`, `__fwAllDelegates`

`__fwAllThreads`, `__fwApplyClearedThread`, `__fwApplyDesignTheme`, `__fwApplySuggestPromptsState`, `__fwApplyTheme`, `__fwAttachmentDraft`, `__fwAttachmentsUploading`, `__fwAutoModePr4Wired`

`__fwBindColabControls`, `__fwBootFailSafeTimer`, `__fwBootPrefs`, `__fwBootTab`, `__fwBuildSandboxedSrcdoc`, `__fwCapturePollUiState`, `__fwCloseLeftDrawer`, `__fwCloseRightDrawer`

`__fwColabActionBusy`, `__fwColabClearLockAction`, `__fwColabControlsInit`, `__fwColabPacingAt`, `__fwColabPacingCache`, `__fwColabPacingFetching`, `__fwColabRuntime`, `__fwColabSelectedTier`

`__fwColabStartAction`, `__fwColabStatusAt`, `__fwColabStatusFetching`, `__fwColabStatusGen`, `__fwColabStatusPromise`, `__fwColabStopAction`, `__fwColabTierUserPicked`, `__fwColabWatchEveryMs`

`__fwColabWatchMaxMs`, `__fwColabWatchTimer`, `__fwColabWatchToken`, `__fwCompactThreadLabel`, `__fwComposerIntent`, `__fwComposerSnapshot`, `__fwCreateChatEntry`, `__fwCreatePressHold`

`__fwCreateSandboxedVisualCardEl`, `__fwCurrentT3`, `__fwDelegateEventStream`, `__fwDrawerScheduledSort`, `__fwEngCopyDelegated`, `__fwEnsureConversationThread`, `__fwExplicitComposerTarget`, `__fwExtractVisualSpec`

`__fwFailedAttachmentRecoveries`, `__fwFailedAttachmentRecoveryBound`, `__fwFetchSubs`, `__fwFinishBoot`, `__fwFinishedThreads`, `__fwFlushOfflinePrompts`, `__fwFormatColabErr`, `__fwHandleMenuBack`

`__fwHandleNlModelRoute`, `__fwHasComposerAttachments`, `__fwHasOpenOverlay`, `__fwHooksLoopsController`, `__fwIsConnectionOffline`, `__fwIsSafeMediaUrl`, `__fwIsSlowConnection`, `__fwIsSuggestPromptsOn`

`__fwIsValidThreadLinkId`, `__fwLastCoachLoop`, `__fwLastEstopEvent`, `__fwLastLiveRag`, `__fwLastOrchStatus`, `__fwLastPromptText`, `__fwLastUserInteractionMs`, `__fwLayerOccluded`

`__fwLivePollEpoch`, `__fwLivePollEpochBound`, `__fwLiveSnapshot`, `__fwLoadChatThread`, `__fwLoadRightFiles`, `__fwLoadRightGit`, `__fwLoadSandboxedVisual`, `__fwMainConsoleRoute`

`__fwMarkLiveHeartbeat`, `__fwMediaImageSource`, `__fwMessageBubblePoll`, `__fwOnDelegateEvents`, `__fwOpenCustomConfigModal`, `__fwOpenLeftDrawer`, `__fwOpenRequestsPayload`, `__fwOpenRightDrawer`

`__fwOpenSidebarWorkersTab`, `__fwOpenSubagentInspector`, `__fwOrbDragging`, `__fwOrbit`, `__fwOrbitLastTraceKind`, `__fwOrbitTraceTs`, `__fwOrchAddEntry`, `__fwOrchDispatchPrompt`

`__fwOrchIsPreparingHere`, `__fwOrchIsRunning`, `__fwOrchIsRunningHere`, `__fwOrchPromptActive`, `__fwOrchRunningThreadId`, `__fwOrchSteer`, `__fwOrchSubagents`, `__fwParseNlModelRoute`

`__fwPass3OrbitTimelineWired`, `__fwPendingOfflinePrompts`, `__fwPollInteractionGraceMs`, `__fwPollPendingSecrets`, `__fwPromptRouting`, `__fwProviderCardHold`, `__fwPullToRefreshInstalled`, `__fwQueueOfflinePrompt`

`__fwReadT3Subs`, `__fwRecordFinishedThread`, `__fwRecordLocalThreadMessage`, `__fwRefreshAdhoc`, `__fwRefreshAppointment`, `__fwRefreshChatThreadsList`, `__fwRefreshColabStatus`, `__fwRefreshFallbackCatalog`

`__fwRefreshInbox`, `__fwRefreshModelSheet`, `__fwRefreshOrchPipeline`, `__fwRefreshOrchSubagentStrip`, `__fwRefreshScheduleModels`, `__fwRefreshSidebarWorkers`, `__fwRefreshSubsConsole`, `__fwRefreshVectorCatalog`

`__fwRegisterAdhocThread`, `__fwRegisterOptimisticSideChat`, `__fwReleaseAttachments`, `__fwReloadModelCatalog`, `__fwRenderAdhocChips`, `__fwRenderColabControlsHtml`, `__fwRenderCustomConfigs`, `__fwRenderDrawerButton`

`__fwReplyT3`, `__fwResetDrawerWidths`, `__fwResetSection`, `__fwResetSectionKeys`, `__fwRestorePollUiState`, `__fwRestoringPollUiState`, `__fwRunNativeSchedule`, `__fwSafetyHooksPanel`

`__fwSaveBacklogOn`, `__fwSavedMainConsoleHtml`, `__fwSelectRightDrawerTab`, `__fwSelectedDestination`, `__fwSendT3`, `__fwSessionAutoRefreshInstalled`, `__fwSetComposerTarget`, `__fwSetDesktopSidebarCollapsed`

`__fwSetOrchThreadsMinimized`, `__fwShowComposerEffort`, `__fwShowDestination`, `__fwShowOlderEphemeralThreads`, `__fwSideChat`, `__fwSteerQueue`, `__fwSteerQueueMode`, `__fwSteerQueuePref`

`__fwStopColabWatch`, `__fwSuppressToggleUntilMs`, `__fwSwipeAxisLock`, `__fwSyncAdhocThreads`, `__fwSyncCompactChatsBubble`, `__fwSyncComposerButtons`, `__fwSyncFloatingAgentPill`, `__fwSyncGuideDismissState`

`__fwSyncOrchTargetFromComposer`, `__fwSyncScrollBottomBtn`, `__fwT3Agents`, `__fwT3RunningHere`, `__fwT3Threads`, `__fwTailscaleOffline`, `__fwTakeComposerAttachments`, `__fwThreadClearEpoch`

`__fwToggleLeftSidebar`, `__fwToggleRightDrawer`, `__fwUiPolishPass2Wired`, `__fwUiThemeController`, `__fwUiThemeSyncStarted`, `__fwUpsertSideChatBubble`, `__fwW4`, `__fwWatchColabStart`

`__fwWorkingTurns`

## Desktop (Tauri) & Android/Mobile Shells

- Desktop starts at `desktop/src/main.tsx` → `App.tsx`. Top-level directories include `__tests__`, `components`, `generated`, `panelWorkbench`, `settings`, `styles`, `timeline`.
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
| `index/docs.sqlite3` | Document chunks and lexical lookup. Project entries and routine preferences have private tables outside general document search. |

1. `rag_indexer/sweep.rs` scans each available repository in its own transaction and registers project collections. `rag_indexer/purge.rs` removes withdrawn data.
   `POST /v1/rag/rebuild` scans sources when symbols are missing or `reindex` is true. Check `GET /v1/rag/sync` for sync progress.
2. `rag_sqlite.rs` reads the SQLite indexes. Keep WAL and shared-memory sidecars with a live database.
3. `rag_vector_provider.rs` handles vector retrieval. A local loopback embedder supplies query vectors for compact int8 shard search.
4. `dynamic_rag.rs` combines ranked candidates with reciprocal rank fusion (RRF) in hybrid mode. `fw-core/src/rag_compact.rs` defines the compact format.
5. The shared packet builder in context_packet.rs reserves mandatory rules first. The daemon reads excluded_paths from rag-policy.json before source access.
6. project_memory/routine.rs saves explicit browser preferences at dispatch. Task completion archives them. The project memory API returns audit rows and accepts restore requests.
7. http/peer_export.rs checks the original task before tailnet serialization. Only sanitized learning deltas up to 4 KiB may accompany a peer receipt.
8. http/peers.rs binds workers to a peer session and rechecks the receiver's project allowlist on handoff.
   workload_balancer/linked.rs filters results and limits each summary and log excerpt to 8 KiB.

Tool receipts use the admitted thread's JSONL log. `harness_api/context/receipts.rs` builds a
request-local FTS5 index from one redacted result. It stays out of the shared RAG indexes.
Native prompts and recorded web prompts both use `assemble_thread_messages`.

## Test Suites & CI Verification Gates

| Scope | Discovery or command |
| --- | --- |
| Rust workspace | `cargo test --manifest-path rust/Cargo.toml --workspace --locked` |
| Web | 157 files matching `tests/*.test.*` |
| Android web settings | `tests/fw_android/phone_settings.test.js` is counted separately from Web. |
| Live daemon E2E | `tests/test_live_daemon_regression.py` starts a built `fw-daemon` on a loopback port with a temporary state directory and checks the HTTP and dashboard contract |
| Desktop | 210 files matching `desktop/src/**/*.test.*` |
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
