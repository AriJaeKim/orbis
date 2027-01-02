# Orbis Application Architecture Map

Generated from repository source and `docs/fragments/architecture_map/`. Edit `tools/generate_architecture_map.py` or a static fragment and regenerate.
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

Paths are relative to each `rust/crates/<crate>/src/`.

| Crate | Targets | Entry points |
| --- | --- | --- |
| fw-auth | `lib fw_auth` | `lib.rs` |
| fw-cli | `lib fw_cli`, `bin fleet-watch` | `lib.rs`, `main.rs` |
| fw-contract | `lib fw_contract` | `lib.rs` |
| fw-core | `lib fw_core` | `lib.rs` |
| fw-daemon | `lib fw_daemon`, `bin fw-daemon`, `bin fw-golden`, `bin fw-golden-worker` | `lib.rs`, `main.rs`, `bin/fw-golden-worker.rs`, `bin/fw-golden.rs` |
| fw-hooks | `lib fw_hooks`, `bin fw-hook-shim` | `lib.rs`, `main.rs` |
| fw-http-proto | `lib fw_http_proto` | `lib.rs` |
| fw-mcp | `lib fw_mcp`, `bin fw-mcp` | `lib.rs`, `main.rs` |
| fw-meters | `lib fw_meters` | `lib.rs` |
| fw-ml-onnx | `lib fw_ml_onnx` | `lib.rs` |
| fw-workspace-hack | `lib fw_workspace_hack` | `lib.rs` |

## Daemon HTTP API Surface

Start at `fw-daemon/src/http.rs` for dispatch and `web_host_routes.rs` for web handlers.
The table follows `http/resource_lookup.rs`, `http/method_policy.rs`, browser auth and the
desktop, experiment, model drift, review profile and custom core handlers. It covers
the /v1 namespace, including aliases. Braces mark dynamic segments.
Non-/v1 delivery routes in `http/resource_lookup.rs` and `http/web_delivery.rs` serve `GET /`
(and SPA fallback), `GET /assets/{path}`, `GET /vendor/three/{name}`, `GET /apk/download`,
`GET /apk/download/{filename}`, `GET /apk/manifest.json` and `GET /healthz`.
The typed OpenAPI contract covers a subset of these operations.
Webhook URL redaction in `webhook_triggers.rs` recognizes /v1/hooks/.
These formats are listed separately from HTTP dispatch.
Check each handler for access rules and accepted parameter values.
`GET /v1/events/stream` and `GET /v1/prompt/trace` (`Accept: text/event-stream` or `?stream=true`)
use server-sent events (SSE). WebSocket references in the web host concern upstream connections.

**76 API families / 326 paths / 414 operations**. Each operation pairs a method with a path template. HEAD is excluded. Single-segment paths share the namespace's root family.

| Family | Path | Methods |
| --- | --- | --- |
| /v1/(root) | `/v1/adhoc` | GET, POST |
| /v1/(root) | `/v1/agent-rules` | GET, PUT |
| /v1/(root) | `/v1/approvals` | GET |
| /v1/(root) | `/v1/attachments` | POST |
| /v1/(root) | `/v1/backlog` | GET, POST |
| /v1/(root) | `/v1/blackboard` | GET, POST |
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
| /v1/(root) | `/v1/traces` | DELETE, GET |
| /v1/(root) | `/v1/transcribe` | POST |
| /v1/(root) | `/v1/verify` | POST |
| /v1/(root) | `/v1/worktrees` | GET, POST |
| /v1/(root) | `/v1/x-watch` | GET, PATCH |
| /v1/adhoc | `/v1/adhoc/{id}` | DELETE, GET |
| /v1/analytics | `/v1/analytics/digest/weekly` | GET |
| /v1/analytics | `/v1/analytics/export` | GET |
| /v1/analytics | `/v1/analytics/fleet-scorecard` | GET |
| /v1/approvals | `/v1/approvals/{id}/check` | POST |
| /v1/approvals | `/v1/approvals/{id}/decide` | POST |
| /v1/approvals | `/v1/approvals/{id}/respond` | POST |
| /v1/auth | `/v1/auth/init` | POST |
| /v1/auth | `/v1/auth/login` | POST |
| /v1/auth | `/v1/auth/logout` | POST |
| /v1/auth | `/v1/auth/reset` | POST |
| /v1/auth | `/v1/auth/status` | GET |
| /v1/auto | `/v1/auto/classify` | POST |
| /v1/auto | `/v1/auto/policy` | GET, PUT |
| /v1/backlog | `/v1/backlog/bookmarks` | GET, PUT |
| /v1/backlog | `/v1/backlog/claim-next` | POST |
| /v1/backlog | `/v1/backlog/propose` | POST |
| /v1/backlog | `/v1/backlog/split-slice` | POST |
| /v1/backlog | `/v1/backlog/status-summary` | GET |
| /v1/backlog | `/v1/backlog/{id}/claim` | POST |
| /v1/backlog | `/v1/backlog/{id}/close` | POST |
| /v1/backlog | `/v1/backlog/{id}/complete` | POST |
| /v1/backlog | `/v1/backlog/{id}/dismiss` | POST |
| /v1/backlog | `/v1/backlog/{id}/heartbeat` | POST |
| /v1/backlog | `/v1/backlog/{id}/promote` | POST |
| /v1/backlog | `/v1/backlog/{id}/release` | POST |
| /v1/blackboard | `/v1/blackboard/ack` | POST |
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
| /v1/diagnostics | `/v1/diagnostics/binaries` | GET |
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
| /v1/fleet | `/v1/fleet/threads` | GET |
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
| /v1/hygiene | `/v1/hygiene/config` | PATCH |
| /v1/hygiene | `/v1/hygiene/run` | POST |
| /v1/hygiene | `/v1/hygiene/status` | GET |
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
| /v1/media | `/v1/media/probe` | GET |
| /v1/memory-files | `/v1/memory-files/{id}` | GET, PUT |
| /v1/merge-train | `/v1/merge-train/build` | POST |
| /v1/merge-train | `/v1/merge-train/plan` | POST |
| /v1/messages | `/v1/messages/dead-targets` | GET |
| /v1/messages | `/v1/messages/dead-targets/clear` | POST |
| /v1/messages | `/v1/messages/deliveries` | GET |
| /v1/messages | `/v1/messages/deliveries/{id}/discard` | POST |
| /v1/messages | `/v1/messages/deliveries/{id}/replay` | POST |
| /v1/messages | `/v1/messages/loop-guard` | GET, PUT |
| /v1/messages | `/v1/messages/{id}/ack` | POST |
| /v1/models | `/v1/models/catalog` | GET |
| /v1/models | `/v1/models/drift` | GET |
| /v1/models | `/v1/models/drift/catalog` | GET |
| /v1/models | `/v1/models/drift/catalog/ack` | POST |
| /v1/models | `/v1/models/drift/config` | PATCH |
| /v1/models | `/v1/models/drift/outcome` | POST |
| /v1/models | `/v1/models/probe` | POST |
| /v1/models | `/v1/models/refresh` | POST |
| /v1/models | `/v1/models/registry` | GET, POST |
| /v1/models | `/v1/models/registry/probe` | POST |
| /v1/models | `/v1/models/registry/{id}` | DELETE, PUT |
| /v1/onboarding | `/v1/onboarding/apply` | POST |
| /v1/onboarding | `/v1/onboarding/discover` | GET |
| /v1/onboarding | `/v1/onboarding/plan` | POST |
| /v1/onboarding | `/v1/onboarding/verify` | POST |
| /v1/pack-removals | `/v1/pack-removals/{id}` | DELETE |
| /v1/packs | `/v1/packs/{id}` | DELETE, PUT |
| /v1/packs | `/v1/packs/{id}/export` | POST |
| /v1/packs | `/v1/packs/{id}/waivers` | PUT |
| /v1/pairing | `/v1/pairing/approve` | POST |
| /v1/pairing | `/v1/pairing/begin` | POST |
| /v1/pairing | `/v1/pairing/device` | POST |
| /v1/pairing | `/v1/pairing/disconnect` | POST |
| /v1/pairing | `/v1/pairing/sessions` | GET |
| /v1/peers | `/v1/peers/estop` | POST |
| /v1/peers | `/v1/peers/identity` | GET |
| /v1/peers | `/v1/peers/identity/host` | POST |
| /v1/peers | `/v1/peers/identity/pin` | POST |
| /v1/peers | `/v1/peers/identity/revoke` | POST |
| /v1/peers | `/v1/peers/identity/rotate` | POST |
| /v1/peers | `/v1/peers/pairing-code` | POST |
| /v1/preview | `/v1/preview/fetch` | POST |
| /v1/preview | `/v1/preview/html/prepare` | POST |
| /v1/preview | `/v1/preview/html/validate` | POST |
| /v1/preview | `/v1/preview/open` | POST |
| /v1/preview | `/v1/preview/screenshot` | POST |
| /v1/preview | `/v1/preview/snapshot` | POST |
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
| /v1/prs | `/v1/prs/{id}/ci-heal/record-failure` | POST |
| /v1/prs | `/v1/prs/{id}/ci-heal/verify` | POST |
| /v1/prs | `/v1/prs/{id}/ci-logs` | GET |
| /v1/prs | `/v1/prs/{id}/ci-rerun` | POST |
| /v1/push | `/v1/push/register` | POST |
| /v1/push | `/v1/push/unregister` | POST |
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
| /v1/sync | `/v1/sync/stream` | GET |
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
| /v1/threads | `/v1/threads/{id}/context` | POST |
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
| /v1/traces | `/v1/traces/policy` | GET, PUT |
| /v1/traces | `/v1/traces/{id}` | GET |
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

