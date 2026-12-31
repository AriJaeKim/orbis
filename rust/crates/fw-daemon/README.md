# Fleet Watch headless daemon

Build and test with `cargo test --locked`. The standalone binary and Rust library share the same service controls. A state directory corresponds to the installed skill's `daemon/` folder.

```text
fw-daemon --start --state-dir DIR --json
fw-daemon --status --state-dir DIR --json
fw-daemon --stop --state-dir DIR --json
fw-daemon --install-service --state-dir DIR --json
```

`--run` runs the polling loop. `--start` starts the registered per-user service or a detached runner. `--no-task` on start selects the detached runner. Registration uses the current Windows account's Task Scheduler logon trigger or the Linux systemd user manager. Linux boot-before-login requires a user manager that runs before login. macOS supports the foreground and detached runner. Launchd registration returns an unsupported error.

Both `service::start` and the CLI return `outcome`, `ok`, `daemon.running`, `daemon.fresh`, `daemon.status_updated_at`, and `error`. Only `ready` and `already_running` report running. A held lock without a verified heartbeat returns `pending_heartbeat`. A launch or lock error returns `failed`. Stop writes the durable `stopped.json` marker and waits for the lock to release. Explicit start clears the marker.

Each poll atomically replaces `status.json`. The standalone poll reads the saved Claude meter. A caller can supply its meter snapshot function through `runtime::run_with_poll`. An unavailable reading leaves the last snapshot in place, updates the heartbeat, and sets `error`. Missing usage stays null.

Set `"meter_poll": true` in the skill's `config.json` and include Claude in `meters` to enable the headless Claude meter worker. It refreshes missing or stale observations in `claude_meter.json` through the CLI's usage control request. `meter_poll_min` defaults to 10 minutes and has a one-minute minimum. Set `claude_bin` or `CLAUDE_BIN` to select the CLI binary. Failed probes preserve the previous file.

Use `live_status` for live, read-only JSON access. For other languages, read `local-api.json` from the user's private state directory. Connect to its port on IPv4 loopback and send a single line of UTF-8 JSON `{"status":"<token>"}` with a newline. Verify the response's `instance` matches the local endpoint record and use its `status` object. Keep the endpoint file private.

## Local configuration

Save `config.json` as a UTF-8 JSON object. A single leading byte order mark is accepted and counts toward the file size limit. Missing optional settings use defaults quietly. If a file cannot be read or parsed, the daemon and the pace and update status commands warn on stderr before using defaults. An explicit `--config` still requires a valid file.

Environment switches accept 1, true, yes or on and 0, false, no or off, ignoring surrounding whitespace and ASCII case. Setting `ORBIS_TRACE_HISTORY=off` stops recording. An affirmative value leaves a saved opt-out in force.

## Loopback HTTP v1 read API

`fw_daemon::http` serves read-only JSON over HTTP/1.1 for Tauri and headless clients. It is off by default; set `"daemon_http": {"enabled": true, "port": 0}` in the skill's `config.json` to have the runtime serve it (only the JSON value `true` enables it; `port` 0 picks a free port). Embedders call `LoopbackServer::bind(port, Some(token))`, which binds only `127.0.0.1`. `http::route` is a pure function of the request bytes and a `Snapshot`, so it is testable without sockets.

| Route | Response |
| --- | --- |
| `GET /v1/health` | `200` `{"schema_version":1,"ok":true,...}`, `Cache-Control: no-store` |
| `GET /v1/status` | `200` `{"schema_version":1,"status":{...}}`, strong `ETag`, `304` on `If-None-Match` |
| `GET /v1/pacing` | `200` `{"schema_version":1,"pacing":{...}}` (status pacing fields, missing = `null`), `ETag`/`304` |
| `GET /v1/providers` | `200` `{"schema_version":1,"providers":...}`, `ETag`/`304` |

