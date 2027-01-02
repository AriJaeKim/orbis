# Dispatch router and T3 execution journal

`fw-daemon` determines which provider, model, effort, and isolation mode handles a request in `<1 ms` with zero LLM tokens, replacing the retired `tools/dispatch_router.py` script. Routing previews, idempotent T3 worker launches, and durable in-flight dispatch tracking run through `/v1/dispatch/*`, `fleet-watch ops dispatch-*`, and `fw-mcp`.

## Surfaces at a glance

| Surface | Entry point | Purpose |
| --- | --- | --- |
| Loopback HTTP | `POST /v1/dispatch/evaluate` | Read-only routing, risk, pool-budget, and fallback evaluation (`16 KiB` body cap). |
| Loopback HTTP | `POST /v1/dispatch/t3` | Idempotent T3 worker lifecycle (`prepare`, `not_started`, `started`, `complete`) backed by the execution journal. |
| Loopback HTTP | `GET`, `POST`, `PATCH /v1/dispatch/ledger` | Durable active/closed dispatch tracking and Markdown status rendering (`dispatch-ledger.json`). |
| CLI (`fleet-watch`) | `fleet-watch ops dispatch-evaluate --body JSON [--json]` | Run a plan preview from the terminal using `daemon/local-api.json`. |
| CLI (`fleet-watch`) | `fleet-watch ops dispatch-ledger [--json]` | Read active and closed ledger rows from `GET /v1/dispatch/ledger`. |
| MCP (`fw-mcp`) | `dispatch_evaluate` (read-only) | Agent-callable preview wrapper over `POST /v1/dispatch/evaluate`. |
| MCP (`fw-mcp`) | `dispatch_t3` (full access) | Agent-callable journaled T3 lifecycle wrapper over `POST /v1/dispatch/t3`. |

## Plan evaluation (`POST /v1/dispatch/evaluate` / `dispatch_evaluate`)

Evaluates live provider meters, [pacing modes and Burn Time Goals](PACING_POLICY.md), enabled Pro routing rules (`auto_routing_rules` primary, fallback chain, and text offload targets), task complexity tiers, discovery capabilities, elastic project pools, and host RAM/CPU guards without spawning a subprocess.

```sh
fleet-watch ops dispatch-evaluate --json --body '{"task_kind":"implementation","risk_level":"medium","scope_size":"medium","project_id":"orbis","touched_paths":["rust/crates/fw-cli/src/ops.rs"]}'
```

### Request fields

- **`task_kind` (required):** `review`, `blind_review`, `implementation`, `fix`, `mechanical`, `research`, or `verification`.
- **`risk_level` (required):** `low`, `medium`, or `high`. Automatically escalates to `high` (`escalated_risk: true`) when `touched_paths` matches any high-risk marker: `updater`, `updates`, `update`, `install`, `release`, `rollback`, `hooks`, `auth`, `secrets`, `neon_merge`, `gate_queue`, `migrations`, or `deploy`.
- **`author_provider`:** `claude`, `codex`, `gemini`, `antigravity`, `agy`, `qwen4`, or `bonsai`. Required when `task_kind` is `blind_review` (held with `missing_author_provider` if omitted); the author's provider is excluded from both primary selection and `eligible_fallbacks`.
- **`reviewer_family`:** optional target family preference (`claude`, `codex`, `gemini`, `antigravity`, `agy`).
- **`scope_size`:** `small`, `medium`, or `large`.
- **`touched_paths`:** up to 256 paths (`<= 512` bytes each) used for risk escalation and ML/scope checks.
- **`touches_ml`:** boolean; when `safety_guardrails.claude_ml_context_isolation` is enabled (default `true`), ML work excludes Claude.
- **`text_only`:** boolean; allows evidence-only tasks without a Git worktree and permits healthy local `qwen4` / `bonsai` (when host RAM `< 85%`) or Colab text offload.
- **`project_id`:** optional repository key (`<= 128` bytes) checked against `slot_refill.project_pools`.
- **`prompt` / `prompt_context`:** optional task text (`<= 16 KiB` total payload) used by in-process deterministic/GLiClass tier classification and Pro rule matching.
- **`stall_count` / `task_packet` (HTTP only):** optional retry stall counter and structured delegation contract packet.

### Response (`DispatchPlan`)

Returns `action` (`delegate`, `inline`, `hold`, or `approval_required`), `allowed` (`true` only when `action == "delegate"`), `worker_role` (`implementer`, `reviewer`, `verifier`, `researcher`, or `worker`), `provider`, `model_family`, `model_id`, `effort`, `isolation` (`worktree` for write tasks unless `text_only`, else `none`), `effective_risk`, `escalated_risk`, `considered_providers`, `fallback`, `eligible_fallbacks`, `review_panel`, `burn_goals`, `burn_goal_status`, `oss_reuse_check`, `project_budget`, `placement`, `reason_codes`, and `policy_revision`.