`POST /v1/peers/reconcile` aliases `POST /v1/peers?scope=reconcile` before preflight.
Sign the actual request target. Both use the legacy reply signature target and require a
verified link, explicit service sharing and a shared project. Binary range probes compare
SHA-256 fingerprints. Per-key winners for signed JUnit receipts and mutation canaries
stay in the metadata replica and never change local policy.

## CLI & MCP Surface

| Binary | Under rust/crates | Commands or options |
| --- | --- | --- |
| fleet-watch | fw-cli/src/main.rs → lib.rs | `completions`, `config`, `version`, `status`, `pace`, `watch`, `providers`, `license`, `update`, `diagnostics`, `auth`, `demo`, `doctor`, `token-efficiency`, `hooks`, `harness`, `ops`, `colab`, `backlog`, `onboard`, `compact-output` |
| fw-daemon | fw-daemon/src/main.rs | `--apply-slot`, `--apply-update`, `--background-run`, `--bundle`, `--config`, `--deadline-s`, `--demo`, `--doctor`, `--install-dir`, `--install-service`, `--json`, `--no-task`, `--port`, `--recover-update`, `--relaunch-after`, `--reset-update-rollbacks`, `--restart-when-idle`, `--run`, `--shared-state`, `--skill-dir`, `--staging`, `--start`, `--state-dir`, `--status`, `--stop`, `--supervise`, `--version`, `--web`, `--web-index` |
| fw-mcp | fw-mcp/src/main.rs | `--agent`, `--collab-file`, `--compact-default`, `--defer-tools`, `--eager-tools`, `--help`, `--keep-delivery-receipts`, `--keep-empty-metadata`, `--max-line-bytes`, `--max-output-bytes`, `--max-tool-text-bytes`, `--omit-empty-metadata`, `--queue-file`, `--server-name`, `--skill-dir`, `--sources-config`, `--tool-profile`, `--version` |
| fw-hook-shim | fw-hooks/src/main.rs → registry.rs | clients: `claude`, `codex`, `antigravity`; `--module`: `guard_protected_branches`, `guard_paths`, `guard_commands`, `prompt_cache_guard`, `surgical_read_guard`, `write_security_scan`, `usage_hook`, `usage_statusline`, `dispatch_gate_hook`, `auto_refill`, `post_build_hygiene`, `rag_inject`, `lesson_prompt_inject`, `polymath_research`, `handoff_snapshot`, `child_checkpoint` |
| fw-golden | fw-daemon/src/bin/fw-golden.rs | `golden::main` |
| fw-golden-worker | fw-daemon/src/bin/fw-golden-worker.rs | `golden::worker_main` |

| Module under fw-mcp/src/tools | Tools (some configuration-dependent) |
| --- | --- |
| backlog_tools.rs | `backlog_claim`, `backlog_claim_next`, `backlog_complete`, `backlog_heartbeat`, `backlog_release` |
| blackboard_tools.rs | `blackboard_ack`, `blackboard_post`, `blackboard_read` |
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
| pr_tools.rs | `ci_logs`, `ci_rerun`, `link_pull_request`, `pr_list`, `unlink_pull_request`, `unwatch_pull_request`, `watch_pull_request` |
| preview_tools.rs | `fetch_url`, `preview_open`, `preview_screenshot`, `preview_snapshot`, `preview_status` |
| project_memory.rs | `project_memory_delete`, `project_memory_list`, `project_memory_upsert` |
| queue_status.rs | `queue_status` |
| rag_document.rs | `rag_document` |
| rag_search.rs | `rag_search` |
| schedule_tools.rs | `schedule_delete`, `schedule_list`, `schedule_notepad`, `schedule_task` |
| secret_tools.rs | `request_secret` |
| team_gate.rs | `team_gate` |
| theme_tools.rs | `theme_set` |
| thread_tools.rs | `create_threads`, `thread_bookmark`, `thread_interrupt`, `thread_launch`, `thread_list`, `thread_organize`, `thread_read`, `thread_restore`, `thread_send`, `thread_steer` |
| usage_history.rs | `usage_history` |
| usage_status.rs | `usage_status` |
| worktree_tools.rs | `worktree_create`, `worktree_diff`, `worktree_list`, `worktree_remove` |