`HEAD` is accepted on every route and returns the same headers, including `Content-Length`, as `GET` without the body. Other methods on a known route return `405` with `Allow: GET, HEAD`; unknown paths return `404`. A request head over 8 KiB or more than 64 header fields returns `431`; any body (non-zero `Content-Length` or bytes after the head) returns `413`. Malformed request lines or headers (including a space before the colon or a bare CR), `Transfer-Encoding`, duplicate `Host`/`Content-Length`/`If-None-Match`, and a non-loopback `Host` (DNS-rebinding guard) return `400`. Error bodies are fixed `{"schema_version":1,"error":{"code":"..."}}` and never echo the request.

Authentication: `/v1/status`, `/v1/pacing`, and `/v1/providers` require `Authorization: Bearer <token>`, where the token is the `token` field of the private `local-api.json` (the same per-launch capability the line API uses). A missing, malformed, wrong, or non-Bearer credential returns `401` with `WWW-Authenticate: Bearer` and the fixed body `{"schema_version":1,"error":{"code":"unauthorized"}}`; a duplicate `Authorization` header returns `400`. The comparison hashes both sides with SHA-256 and compares the full digests in constant time, and the token is never logged or echoed. Authentication runs before method checks, so an unauthenticated client cannot probe which methods a route allows; unknown paths still return `404`. `/v1/health` stays unauthenticated by design: it reveals only liveness and the daemon version, so supervisors can probe readiness without the private file. Every response closes the connection.

`/v1/status`, `/v1/pacing`, and `/v1/providers` send a strong `ETag` and honor `If-None-Match` (weak comparison, `*` matches). `/v1/health` is `no-store`, so it sends no `ETag` and ignores `If-None-Match`. Responses omit `Date` so `route` stays pure (no clock); clients must not depend on it.

Served snapshots go through `fw_core::secrets`, the same denylist the CLI provider registry uses. Credential keys are dropped at every depth in any casing or separator style (`api_key`, `x-api-key`, `accessToken`, `clientSecret`, `headers`, `authorization`, `*_token`, `*_secret`, ...), plus the daemon-private `instance`; `api_key_env` and `api_key_present` remain. String values that look like raw secrets (known token prefixes, `Bearer`/`Basic`, PEM keys, `NAME=value`) become `"<redacted>"`, and URL userinfo is replaced (`https://<redacted>@host/...`).

Binding and trust:

- `LoopbackServer` binds IPv4 `127.0.0.1` only. Clients should connect to `127.0.0.1`, not `localhost`, because `localhost` may resolve to `::1` first and nothing listens there.
- The server is opt-in through `daemon_http.enabled` and requires the bearer token on every data route. The runtime binds it with the private token before it writes `local-api.json`, then publishes the bound port as `http_port`; without the switch, `http_port` is absent and nothing listens.
- It fails closed: an invalid `daemon_http.port`, a port that cannot be bound, or a token that fails validation stops startup before `local-api.json` or `status.json` is written. `runtime::run_with_poll` never enables it; `runtime::run_with_options` takes the switch explicitly.

## Context policy and thread clearing

These loopback routes use the same bearer authentication as thread reads. PUT
and POST accept strict JSON and use the existing 256 KiB HTTP body limit.