Quota safety is fail-closed: missing, stale, or demo telemetry holds metered providers, and workers stop at the `85%` default ceiling (`WORKER_CAP_PCT`) or the saved per-provider `hard_cap_pct` (up to `95%` `HARD_CAP_PCT`) and `reserve_5h_pct`.

## Journaled T3 worker lifecycle (`POST /v1/dispatch/t3` / `dispatch_t3`)

`POST /v1/dispatch/t3` coordinates idempotent worker launches with the T3 host through `fw-daemon`'s execution journal. Every call requires `operation` and a `client_request_id` key.

1. **`prepare`:** reserves provider capacity and records a journal ticket.
   - HTTP body: `{"operation": "prepare", "client_request_id": "<key>", "can_isolate": true, "recovery_probe": false, "evaluation": { ...DispatchEvalRequest... }}` (`dispatch_t3` in MCP accepts the evaluation fields flattened at the top level alongside `operation` and `client_request_id`).
   - When admitted, returns `{"launch": true, "run_id": "t3-...", "provider": "...", "model": "...", "worktree": bool, "transport": {"clientRequestId": "<run_id>", "role": "...", "isolation": "worktree|shared", "target": {"driverKind": "claudeAgent|codex|antigravity", "model": "...", "options": {...}}}, "oss_reuse_check"?: {...}, "policy_revision": N}`. Effort maps to `effort` (`claudeAgent`), `reasoningEffort` (`codex`), or `thought_level` (`antigravity`, omitted for `gemini-pro-orchestrator-neon`).
   - When held (including `worktree_required` if `worktree && !can_isolate`, or `loopback_requires_daemon` for local loopback models), releases the ticket immediately and returns `{"launch": false, "plan": {...}}`. Active ESTOP releases the ticket and returns HTTP `503`.
   - Replaying `prepare` with the same `client_request_id` and inputs returns the stored receipt (`launch: false`, existing `run_id`, `phase`, and binding); reusing `client_request_id` with different inputs returns HTTP `409 client_request_id_conflict`.
2. **`not_started`:** `{"operation": "not_started", "client_request_id": "<key>", "run_id": "<run_id>"}`. Releases reserved capacity **only** after the caller confirms no child launched and prevents any late launch. Never send `not_started` on a transport timeout alone; replay `prepare` first and reconcile by `run_id`.
3. **`started`:** `{"operation": "started", "client_request_id": "<key>", "binding": {"worker_id": "<id>", "run_id": "<run_id>", "provider": "codex|claude|antigravity", "model": "<id>", "worktree": bool}}` (flattened in MCP). Binds the live worker ID to the ticket.
4. **`complete`:** `{"operation": "complete", "client_request_id": "<key>", "binding": {...}, "outcome": {"http_status": 200, "success": true, "accepted"?: bool, "latency_ms"?: N, "input_tokens"?: N, "cached_tokens"?: N, "output_tokens"?: N}}` (flattened in MCP). Settles the ticket and records measured latency and token counters for model health and drift tracking.

## Native Dispatch Ledger (`/v1/dispatch/ledger` / `ops dispatch-ledger`)

`fw-daemon` persists in-flight and closed orchestrator dispatches in `<daemon_dir>/dispatch-ledger.json` (schema `1`, `4 MiB` file cap, `32 KiB` request cap, `.oslock` sidecar lock, no-symlink/no-reparse checks, secret redaction, max `200` active rows and `500` retained closed rows). See [Dispatch ledger](DISPATCH_LEDGER.md) for historical schema background.

- **`GET /v1/dispatch/ledger` (or `fleet-watch ops dispatch-ledger [--json]`):** returns `active_count`, `closed_count`, `updated_at`, and ordered `rows`. Optional query parameters:
  - `active_only=true|false` — filter to active states (`in_flight`, `awaiting_review`, `awaiting_core`, `blocked`).
  - `owner=<name>` — filter by validated owner (`1..=32` chars).
  - `format=json|markdown` and `max_bytes=256..262144` (default `8192`) — include deterministic rendered Markdown in `markdown` and `markdown_bytes`.
  - `include_dod_profiles=true|false` — include resolved Definition-of-Done checklist profiles in `dod_profiles`.
- **`POST /v1/dispatch/ledger`:** accepts `"action": "upsert"` (default when omitted; creates or updates `id`, `owner`, `task`, `state`, `next_check`, `repo`, `pr`, `head_sha`, `thread_id`, `dod_profile`), `"action": "close"` (`id`, optional `cancelled`, `next_check`, and `gate_entry` for `evidence_gated_close` PR rows), or `"action": "prune"` (optional `keep_closed`, default `50`, removing older `done`/`cancelled` rows).
- **`PATCH /v1/dispatch/ledger`:** shorthand for an `upsert` payload.