## Web UI Architecture

Search `web/index.html` and `web/partials/` by script ID or setting label.
`web/index.html` holds the page shell and script tags. Its `<!--#part partials/...-->` lines name the markup files, which the
daemon joins in place (`web_host_routes/web_ui/index_variants.rs`). Keep them and `web_ui/embedded_partials.rs` in step.
Large scripts and styles are bundles under `web/assets/bundles/`. A bundle either holds its code or lists `#part` files.
The daemon joins the parts in list order (`web_host_routes/web_ui/bundles.rs`). Parts are fragments that share one scope, so
they do not run alone. Keep the list and `web_ui/embedded_bundles.rs` in the same order.

Tab IDs (Settings opens from the header, Orbit from Fleet) · `home`, `chats`, `work`, `fleet`

### Dashboard assets in document order

- `assets/boot_requests.js`
- `assets/bundles/network.js`
- `assets/dom_helpers.js`
- `assets/connect_guide.js`
- `assets/bundles/visible-timers.js`
- `assets/bundles/press-hold.js`
- `assets/bundles/boot-appearance.js`
- `assets/bundles/scale-boot.js`
- `assets/state_classes.js`
- `assets/bundles/provider-help.js`
- `assets/bundles/chat-context.js`
- `assets/peer_nodes.js`
- `assets/project_pools.js`
- `assets/bundles/add-provider-mode.js`
- `assets/bundles/overview-panels.js`
- `assets/pace_goal.js`
- `assets/generated/pacing-modes.js`
- `assets/ai_routing.js`
- `assets/backlog_panel.js`
- `assets/oss_onboarding.js`
- `assets/peer_failover.js`
- `assets/connect_onboarding.js`
- `assets/runtime_approvals.js`
- `assets/pairing_approval.js`
- `assets/onboarding_cards.js`
- `assets/auth_init_card.js`
- `assets/chat_execution.js`
- `assets/chat_viewport.js`
- `assets/thread_transcript.js`
- `assets/t3_sent_badges.js`
- `assets/subthreads_tray.js`
- `assets/thread_pages.js`
- `assets/event_stream_cursor.js`
- `assets/multitab_sse_mux.js`
- `assets/delegate_events.js`
- `assets/schedule-compute.js`
- `assets/dispatch_preview.js`
- `assets/schedule-run.js`
- `assets/schedule-state.js`
- `assets/thread_documents.js`
- `assets/thread_media.js`
- `assets/rich_text_markdown.js`
- `assets/model_catalog_panel.js`
- `assets/operator_panel.js`
- `assets/bundles/fleet-threads.js`
- `assets/model_drift_panel.js`
- `assets/pr_watch_panel.js`
- `assets/prompt_budget_panel.js`
- `assets/automation_blueprints.js`
- `assets/schedule_incidents.js`
- `assets/memory_pressure_banner.js`
- `assets/x_watch_panel.js`
- `assets/restart_panel.js`
- `assets/gpu_memory.js`
- `assets/write_scan_panel.js`
- `assets/pack_provenance.js`
- `assets/turn_events_panel.js`
- `assets/context_lifecycle_panel.js`
- `assets/host_labels.js`
- `assets/thread_main_model.js`
- `assets/thread_mailbox_panel.js`
- `assets/review_process_ui.js`
- `assets/mcp_servers_panel.js`
- `assets/bundles/dashboard.js`
- `assets/bundles/w4-controls-suite.js`
- `assets/bundles/token-econ-charts.js`
- `assets/bundles/ux-w2.js`
- `assets/bundles/ux5.js`
- `assets/fleet_graph.js`
- `assets/fleet_visualizer.js`
- `assets/bundles/ux-w4.js`
- `assets/bundles/rag-visual.js`
- `assets/bundles/w5.js`
- `assets/notify_bubble_prefs.js`
- `assets/project_memory_panel.js`
- `assets/project_orchestrator.js`
- `assets/bundles/projects-overhaul.js`
- `assets/bundles/ux-polish-wave.js`
- `assets/bundles/sub-thread-status.js`
- `assets/bundles/thread-inspector.js`
- `assets/bundles/import-export.js`
- `assets/bundles/scale-controls.js`
- `assets/bundles/control-tip.js`
- `assets/model_sheet_catalog.js`
- `assets/model_sheet_gestures.js`
- `assets/model_sheet.js`
- `assets/bundles/viz-guide-and-pm-flow.js`
- `assets/pinned_blocks.js`
- `assets/bundles/main-chat-t3-drawers.js`
- `assets/clarify_flow.js`
- `assets/project_overview.js`
- `assets/project_create.js`
- `assets/default_overview.js`
- `assets/orbis_ux_fixes.js`
- `assets/safe_attach_menu.js`
- `assets/bundles/mode-tailored-composer.js`
- `assets/bundles/t3-markdown-renderer.js`
- `assets/bundles/steer-queue.js`
- `assets/bundles/main-console-route.js`
- `assets/bundles/side-chat.js`
- `assets/bundles/fleet-mesh.js`
- `assets/bundles/console-polish.js`
- `assets/bundles/composer-extras.js`
- `assets/collapsible_bottom_nav.js`
- `assets/webview_quick_wins.js`
- `assets/slash_score.js`
- `assets/command_palette.js`
- `assets/orch_thinking_pipeline.js`
- `assets/bundles/server-origins.js`
- `assets/bundles/wave-de-controls.js`
- `assets/bundles/wave-abc-logo.js`
- `assets/bundles/custom-config.js`
- `assets/bundles/auto-mode-pr4-ui.js`
- `assets/bundles/ui-polish-pass2.js`
- `assets/bundles/pass3-orbit-timeline.js`
- `assets/bundles/pass4-phone-polish.js`
- `assets/bundles/final-boot-reveal.js`
- `assets/tools_mic_attach.js`
- `assets/bundles/message-bubbles.js`
- `assets/bundles/pq-tls-settings.js`
- `assets/bundles/phone-settings.js`
- `assets/bundles/desktop-drawers-resizer.js`
- `assets/bundles/polish-batch.js`
- `assets/header_and_gestures_polish.js`
- `assets/bundles/four-item-micropass.js`
- `assets/bundles/kpi-compact-observer.js`
- `assets/eight_item_polish.js`
- `assets/settings_sections.js`
- `assets/bundles/studio-wallpaper-controls.js`
- `assets/bundles/live-wallpaper.js`
- `assets/bundles/auto-reload-watcher.js`
- `assets/t3_visuals_and_secrets.js`
- `assets/bundles/orch-reply-disclosure.js`
- `assets/bundles/user-core-editor.js`
- `assets/bundles/environment-profiles.js`
- `assets/bundles/settings-search.js`
- `assets/bundles/parallel-lanes.js`
- `assets/monitor_visibility_gate.js`
- `assets/delivery_panel.js`
- `assets/ops_panels.js`
- `assets/safety_hooks_panel.js`
- `assets/estop_banner.js`
- `assets/trace_inspector.js`
- `assets/chats_delegate_recovery.js`
- `assets/settings_persistence_bridge.js`
- `assets/hooks_loops_controller.js`
- `assets/runtime_badges.js`
- `assets/agent_rules_editor.js`
- `assets/safety_guardrails_panel.js`
- `assets/t3_text_threads.js`
- `assets/ui_theme_sync.js`
- `assets/remote_access_status.js`