- `GET /v1/context-policy` returns `{"schema_version":1,"context_policy":{...}}`.
  `PUT /v1/context-policy` accepts the policy object and returns the same
  envelope. It atomically persists the policy across restarts. The object has
  `auto_compact_enabled`, `auto_compact_threshold_pct` (50–95, default 85),
  `auto_clear_enabled`, `auto_clear_trigger`, and `context_window_k_tokens`
  (8–2000 or `null` for the model limit). The trigger is
  `"after_task_handoff"`, `"at_95_full"`, `{"after_idle_minutes":30}` (positive
  minutes), or `"manual_only"`. Both automation switches default to on.
  The envelope also supplies editable task `presets`, `min_tokens`, `max_tokens`
  and `max_profiles`. Set `auto_compact_threshold_tokens` and/or
  `auto_clear_threshold_tokens` globally or in `threshold_overrides` selected by
  model, task and effort. Clearing runs first: after inheritance, the clear limit
  plus 40,000 tokens must not exceed the compact limit, and
  `auto_clear_threshold_pct` must be below `auto_compact_threshold_pct`. A write
  that breaks either rule returns 400, as does one whose clear limit, including
  the per-provider default, leaves less than 40,000 tokens before a provider's
  own configured compaction limit. Saving the first version 3 policy also
  upgrades older thread overrides on disk. Explicit
  `auto_select_window: false` pauses overrides without losing them. Omission
  keeps legacy overrides active. True also sizes unpinned windows automatically.
  Threaded `POST /v1/harness/prompt` accepts optional `task`, `effort`,
  `model_max_tokens` and `used_tokens`. Without readings the harness estimates
  transcript text and uses the default capacity. Clear takes precedence over
  deterministic compaction and retains the active handoff, pinned messages
  (`metadata.pinned: true`), request system text and prompt. Both operations
  affect the outgoing request only. The stored transcript remains available.
- `POST /v1/threads/:id/clear` accepts
  `{"expected_last_message_id":"msg_123","handoff_summary":"Next step..."}`.
  Send the last message ID from the history used to prepare the summary. A
  mismatching tail returns 409. The summary must include usable text and
  fit within 32 KiB. The resulting thread contains one handoff message and
  a `clear_events` entry with `cleared_at`, `cleared_count`, and
  `handoff_message_id` (capped to the last 64 clears and persisted in
  two-phase, audit-first order in a rollback-compatible sidecar under
  `sessions/clear-events/`).

A session driver can use `context_policy::evaluate_context_action` with its
observed usage, idle time, and handoff state. The HTTP API persists settings
and applies explicit clear requests.

## Offline signed native updates

Run the helper outside the target executable, with the target stopped on Windows.

```text
fw-daemon --apply-update --install-dir DIR --bundle BUNDLE --json
fw-daemon --recover-update --install-dir DIR --json
fw-daemon --reset-update-rollbacks --install-dir DIR --json
```

A native bundle contains `payload` (one executable) and `manifest.json`. The installer owns the target directory and the helper replaces only `fleet-watch.exe` or `fleet-watch`. Sign compact sorted UTF-8 JSON over all fields except `signature`, using the release key corresponding to `usage-ledger/update_key.pub`.

| Field | Value |
| --- | --- |
| `schema`, `product` | Integer `1`, string `fleet-watch` |
| `target` | Rust architecture and OS joined by a hyphen, e.g. `x86_64-linux` |
| `from_version`, `version` | SemVer versions in increasing order |
| `from_sha256`, `sha256` | Lowercase SHA-256 hex of the installed executable and the payload |
| `size`, `signature` | Payload length in bytes, hex Ed25519 signature |

The helper serializes updates, verifies the signature and exact base, saves and verifies `fleet-watch.previous`, then atomically replaces the executable. The CLI health check requires `--version` to print `fleet-watch <version>` and exit successfully. Library callers can supply a product health check to `updater::apply`. A failed check restores the verified backup. An interrupted transaction is recovered by `--recover-update` or before the next apply.

Transaction guarantees:

- **Disk preflight.** Nothing is staged or snapshotted unless the install volume reports at least the payload size, plus the snapshot size when a new snapshot is needed, plus `DISK_RESERVE_BYTES`. If free space is unknown, the update is refused.
- **Snapshot preservation.** A `fleet-watch.previous` that already matches the base executable is reused, not rewritten. A snapshot owned by an unsettled journal is only consumed by recovery. If it fails verification, the update is refused and the snapshot is left as it is.
- **Trial gate.** The trial binary must report `prepared` (`updater::apply_trial`, or `Ok(())` from the `apply` health callback) before the journal is removed and the update commits. A failed or timed-out trial rolls back.
- **Rollback cap.** Each rollback, from a failed trial or a crash recovery, increments `consecutive_rollbacks` in `.fw-update-state.json`. At `MAX_CONSECUTIVE_ROLLBACKS`, applies are refused until a clean commit or `--reset-update-rollbacks`. An unreadable state file blocks applies (fail closed) but never blocks a rollback.

