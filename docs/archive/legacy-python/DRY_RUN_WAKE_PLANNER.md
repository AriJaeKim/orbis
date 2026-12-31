# Dry-run wake planner (not a wake integration)

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DRY_RUN_WAKE_PLANNER.md)

> **Status (Rust migration):** [dry_run_wake_planner.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DRY_RUN_WAKE_PLANNER.md#L3) and `tests/test_dry_run_wake_planner.py` were retired in Wave 3 (`#1483`) as an unwired hypothetical prototype. Scheduling and dispatch evaluation are now handled by native Rust `fw-daemon` (`/v1/schedules`, `/v1/dispatch/evaluate`). This document is retained as the historical dry-run contract.

The retired [dry_run_wake_planner.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DRY_RUN_WAKE_PLANNER.md#L5) contained only `plan_wake(data,
now=..., max_age_seconds=...)` and pure validation helpers. It returned a
hypothetical descriptor or the first `blocked` / `unknown` reason. Every result
had `live_execution_allowed: false`; a proposal had `dry_run_only: true`.
There was no enable flag, CLI, transport, scheduler, subprocess, lock, provider
adapter, credential discovery, file/network access or registration with existing
services. Nothing sent, woke, resumed or modified state. (Its fixture test suite
`tests/test_dry_run_wake_planner.py` was retired alongside the script in Wave 3.)

## Trusted caller boundary

This is a decision function, **not an authentication mechanism**. Do not expose
it directly to untrusted JSON and interpret its output as authority. Strings
such as `caller_verified` and a provenance label cannot prove their own truth.
Only trusted caller code may construct the two evidence envelopes after
independent verification. No verifier or mapping from channel text is supplied.
Raw bracketed owner names, acknowledgments, copied receipts, roster entries and
other untrusted claims must never be promoted into verified evidence.

Both `snapshot_evidence` and `authorization` require `trust: caller_verified`,
nonempty `provenance` (a nonsecret reference to independently retained evidence),
`verified_at` within the caller's `max_age_seconds`, and future `expires_at`.
Future verification times and invalid/nonfinite/bool timestamps fail closed.
The caller supplies `now` in the same seconds clock domain; the function reads
no clock. Freshness is only as trustworthy as that caller and clock.

The snapshot verifier attests to the **entire supplied snapshot**: target state,
work identity, pause/approval flags, complete target request history (including
negative evidence of no previous requests), meter applicability and observations,
and conservative cost/horizon bounds. Authorization is separately verified:
`authorized: true`, `owner_id`, `action: wake_for_work`, and exact `target` and
`work` identity matching. An agent's claimed owner is not a human authorization.
This envelope is a deliberate integration precondition, not an implemented
provider authentication path. Incorrect or dishonest verified input can produce
incorrect hypothetical proposals; no claim of cryptographic enforcement is made.

## Input contract

The synthetic `fixture()` in `tests/test_dry_run_wake_planner.py` is a complete
example. Identifiers are explicit nonsecret labels, not discovered personal IDs.

* `target`: `kind` (`dot` or `coding_task`), `host`, `id`. Identities are exact
  case-sensitive tuples and reject empty or surrounding-whitespace labels.
* `work`: `id`, `generation` (nonempty string), `unfinished: true`, `queued: true`.
  Generations must come from the trusted queue; changing a generation merely to
  retry is forbidden. A completed generation must not be reintroduced.
* `task_state`: only `idle` qualifies. Active, paused, awaiting-approval, completed
  or canceled is blocked; any other state is unknown. Separate `paused: false`
  and `pending_approval: false` are both mandatory (missing is not false).
* `history_complete: true`, `history`: every prior request for this exact target,
  across generations. Empty is a verified absence, never a default for missing
  history. Each record has `target`, `work`, `request_id`, `requested_at`,
  `delivery` (`not_attempted`, `uncertain`, `authenticated_receipt`),
  `acknowledgment` (`none`, `claimed`, `verified`), and `execution`
  (`none`, `verified`). These are separate axes, not implications. The trusted
  caller authenticates receipts and independently verifies execution; a claimed
  acknowledgment is retained as only a claim. Missing or malformed axes fail
  closed. Any uncertain delivery blocks regardless of claimed execution.
* Every request for the same generation suppresses a new proposal, including
  requests never attempted or verified executed. There is intentionally no retry
  or reconciliation protocol. A prior different generation also blocks unless
  execution is independently verified. A receipt is not acknowledgment and
  acknowledgment is not execution. This deliberately conservative contract can
  leave abandoned requests held indefinitely.
* Positive `cooldown_seconds` applies since the latest prior target request,
  including earlier executed generations; equality at the boundary qualifies.
  History retention or restart must not erase this evidence or uncertainty holds.
* `applicability_complete: true`, nonempty `required_meters`, and `meters` must
  have exactly the same unique identities: `provider`, `account`, `meter`,
  `window`. Meter identity comparison is case-insensitive, matching the existing
  advisory pacing contract. Unknown applicability cannot be represented by
  silently omitting a window. No meter is inferred from a target name or host.
* Each meter requires `usage_state: known`, `freshness: fresh`, finite
  `usage_percent` in [0, 100], fresh nonfuture `observed_at`, future `reset_at`,
  positive `window_minutes`, and reset no farther than window duration + 60s.
* Every meter also needs `estimated_cost_upper_pct` in (0, 100]: a conservative
  upper bound in **that meter's percentage points** covering request overhead and
  all proposed bounded work. Unknown, zero, negative and nonfinite costs are
  unknown, never free. The trusted caller must include other commitments in its
  conservative usage/cost snapshot; the planner makes no inference about them.
  Positive `cost_horizon_seconds` bounds the entire work duration. Work reaching
  or crossing any reset is blocked; a new observation is required after reset.

## Budget and outcome semantics

Each window is tested separately. Current usage >=99% is held. Projected usage
must be <=99%, preserving the default 1% reserve. An eligible proposal has
`normal` pacing; this does not provide a rate or permission to execute. No percentages are pooled,
no cloud Dot allowance is inferred, and no C-only one-hour reset exception is
implemented. A bound exactly reaching 99% may be proposed from below 99%; a
current reading at 99% remains held even just before reset.

Only the first failure is returned, not a full diagnostic assessment of every
field. Reasons have stable categorical strings and do not echo raw input.
Proposals contain just explicit target/work, structural `idempotency_key`
`[kind, host, id, work_id, generation]`, pacing and cost horizon. They are neither
receipts nor commands nor proof that execution occurred. They do not carry any
credentials or executable payload.

## Race / idempotence limits and future arbitration

The function does **not** reserve work, budget, a generation or a send slot.
Two callers with identical snapshots produce identical proposals; that is
determinism, not exactly-once delivery. A discarded or repeated dry run has no
effect on request history. Caller input must remain stable for the duration of
the call; it is not a concurrent snapshot facility.

A future live integration requires separate review and authorization. It must
reverify target ownership, scope, pause/approval state, queue generation, all
usage/costs and freshness under coordinated durable arbitration immediately
before reserving the structural key and budget. It must durably record the
request before sending, bind receipts to that request/target/generation, retain
ambiguous outcomes without automatic retry, and distinguish authenticated
delivery from acknowledgment and verified execution. External writers and
erased history preclude global exactly-once claims. No live sender should treat
this planner's positive result alone as permission to act.

Existing contracts: `PACING_POLICY.md`, `COLLAB_UNCERTAIN_DELIVERY.md`,
[PROTOCOL.md](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DRY_RUN_WAKE_PLANNER.md#L123). No changes to those contracts or existing default
service behavior are included in this standalone experiment.