### Named scripts

| Script ID | Direct window assignments |
| --- | --- |
| fwNetwork | `__fwSessionAutoRefreshInstalled` |
| fwVisibleTimers | — |
| fwPressHold | `__fwCreatePressHold` |
| fwScaleBoot | — |
| providerHelpScript | — |
| chatContextScript | — |
| paceGoalScript | — |
| fwPacingModesScript | — |
| fwAiRoutingScript | `__fwAiRoutingNotify` |
| fwReviewProcessScript | — |
| fwMcpServersScript | — |
| fwW4ControlsSuite | — |
| fwTokenEconChartsScript | — |
| fwUxW2Script | `__fwResetSection`, `__fwResetSectionKeys` |
| fwUx5Script | — |
| fwUxW3Script | — |
| fwUxW4Script | `__fwRefreshScheduleModels`, `__fwRunNativeSchedule`, `__fwW4` |
| fwRagVisualScript | `__fwLastLiveRag` |
| fwW5Script | `__fw5PulseOn` |
| fwNotifyBubblePrefs | — |
| fwProjectsOverhaulScript | `__fwHasOpenOverlay`, `__fwPullToRefreshInstalled` |
| fwUxPolishWaveScript | `__fwCreateSandboxedVisualCardEl`, `__fwExtractVisualSpec`, `__fwIsSafeMediaUrl`, `__fwIsValidThreadLinkId`, `__fwMediaImageSource`, `__fwSyncGuideDismissState` |
| fwSubThreadStatus | — |
| fwThreadInspectorScript | `__fwAdhocFetchEpoch`, `__fwAllAdhocThreads`, `__fwAllDelegates`, `__fwColabRuntime`, `__fwFetchSubs`, `__fwHandleMenuBack`, `__fwLastCoachLoop`, `__fwOpenSubagentInspector`, `__fwOrchSubagents`, `__fwProviderCardHold`, `__fwRefreshOrchSubagentStrip`, `__fwSetOrchThreadsMinimized` |
| fwImportExportScript | — |
| fwScaleControls | — |
| fwModelSheetScript | `__fwExplicitComposerTarget`, `__fwRefreshModelSheet` |
| fwVizGuideAndPmFlowScript | — |
| fwPinnedBlocksScript | — |
| fwMainChatT3DrawersScript | `__fwLoadRightFiles`, `__fwLoadRightGit` |
| fwClarifyFlowScript | — |
| fwProjectCreateScript | `__fwPromptRouting` |
| fwDefaultOverviewSpecScript | — |
| fwOrbisUxFixesScript | — |
| fwSafeAttachMenuScript | — |
| fwModeTailoredComposerScript | — |
| fwT3MarkdownRendererScript | — |
| fwSteerQueueScript | `__fwSteerQueue`, `__fwSteerQueueMode`, `__fwSteerQueuePref` |
| mainConsoleRouteScript | `__fwMainConsoleRoute` |
| sideChatScript | `__fwSideChat` |
| fwFleetMeshScript | — |
| fwWebviewQuickWinsScript | `__fwLayerOccluded`, `__fwRenderDrawerButton`, `__fwSetDesktopSidebarCollapsed`, `__fwToggleLeftSidebar` |
| fwOrchThinkingPipelineScript | `__fwRefreshOrchPipeline`, `__fwSyncFloatingAgentPill` |
| fwServerOrigins | — |
| fwWaveDEControlsScript | — |
| fwWaveABCLogoScript | `__fwRefreshVectorCatalog` |
| fwCustomConfigScript | `__fwOpenCustomConfigModal`, `__fwRenderCustomConfigs` |
| fwAutoModePr4UiScript | `__fwAutoModePr4Wired`, `__fwRenderAdhocChips` |
| fwUiPolishPass2Script | `__fwUiPolishPass2Wired` |
| fwPass3OrbitTimelineScript | `__fwFlushOfflinePrompts`, `__fwIsConnectionOffline`, `__fwPass3OrbitTimelineWired`, `__fwPendingOfflinePrompts`, `__fwQueueOfflinePrompt`, `__fwTailscaleOffline` |
| fwPass4PhonePolishScript | — |
| fwFinalBootRevealScript | — |
| fwToolsMicAttach20261210Script | `__fwSaveBacklogOn` |
| fwMessageBubbles | `__fwMessageBubblePoll` |
| pqTlsSettings | — |
| fwPhoneSettings20261210 | — |
| fwDesktopDrawersResizerScript | `__fwResetDrawerWidths` |
| fwPolishBatch10Items20261210Script | `__fwSyncScrollBottomBtn` |
| fwHeaderAndGesturesPolish20261210Script | — |
| fwFourItemMicropass20261210Script | — |
| fwOrbisKpiCompactObserver20261210 | — |
| fwEightItemPolish20261210Script | `__fwSyncCompactChatsBubble` |
| fwSettingsSectionsScript | — |
| studioWallpaperControls | — |
| fwLiveWallpaper20261210Script | — |
| fwAutoReloadWatcher | — |
| fwT3VisualsAndSecretsScript | `__fwCancelSecretPrompt`, `__fwGetPendingSecrets`, `__fwOpenSecretModal`, `__fwPollPendingSecrets` |
| orchReplyDisclosure | — |
| userCoreEditor | — |
| environmentProfiles | — |
| fwSettingsSearchScript | — |
| fwParallelLanesScript | — |
| fwAgentRulesEditorScript | — |
| fwRemoteAccessStatusScript | — |

### Scripts loaded on demand

`assets/bundles/tour.js`, `assets/bundles/orbis-trace-orbit.js` · each is a `rel="lazy-script"` link that `window.fwLoadScript(id)` runs once.

Dynamic ES module imports: `assets/html_preview_card.js`, `assets/token_efficiency.js`.

### Settings groups

Settings groups in document order.