### Delegate log tails and verification

Both routes require the daemon HTTP bearer token and are disabled by default.
Set the corresponding `enabled` field to JSON `true` in the skill's `config.json`
to opt in. An authenticated request to a disabled route returns HTTP 501.

- `GET /v1/delegates/<id>/logs?max_bytes=4096` uses `delegate_logs.enabled`.
  It returns `schema_version`, `delegate_id`, and `logs` with `text` and
  `truncated`. The optional byte limit defaults to 65,536 and cannot exceed it.
  The tail covers retained subprocess output from both streams, with credentials
  and path-bearing lines redacted. `logs` is null when a known delegate has no
  retained capture. An unknown delegate returns HTTP 404.
  Pass the response's opaque `next_cursor` as `cursor` on the next request to
  retrieve only subsequent redacted output. The byte limit applies to each
  response, and cursor pages end at a UTF-8 character boundary. If the cursor
  predates retained output or the capture has been replaced, the response
  returns the current bounded tail with `gap: true` and a `gap_reason` of
  `retention_overflow` or `capture_replaced`. Use the new `next_cursor` to
  resume. An invalid cursor returns HTTP 400.
- `POST /v1/worktrees/prune` requires bearer authentication and an enabled
  `daemon_worktrees` service. Preview with `{"dry_run":true}`. To remove eligible
  entries, send `{"dry_run":false}`. Optional `min_idle_secs` overrides the grace
  period for this request. A preview lists candidate IDs and removes nothing.
  `GET /v1/worktrees` includes the most recent summary in `last_prune`.
  With worktrees enabled, `auto_prune` defaults to true, `prune_interval_secs`
  to 900 and `min_idle_secs` to 1800 in the same configuration section. Set
  `auto_prune` to false to run cleanup manually. Shared-state instances skip
  removal. Each pass considers up to 64 direct children, advancing through
  the root on successive live passes. Only empty unregistered directories
  and clean, idle linked checkouts with verified commit coverage qualify.
  Remote checks use local remote-tracking refs and never fetch over the network.
- `POST /v1/verify` uses `verify_endpoint.enabled` and requires
  `daemon_worktrees`. Send JSON with `worktree_id` and a full lowercase
  `head_sha`. The verifier runs Git's whitespace check on that commit. Optional
  `max_bytes` and `timeout_ms` may lower the combined subprocess output cap of
  65,536 bytes and deadline of 5,000 milliseconds. The configured Git timeout
  can further lower the deadline. The response contains `schema_version` and a
  `receipt` with `worktree_id`, `head_sha`, `exit_code`, `truncated`, and
  `elapsed_ms`. Nonzero check exits are reported in the receipt. A stale SHA
  returns HTTP 409, and a timeout returns HTTP 504.

## Stored schedules

Stored schedules are off by default. They need the loopback HTTP API, and their
own switch in the skill's `config.json`:

```json
{
  "daemon_http": { "enabled": true },
  "daemon_schedules": { "enabled": true, "tick_interval_secs": 15 }
}
```

`tick_interval_secs` is optional (default 15, allowed 1 to 3600). An enabled
section with any other value stops the daemon at startup. With the switch off,
every route below answers HTTP 503 `endpoint_unavailable` and no scheduler
thread starts.

Schedules live in `schedules.json` in the daemon state directory. Each accepted
write replaces the file atomically. A file that cannot be read or parsed is left
untouched: the routes answer HTTP 503 `schedules_store_unavailable` and no
scheduler thread starts until the file is repaired or removed and the daemon
restarts.

Every route needs the bearer token and a loopback `Host`.

