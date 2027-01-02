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