| Label |
| --- |
| Peer Nodes |
| Multi-Project Elastic Pools |
| OSS reuse |
| Experience Presets |
| Reply defaults |
| Subscription Optimization |
| App & Connection |
| Restart Daemon |
| Login & Remote Access |
| Overview Blocks |
| File Visibility & Access |
| Quick Jump & Live Commands |
| Phone Settings |
| Interface Style |
| Theme Presets |
| Font Size |
| Menu Size |
| Backgrounds & Local Wallpaper |
| Opt-In Companion Widget |
| Built-in SVG Avatars (Zero External URLs) |
| Theme Studio |
| Vibe a Theme |
| Custom Color Pickers |
| Saved Themes |
| Live Background & Wallpaper |
| T3 Code |
| Providers & Models |
| Custom Harnesses |
| MCP Servers |
| Polymath Packs |
| FW Review Process |
| Main Console |
| Model Drift |
| PR Watch & CI Logs |
| Prompt Budget |
| Automation Blueprints |
| Schedule Incidents |
| Account Watch |
| Write Scan Waivers |
| Turn Events |
| Context Lifecycle & Clear/Restore |
| Thread Mailbox |
| Saved Model Preference |
| Universal Providers (+ Add Any Provider) |
| Overview Compute & Provider Cards |
| Provider & Compute Blocks |
| Orbis Display & Nodes |
| Orbis Ring Order |
| Auto Task Delegation |
| Improvement & 24/7 Autopilot Loops |
| RAG Engine Type |
| Customizability Prompt |
| Local Engine Core (Bundled or Custom Daemon) |
| Install / Connect Your Own Core |
| User Cores |
| Safety & Hooks |
| Hook Timers & Custom Scripts |
| Pro Operator Envelope |
| Live Subsystem JSON Inspector |
| Diagnostics & Reset |
| Guide & Help |
| License & Build |
| Model + Effort Routing |
| Connect a page to Orbis |
| Connected browsers and phones |
| Check this computer |
| Pick a project folder & start |
| Model catalog & runtime checks |
| Engine Limits & Refill |
| Pro Routing Rules |
| Quick Connect |
| Per-Provider Granularity |
| Import & Export |
| Reset Layout (Per Page) |
| Drawer Swipes |
| Auto Mode Policy & Routing Matrix |

### Global contracts

Direct assignments across all scripts, including anonymous blocks. Prefix each with `window.`.

- `__fw5PulseOn`
- `__fwActiveChatThreadId`
- `__fwActivePromptId`
- `__fwAdhocFetchEpoch`
- `__fwAdoptWorkingTurn`
- `__fwAiRoutingNotify`
- `__fwAllAdhocThreads`
- `__fwAllDelegates`
- `__fwAllThreads`
- `__fwApplyClearedThread`
- `__fwApplyDesignTheme`
- `__fwApplySuggestPromptsState`
- `__fwApplyTheme`
- `__fwAttachmentDraft`
- `__fwAttachmentsUploading`
- `__fwAutoModePr4Wired`
- `__fwBindColabControls`
- `__fwBootFailSafeTimer`
- `__fwBootPrefs`
- `__fwBootTab`
- `__fwBuildSandboxedSrcdoc`
- `__fwCancelSecretPrompt`
- `__fwCapturePollUiState`
- `__fwCloseLeftDrawer`
- `__fwCloseRightDrawer`
- `__fwColabActionBusy`
- `__fwColabClearLockAction`
- `__fwColabControlsInit`
- `__fwColabPacingAt`
- `__fwColabPacingCache`
- `__fwColabPacingFetching`
- `__fwColabRuntime`
- `__fwColabSelectedTier`
- `__fwColabStartAction`
- `__fwColabStatusAt`
- `__fwColabStatusFetching`
- `__fwColabStatusGen`
- `__fwColabStatusPromise`
- `__fwColabStopAction`
- `__fwColabTierUserPicked`
- `__fwColabWatchEveryMs`
- `__fwColabWatchMaxMs`
- `__fwColabWatchTimer`
- `__fwColabWatchToken`
- `__fwCompactThreadLabel`
- `__fwComposerIntent`
- `__fwComposerSnapshot`
- `__fwConnectDelegateEventStream`
- `__fwCreateChatEntry`
- `__fwCreatePressHold`
- `__fwCreateSandboxedVisualCardEl`
- `__fwCurrentT3`
- `__fwDelegateEventStream`
- `__fwDrawerScheduledSort`
- `__fwEngCopyDelegated`
- `__fwEnsureConversationThread`
- `__fwExplicitComposerTarget`
- `__fwExtractVisualSpec`
- `__fwFailedAttachmentRecoveries`
- `__fwFailedAttachmentRecoveryBound`
- `__fwFetchSubs`
- `__fwFinishBoot`
- `__fwFinishedThreads`
- `__fwFlushOfflinePrompts`
- `__fwFormatColabErr`
- `__fwGetPendingSecrets`
- `__fwGetSavedDefaultModel`
- `__fwHandleMenuBack`
- `__fwHandleNlModelRoute`
- `__fwHasComposerAttachments`
- `__fwHasOpenOverlay`
- `__fwHomeCockpitAux`
- `__fwHooksLoopsController`
- `__fwHydrateDefaultModel`
- `__fwIsConnectionOffline`
- `__fwIsSafeMediaUrl`
- `__fwIsSlowConnection`
- `__fwIsSuggestPromptsOn`
- `__fwIsValidThreadLinkId`
- `__fwLastCoachLoop`
- `__fwLastEstopEvent`
- `__fwLastLiveRag`
- `__fwLastOrchStatus`
- `__fwLastPromptText`
- `__fwLastUserInteractionMs`
- `__fwLayerOccluded`
- `__fwLivePollEpoch`
- `__fwLivePollEpochBound`
- `__fwLiveSnapshot`
- `__fwLoadChatThread`
- `__fwLoadRightFiles`
- `__fwLoadRightGit`
- `__fwMainConsoleRoute`
- `__fwMarkLiveHeartbeat`
- `__fwMediaImageSource`
- `__fwMessageBubblePoll`
- `__fwOnDelegateEvents`
- `__fwOpenCustomConfigModal`
- `__fwOpenLeftDrawer`
- `__fwOpenRequestsPayload`
- `__fwOpenRightDrawer`
- `__fwOpenSecretModal`
- `__fwOpenSidebarWorkersTab`
- `__fwOpenSubagentInspector`
- `__fwOrbit`
- `__fwOrbitLastTraceKind`
- `__fwOrbitTraceTs`
- `__fwOrchAddEntry`
- `__fwOrchDispatchPrompt`
- `__fwOrchIsPreparingHere`
- `__fwOrchIsRunning`
- `__fwOrchIsRunningHere`
- `__fwOrchPromptActive`
- `__fwOrchRunningThreadId`
- `__fwOrchSteer`
- `__fwOrchSubagents`
- `__fwParseNlModelRoute`
- `__fwPass3OrbitTimelineWired`
- `__fwPendingOfflinePrompts`
- `__fwPollInteractionGraceMs`
- `__fwPollPendingSecrets`
- `__fwProEnvOpenPrCap`
- `__fwPromptRouting`
- `__fwProviderCardHold`
- `__fwPullToRefreshInstalled`
- `__fwQueueOfflinePrompt`
- `__fwReadT3Subs`
- `__fwRecordFinishedThread`
- `__fwRecordLocalThreadMessage`
- `__fwRefreshAdhoc`
- `__fwRefreshAppointment`
- `__fwRefreshChatThreadsList`
- `__fwRefreshColabStatus`
- `__fwRefreshFallbackCatalog`
- `__fwRefreshInbox`
- `__fwRefreshModelSheet`
- `__fwRefreshOrchPipeline`
- `__fwRefreshOrchSubagentStrip`
- `__fwRefreshScheduleModels`
- `__fwRefreshSidebarWorkers`
- `__fwRefreshSubsConsole`
- `__fwRefreshVectorCatalog`
- `__fwRegisterAdhocThread`
- `__fwRegisterOptimisticSideChat`
- `__fwReleaseAttachments`
- `__fwReloadModelCatalog`
- `__fwRenderAdhocChips`
- `__fwRenderColabControlsHtml`
- `__fwRenderCustomConfigs`
- `__fwRenderDrawerButton`
- `__fwReplyT3`
- `__fwResetDrawerWidths`
- `__fwResetSection`
- `__fwResetSectionKeys`
- `__fwRestorePollUiState`
- `__fwRestoringPollUiState`
- `__fwRunNativeSchedule`
- `__fwSafetyGuardrailsSettings`
- `__fwSafetyHooksPanel`
- `__fwSaveBacklogOn`
- `__fwSavedMainConsoleHtml`
- `__fwSelectRightDrawerTab`
- `__fwSelectedDestination`
- `__fwSendT3`
- `__fwSessionAutoRefreshInstalled`
- `__fwSetComposerTarget`
- `__fwSetDefaultModel`
- `__fwSetDesktopSidebarCollapsed`
- `__fwSetOrchThreadsMinimized`
- `__fwShowComposerEffort`
- `__fwShowDestination`
- `__fwShowOlderEphemeralThreads`
- `__fwSideChat`
- `__fwSteerQueue`
- `__fwSteerQueueMode`
- `__fwSteerQueuePref`
- `__fwStopColabWatch`
- `__fwSuppressToggleUntilMs`
- `__fwSwipeAxisLock`
- `__fwSyncAdhocThreads`
- `__fwSyncCompactChatsBubble`
- `__fwSyncComposerButtons`
- `__fwSyncFloatingAgentPill`
- `__fwSyncGuideDismissState`
- `__fwSyncOrchTargetFromComposer`
- `__fwSyncScrollBottomBtn`
- `__fwT3Agents`
- `__fwT3RunningHere`
- `__fwT3Threads`
- `__fwTailscaleOffline`
- `__fwTakeComposerAttachments`
- `__fwThreadClearEpoch`
- `__fwToggleLeftSidebar`
- `__fwToggleRightDrawer`
- `__fwUiPolishPass2Wired`
- `__fwUiThemeController`
- `__fwUiThemeSyncStarted`
- `__fwUpsertSideChatBubble`
- `__fwW4`
- `__fwWatchColabStart`
- `__fwWorkingTurns`