| Route | Body | Success |
| --- | --- | --- |
| `GET /v1/schedules` | none | 200 `{schema_version, schedules, counts: {total, active, paused, completed}}` |
| `POST /v1/schedules` | `{name, prompt, cadence}` plus optional `status`, `timezone`, `max_iterations`, `target_thread_id`, `provider`, `model` | 201 `{schema_version, schedule}` |
| `PATCH /v1/schedules/{id}` | any of `name`, `prompt`, `cadence`, `status`, `timezone` | 200 `{schema_version, schedule}` |
| `DELETE /v1/schedules/{id}` | none | 200 `{schema_version, deleted: true, id}` |
| `POST /v1/schedules/{id}/run` | empty or `{}` | 202 `{schema_version, schedule, queued: true}` |

- `cadence` is `{"kind": "interval", "interval_secs": 3600}` or
  `{"kind": "cron", "expression": "0 9 * * *"}`. Cron expressions are read in
  UTC. `timezone` (also accepted as `time_zone`) is a display label only.
- `status` is `active` or `paused`. Pausing keeps the next run time. Resuming
  counts the cadence from the moment of the resume, so missed runs are not
  replayed. A schedule that reaches `max_iterations` becomes `completed` and can
  no longer be run, resumed or given a new cadence.
- Run-now records the run and returns at once. The scheduler thread dispatches
  it and then writes `last_outcome`. It works on a paused schedule and does not
  move `next_run_at_ms`.
- Errors use the usual `{schema_version, error: {code}}` body: 400
  `invalid_json`, `invalid_request` or `invalid_schedule`, 401, 404
  `not_found`, 405 with `Allow`, 409 `schedule_limit_reached` (256 schedules),
  413 `payload_too_large`, and 429 `schedule_run_backlog_full` (256 runs
  waiting for dispatch).

The built-in dispatcher only records each run (`last_outcome: "recorded"`). It
does not start an agent or send the prompt anywhere yet.

## GitHub and collab wake routing

Set `daemon_wake_router.enabled` in the installed skill's `config.json`
and restart the daemon with loopback HTTP and a bearer token enabled.

```json
{
  "daemon_wake_router": {
    "enabled": true,
    "channels": { "team": "/path/to/collab.md" },
    "repositories": { "owner/repository": ["review"] },
    "human_authors": ["operator"],
    "subscribers": {
      "review": { "aliases": ["reviewer"], "broadcast": false, "provider": "codex" }
    }
  }
}
```

Channel paths are absolute or relative to the installed skill directory.
Repositories use `owner/repository`. For repository polling, put the GitHub
CLI on the daemon's PATH and configure GitHub authentication for its account.
A subscriber receives posts addressed by its ID or an alias. Enable
`broadcast` for finding, handoff, ready, sign-off, warning, and alert entries.
A subscriber's own entries are skipped.

Send an empty `POST /v1/wake/poll` to start a background poll. It returns
202 when accepted and 409 while another poll runs. `GET /v1/wake/status`
returns `running`, the last poll's `issues`, and a metadata-only event feed
with stable sequence numbers across restarts. Callers track the last sequence
they consumed. `discarded_through` reports the last evicted sequence when the
feed exceeds 128 entries. State and cursor changes commit together in
`wake-router.json` in the daemon state directory. Source failures leave that
source's cursor intact while other sources continue.

The routes require bearer authentication. The router starts off, makes no
polls until requested, and leaves downstream wake delivery to the caller.

Subscriber IDs and unambiguous aliases identify automated collab authors.
Four direction changes between a pair within 120 seconds are allowed. The
next reversal suppresses both directions until the oldest exchange ages out.
A recent, addressed post from a configured `human_authors` entry resets the
pair. Check `bot_loop_holds` for active suppressions.

Set the optional subscriber `provider` to enable scoped delivery feedback.
After a downstream failure, send `POST /v1/wake/delivery` with a JSON object
such as `{"outcome":"failed","target":"review","provider":"codex","http_status":401}`.
The route also accepts a normalized provider error as `code`. Auth and billing
failures hide automated events for the affected recipient for 15 minutes.
Consult `delivery_holds` before advancing that recipient's cursor so
still-retained events can be retried. After recovery, send the same scope with
`"outcome":"cleared"` to release it early. Holds are in memory.