## Desktop (Tauri) & Android/Mobile Shells

- Desktop starts at `desktop/src/main.tsx` → `App.tsx`. Top-level directories include `__tests__`, `app`, `components`, `generated`, `lib`, `panelWorkbench`, `settings`, `styles`, `timeline`.
- Native entry at `desktop/src-tauri/src/main.rs`. Follow `lib.rs` and `daemon_client.rs` for daemon calls.
- Tauri IPC registers 79 `#[tauri::command]` handlers across `daemon_client/event_channel.rs` (1), `daemon_start.rs` (1), `human_ipc.rs` (8), `lib.rs` (39), `license_diag.rs` (4), `lifecycle_ipc.rs` (9), `mailbox_ipc.rs` (5), `media_ipc.rs` (5), `release_ipc.rs` (4), `updates.rs` (2), `window_shell.rs` (1), plus `panel_ipc.rs` (`daemon_panel_request`, 91 allowlisted `PANEL_ROUTES`).
- Android APK build entrypoints include `android/build_apk.py`, `android/fw-app/build_fw_apk.py`. Each shell has its own AndroidManifest.xml.
- The iOS WebView shell starts at `ios/FleetWatchApp/Sources/FleetWatchApp.swift` and embeds the web UI in WKWebView.
- Expo Mobile starts at `mobile/index.ts` → `mobile/src/App.tsx`. Build profiles live in `mobile/eas.json`.

## RAG & Storage Architecture

Registered daemon stores from `rust/crates/fw-daemon/src/store_registry.rs`.
`state_dir` paths are relative to the daemon state directory. External paths use roots such as
`<parent>`, `<fw>`, `<skill>`, `<spill-dir>`, `<home>`, `<t3>` or a configured cleanup `<pool>`.
Unregistered SQLite stores (`index/symbols.sqlite3`,
`index/vectors/*.vectors.sqlite3`, `lessons/lessons.sqlite3`) and legacy JSON seams remain tracked in
`rust/store-policy/legacy.json`.

| Path (from `store_registry.rs`) | Root scope | Authority | Owner module |
| --- | --- | --- | --- |
| `<fw>/.colab-run-unverified` | external | ExternalJson | `colab_routes::controller` |
| `<fw>/<warm-profile>/budget.json` | external | ExternalJson | `colab_clear_lock` |
| `<fw>/<warm-profile>/last-result.json` | external | ExternalJson | `colab_clear_lock` |
| `<fw>/SHARED_AGENT_RULES.md` | external | ExternalText | `agent_rules` |
| `<fw>/agent-rules.lock` | external | LockOrLog | `agent_rules` |
| `<fw>/backlog-queue.json` | external | ExternalJson | `backlog::queue` |
| `<fw>/hooks-config.json` | external | ExternalJson | `web_host_routes::hooks_toggle` |
| `<fw>/x-watch-config.json` | external | ExternalJson | `x_watch` |
| `<fw>/x-watch-config.json.lock` | external | LockOrLog | `x_watch` |
| `<fw>/x-watch-quarantine.json` | external | ExternalJson | `x_watch` |
| `<home>/<provider-mcp-config>` | external | ExternalJson | `mcp_manager::config` |
| `<parent>/.<state_dir>.estop-gen` | external | CanonicalJson | `estop` |
| `<parent>/.<state_dir>.estop-latch` | external | CanonicalJson | `estop` |
| `<parent>/.<state_dir>.estop-lock` | external | LockOrLog | `estop` |
| `<pool>/.orbis-probe-*` | external | ExternalDirectory | `fw_core::build_hygiene::worktrees` |
| `<pool>/<checkout>/<cargo-root>/.orbis-retiring-*` | external | ExternalDirectory | `fw_core::build_hygiene::rust_targets` |
| `<secret-spool>/fw-secret-*.pending` | external | ExternalText | `secrets_prompt::spool` |
| `<secret-spool>/fw-secret-*.tmp` | external | ExternalText | `secrets_prompt::spool` |
| `<skill>/config.json` | external | ExternalJson | `web_host_routes::hooks_toggle` |
| `<spill-dir>/<session>/*.txt` | external | ExternalText | `fw_hooks::output_spill` |
| `<t3>/userdata/statev2.sqlite` | external | ProjectionReadOnly | `t3_state_db` |
| `ESTOP` | state_dir | CanonicalJson | `estop` |
| `account-wake-events.json` | state_dir | CanonicalJson | `wake_inbox::durable` |
| `active-slot.json` | state_dir | CanonicalJson | `service::slots` |
| `analytics.sqlite3` | state_dir | CanonicalSqlite | `analytics_sqlite` |
| `approval_inbox.json` | state_dir | CanonicalJson | `approval_inbox` |
| `approval_inbox.lock` | state_dir | LockOrLog | `approval_inbox` |
| `backlog.sqlite3` | state_dir | CanonicalSqlite | `backlog` |
| `balance_input.json` | state_dir | ProjectionReadOnly | `balance_input` |
| `blackboard.sqlite3` | state_dir | CanonicalSqlite | `collab_blackboard` |
| `blind-review-receipts.json` | state_dir | CanonicalJson | `review_process_routes::receipts` |
| `build_hygiene.json` | state_dir | CanonicalJson | `build_hygiene` |
| `build_hygiene.lock` | state_dir | LockOrLog | `build_hygiene` |
| `build_hygiene_report.json` | state_dir | CanonicalJson | `build_hygiene` |
| `catalog_drift_state.json` | state_dir | CanonicalJson | `model_drift::catalog_store` |
| `catalog_drift_state.json.lock` | state_dir | LockOrLog | `model_drift::catalog_store` |
| `child-checkpoints/*` | state_dir | CanonicalJson | `runner::service::checkpoint` |
| `ci_heal_budget.json` | state_dir | CanonicalJson | `ci_heal::budget` |
| `ci_heal_budget.lock` | state_dir | LockOrLog | `ci_heal::budget` |
| `completion-outbox.json` | state_dir | ProjectionReadOnly | `wake_inbox::durable` |
| `completion-outbox.lock` | state_dir | LockOrLog | `wake_inbox::durable` |
| `completion-outbox.sqlite3` | state_dir | CanonicalSqlite | `wake_inbox::durable` |
| `config-sync.json` | state_dir | CanonicalJson | `config_sync` |
| `config-sync.json.lock` | state_dir | LockOrLog | `config_sync` |
| `config.json` | state_dir | BootstrapOnly | `runtime::config` |
| `custom-hooks.json` | state_dir | CanonicalJson | `web_host_routes::hooks_custom` |
| `daemon.lock` | state_dir | LockOrLog | `runtime::daemon_loop` |
| `daemon.log` | state_dir | LockOrLog | `runtime::daemon_loop` |
| `delegation-placement-claims.json` | state_dir | CanonicalJson | `workload_balancer::claims` |
| `delivery-obligations.lock` | state_dir | LockOrLog | `delivery_ledger::schema` |
| `delivery-obligations.sqlite3` | state_dir | CanonicalSqlite | `delivery_ledger::schema` |
| `device-credentials/auth.lock` | state_dir | LockOrLog | `fw_auth::auth_store::device_credentials` |
| `device-credentials/devices.enc` | state_dir | CanonicalJson | `fw_auth::auth_store::device_credentials` |
| `device-credentials/devices.key` | state_dir | CanonicalJson | `fw_auth::auth_store::device_credentials` |
| `estop-audit.jsonl` | state_dir | LockOrLog | `estop` |
| `execution-journal.json` | state_dir | ProjectionReadOnly | `execution_journal` |
| `execution-journal.lock` | state_dir | LockOrLog | `execution_journal` |
| `execution-unknown-*.json` | state_dir | ProjectionReadOnly | `execution_journal` |
| `execution-unknown.sqlite3` | state_dir | CanonicalSqlite | `execution_journal` |
| `failover-leases.json` | state_dir | CanonicalJson | `failover_leases` |
| `failover-leases.json.lock` | state_dir | LockOrLog | `failover_leases` |
| `hooks_toggles.json` | state_dir | CanonicalJson | `web_host_routes::hooks_toggle` |
| `idempotency-receipts.lock` | state_dir | LockOrLog | `idempotency_receipts` |
| `idempotency-receipts.sqlite3` | state_dir | CanonicalSqlite | `idempotency_receipts` |
| `index/binary_compact.sqlite3` | state_dir | CanonicalSqlite | `rag_binary_compact` |
| `index/docs.sqlite3` | state_dir | CanonicalSqlite | `project_memory` |
| `ledger_scan_cache.json` | state_dir | ProjectionReadOnly | `token_economics::ledger_scan_cache` |
| `ledger_scan_cache.json.lock` | state_dir | LockOrLog | `token_economics::ledger_scan_cache` |
| `ledger_scan_cache.sqlite3` | state_dir | CanonicalSqlite | `token_economics::ledger_scan_cache` |
| `local-api.json` | state_dir | ProjectionReadOnly | `api` |
| `loops-config.json` | state_dir | CanonicalJson | `modular_choices::store` |
| `media/*.png` | state_dir | StagedMedia | `storage::local_paths` |
| `onboarding.lock` | state_dir | LockOrLog | `http::onboarding::apply` |
| `onboarding/policy.json` | state_dir | CanonicalJson | `http::onboarding::policy` |
| `pack-removals.json` | state_dir | CanonicalJson | `packs::removals` |
| `pairing.json` | state_dir | CanonicalJson | `pairing` |
| `pairing.json.lock` | state_dir | LockOrLog | `pairing` |
| `peer_identity/host_key.json` | state_dir | CanonicalJson | `peer_identity::keys` |
| `peer_identity/host_key.json.lock` | state_dir | LockOrLog | `peer_identity::keys` |
| `peer_identity/replay_cache.json` | state_dir | CanonicalJson | `peer_identity::replay` |
| `peer_identity/replay_cache.json.lock` | state_dir | LockOrLog | `peer_identity::replay` |
| `peer_identity/trust_store.json` | state_dir | CanonicalJson | `peer_identity::trust` |
| `peer_identity/trust_store.json.lock` | state_dir | LockOrLog | `peer_identity::trust` |
| `polymath-research-dedup.json` | state_dir | CanonicalJson | `fw_hooks::polymath_research` |
| `polymath-research-dedup.lock` | state_dir | LockOrLog | `fw_hooks::polymath_research` |
| `pr-wake-events.json` | state_dir | CanonicalJson | `wake_inbox::durable` |
| `pr-wake-outbox.json` | state_dir | CanonicalJson | `wake_inbox::durable` |
| `pr_watches.json` | state_dir | CanonicalJson | `pr_watch` |
| `pr_watches.lock` | state_dir | LockOrLog | `pr_watch` |
| `projects.json` | state_dir | CanonicalJson | `http::projects` |
| `projects.json.deleting` | state_dir | LockOrLog | `http::projects` |
| `projects.json.lock` | state_dir | LockOrLog | `http::projects` |
| `prompt-turns.lock` | state_dir | LockOrLog | `web_host_routes::durable_turn` |
| `prompt-turns.sqlite3` | state_dir | CanonicalSqlite | `web_host_routes::durable_turn` |
| `provider-capabilities.v1.bak` | state_dir | CanonicalJson | `provider_eval::migration` |
| `provider-outages.sqlite3` | state_dir | CanonicalSqlite | `provider_outage::store` |
| `push_registrations.json` | state_dir | CanonicalJson | `push_notify::registry` |
| `push_registrations.lock` | state_dir | LockOrLog | `push_notify::registry` |
| `rag-engine.json` | state_dir | CanonicalJson | `modular_choices::store` |
| `reconcile.sqlite3` | state_dir | CanonicalSqlite | `http::peer_reconciliation` |
| `restart-intent.json` | state_dir | LockOrLog | `service::relaunch` |
| `restart-result.json` | state_dir | LockOrLog | `service::relaunch` |
| `schedule-blueprints.json` | state_dir | CanonicalJson | `schedules::blueprints` |
| `schedule-blueprints.lock` | state_dir | LockOrLog | `schedules::blueprints` |
| `schedule-state.sqlite3` | state_dir | CanonicalSqlite | `schedules::state_db` |
| `schedule-submit.lock` | state_dir | LockOrLog | `schedules::store` |
| `schedules.json` | state_dir | CanonicalJson | `schedules::store` |
| `sessions/bookmarks/*` | state_dir | CanonicalJson | `threads::bookmark` |
| `sessions/clear-events/*` | state_dir | CanonicalJson | `threads::store` |
| `sessions/context-policy.json` | state_dir | CanonicalJson | `threads::store` |
| `sessions/delegates/*` | state_dir | CanonicalJson | `threads::store` |
| `sessions/delegates/*.structured` | state_dir | CanonicalJson | `threads::structured_output` |
| `sessions/permission-ceilings/*` | state_dir | CanonicalJson | `threads::permission_ceiling` |
| `sessions/profiles/*` | state_dir | CanonicalJson | `threads::profile` |
| `sessions/restart-runs/*` | state_dir | CanonicalJson | `threads::store` |
| `sessions/threads/*` | state_dir | CanonicalJson | `threads::store` |
| `skills_provenance.json` | state_dir | CanonicalJson | `shared_skills` |
| `slots/slot-*/*` | state_dir | StagedMedia | `service::slots` |
| `status.json` | state_dir | ProjectionReadOnly | `runtime::daemon_loop` |
| `steer/steer-reservation-<hash>.lock` | state_dir | LockOrLog | `web_host_routes::steer_journal` |
| `steer_queue.json` | state_dir | CanonicalJson | `web_host_routes::steer_journal` |
| `steer_queue.lock` | state_dir | LockOrLog | `web_host_routes::steer_journal` |
| `stuck-turn-watchdog.json` | state_dir | CanonicalJson | `t3_chat::stuck_turn_watchdog::ledger` |
| `stuck-turn-watchdog.lock` | state_dir | LockOrLog | `t3_chat::stuck_turn_watchdog::ledger` |
| `supervisor.lock` | state_dir | LockOrLog | `service::supervisor` |
| `t3-appointment.pending.json` | state_dir | LockOrLog | `http::thread_ownership` |
| `t3-cancel-delivery.lock` | state_dir | LockOrLog | `t3_handoff::runtime::outbox` |
| `t3-handoff-cancel-watermarks.json` | state_dir | CanonicalJson | `t3_handoff::watermark` |
| `t3-handoff-cancels.json` | state_dir | CanonicalJson | `t3_handoff::runtime::outbox` |
| `t3-handoff-checkpoints.json` | state_dir | CanonicalJson | `t3_handoff` |
| `t3-handoff-checkpoints.lock` | state_dir | LockOrLog | `t3_handoff` |
| `t3-handoff-delivery.json` | state_dir | CanonicalJson | `t3_handoff::sidecar` |
| `t3-history-*.json` | state_dir | CanonicalJson | `http::thread_ownership` |
| `t3-images-*.bin` | state_dir | StagedMedia | `http::thread_ownership` |
| `t3-thread-links.json` | state_dir | CanonicalJson | `http::thread_ownership` |
| `team_collab.json` | state_dir | CanonicalJson | `team_collab` |
| `thread-messages.json` | state_dir | CanonicalJson | `wake_inbox::durable` |
| `toggles.json` | state_dir | CanonicalJson | `toggles::store` |
| `toggles.json.lock` | state_dir | LockOrLog | `toggles::store::write_guard` |
| `token-cost-ledger.jsonl` | state_dir | LockOrLog | `token_economics::cost_ledger` |
| `token-cost-ledger.lock` | state_dir | LockOrLog | `token_economics::cost_ledger` |
| `token-economics-rates.sqlite3` | state_dir | CanonicalSqlite | `token_economics::rates` |
| `trace-history.sqlite3` | state_dir | CanonicalSqlite | `trace_history::store` |
| `tuf-trust.json` | state_dir | CanonicalJson | `ports::tuf_trust` |
| `usage-scan-cache-v2.json` | state_dir | ProjectionReadOnly | `token_economics::ledger_scan_cache` |
| `usage-scan-cache-v2.json.lock` | state_dir | LockOrLog | `token_economics::ledger_scan_cache` |
| `usage-scan-cache-v2.sqlite3` | state_dir | CanonicalSqlite | `token_economics::ledger_scan_cache` |
| `vault/master.key` | state_dir | CanonicalJson | `fw_auth::key_vault` |
| `vault/master.key.lock` | state_dir | LockOrLog | `fw_auth::key_vault` |
| `write_scan.json` | state_dir | CanonicalJson | `web_host_routes::hooks_write_scan` |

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
| Web | Files matching `tests/*.test.*` |
| Android web settings | `tests/fw_android/phone_settings.test.js` (discovered separately from Web) |
| Live daemon E2E | `tests/test_live_daemon_regression.py` starts a built `fw-daemon` on a loopback port with a temporary state directory and checks the HTTP and dashboard contract, including the rich media cases in `tests/rich_media_security_matrix.py` |
| Desktop | Files matching `desktop/src/**/*.test.*` |
| OSS metadata and privacy | Files matching `tests/test_oss_*.py` |
| CORE | `python -I -B -X utf8 tools/verify.py --suite core` on the proposed commit |

See `.github/workflows/ci.yml` for the PR matrix. Focused map checks cover only this reference.

## How Continuous Updates Work

Run from the repository root after changing a mapped surface or static fragment under
`docs/fragments/architecture_map/`.

```sh
python -I -B -X utf8 tools/generate_architecture_map.py
python -I -B -X utf8 tools/generate_architecture_map.py --check
```

The generator writes deterministic per-domain fragments under `docs/fragments/architecture_map/`
and assembles `docs/ARCHITECTURE_MAP.md` in sorted fragment order. Commit the refreshed
fragments and assembled document with the source change. The Python test suite checks drift.
Both check modes compare exact bytes because the map has no timestamp or commit ID.
For a daily scheduler, run the generator with `--out <registered-root>/docs/ARCHITECTURE_MAP.md`
and check that path with `--check --out`. The next enabled RAG sync picks up changed Markdown.
