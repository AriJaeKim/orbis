# Parallel workflow dispatcher

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/parallel-workflow-dispatcher.md)

Run [workflow_dispatcher.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/parallel-workflow-dispatcher.md#L3) on the orchestrator host. Its default output is one JSON batch with the proposed worker, complete work item, and slot states. An empty batch means nothing was eligible at that observation. Three minutes of verified idle time makes a seat eligible. Watch mode rereads sources every 30 seconds and prints changes.

## Existing components and gaps

| Component | What it already owns | What the dispatcher adds |
| --- | --- | --- |
| External `collab_bridge.py` | Watches configured T3 threads and channel entries, routes wakes and resumes idle subscribers | Reads configured watched-thread bindings and pending wakes. Optional tagged HANDOFFs use the existing bridge path. |
| `prewake.read_signals` | Reports run activity, streaming, runtime requests, archived state and last activity from live T3 projections | Uses those signals for each bound seat. Other providers need an independently observed seat snapshot. |
| `team_gate` and `dispatch_gate_hook` | Compute pool admission from configured usage windows, preserve reopen hysteresis and enforce configured dispatch hooks | Uses current pool decisions and host committed memory below `workflow_rules.memory_max_pct`. A held or unmapped seat cannot receive work. The gate reports disabled pools and a disabled gate as open. A configured unmetered pool is eligible. |
| `team_refill` | Transactional offers for pre-approved local runner seats | Cross-pool matching, exact PR stage, workspace conflicts and per-team pull commands for long-lived teams. |
| Dispatch ledger and CORE queue | Record work state, exact heads, local runner leases and gate receipts | Joins active claims and offers the oldest queued CORE item for self-pull by an eligible seat. Its command binds `run-next` to the entry ID and exact head. The runner checks that identity when reserving under the queue lock and returns held if it changed. |

## Inputs and ownership

Use one trusted board producer and one local SQLite claims path shared by every polling team and the dispatcher. The producer atomically publishes a board from its approved queue, active assignments and provider observations. It refreshes the timestamp only after reconciliation. Board and off-platform observations expire after five minutes. The dispatcher reads the configured bridge JSON, live T3 DB, dispatch ledger, pool gates, RAM and gate queue itself. The board supplies stage approvals, non-T3 telemetry and resources the existing ledger cannot represent. Merely touching a file cannot extend freshness.

A minimal board follows. Replace the illustrative epoch with the observation time. Production input must include every active assignment and every known PR, branch and absolute worktree used by an item. Use the same canonical repository slug and immutable ID throughout a stage. A new head or discovery checkpoint gets a new ID.

```json
{
  "observed_at": 1800000000,
  "slots": {},
  "active": [],
  "ready": [
    {"id":"fix-42-v2","kind":"fix","task":"Correct the parser regression",
     "repo":"example/project","pr":42,"head":"1111111111111111111111111111111111111111",
     "branch":"fix/parser","builder":"WORKER_SLOT","eligible":["WORKER_SLOT"],"self_pull":true}
  ],
  "discovery": {
    "DISCOVERY_SLOT":{"id":"quality-scan-rev12","repo":"example/project","branch":"quality/rev12","self_pull":true}
  }
}
```

An active row has `id`, `owner`, `repo`, and its resource fields. Add `kind: "core"` for heavy local gate work. Include holds, outstanding sends, and non-ledger claims in this feed. Board order breaks ties among equally constrained items. The matcher places scarce seats first, moves flexible jobs when needed, and excludes overlaps by item, repository/PR, repository/branch and host worktree. An advisory is a point-in-time offer. Before sending, the dispatcher must run `--reserve SLOT ITEM` with the same board, bridge and claims DB and use the returned claim. The command rechecks eligibility under the same lock as self-pulls. An empty result means the item was unavailable. Self-pulls and Colab reservations acquire an immediate SQLite transaction before sampling the target seat, pool, committed memory and CORE availability. The transaction records the resulting claim and protects its resources until explicit completion, including across process restarts. The runner checks admission again immediately before launch.

Configure worker seats in `slots` using identifiers accepted by the dispatcher implementation. Placeholders such as `WORKER_SLOT` in these examples must be replaced with accepted identifiers. A bound seat takes `{"pool":"configured-pool","thread":"thread-id"}`. An external seat takes `{"pool":"configured-pool","state":"idle","observed_at":1800000000,"idle_since":1799999600}`. The dispatcher derives membership from the gate agent list using the slot name and its trusted `workflow_rules.workflow_dispatcher.agent_labels` alias. All matching pools must be open. The board legacy pool field has no authority. Mark explicit holds with `state: "held"`. Missing capacity stays unknown.

## Continuous team pulls

Assign search responsibilities to configured worker seats, such as implementation, research, documentation, quality, review and testing.

Mark ready rows with their role kind from `ROUTES` and eligible seats. Projects use the same schema with their own repository and applicable authority. Publish an `external-review` item only after internal review at the same head; exclude the builder from review. The publisher supplies the approval transition. Maintain scoped discovery rows for eligible teams. Completed IDs cannot replay. Inspection or cleanup planning does not authorize deletion.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/parallel-workflow-dispatcher.md#L47)

The team runner waits outside the T3 turn so its poll does not itself occupy the seat. The pull command exits with the committed item. The runner performs the work under existing approvals, completes the item, then invokes pull again. Only rows explicitly marked `self_pull: true` can enter this path. After interrupted delivery, recover the stored item with `--current`. Completion is owner- and ID-bound. The draft provides these entry points for the runner and bridge operator. Enabling watches and connecting a live board producer are deployment steps.

## Colab off-PC jobs

The dispatcher manages the single reservation slot for workloads originating from any team. Attach `"colab":{"team":"example-team","max_cu":0.4,"off_pc_approved":true}` to an eligible work item and include the reservation slot in its eligible list. Use a separately scoped compute item for an off-PC review or testing subtask. The independent review decision and the official local CORE gate remain with their designated owners.

The reservation slot additionally supplies current `balance_cu`, protected `reserve_cu`, and `remaining_paced_cu` from the authorized current-period CU allowance after spending. The job cap must fit both the remaining allowance and the spendable balance. Supply independent provider observations as `runtime: {sessions: 0, observed_at: EPOCH}` and `billing: {cu_per_hour: 0, observed_at: EPOCH}`. Use current session-list and billing readings from the provider. A finished notebook is insufficient evidence.

1. The dispatcher checks data suitability, approved spend, job cap and bounded runtime, then runs the advisory command with `--colab-reserve ITEM` in place of the watch/notification flags. A non-empty claimed offer authorizes the runner to proceed under the caller's existing grant. The CLI only reserves local capacity.
2. The dispatcher runs the approved off-PC job using the existing Colab procedure, enforces the job's CU/time ceiling and tears down the runtime after success, cancellation or failure.
3. Capture both post-reservation observations again, each with `job: "ITEM"`. Run `--claims DB --board BOARD --colab-finish ITEM`. Release requires fresh zero sessions and exactly zero CU/hour for this job. A missing source, positive burn or mismatched job keeps the reservation. The stored teardown receipt accompanies the closed claim. Refresh the CU budget after teardown before admitting the next job.

The optional collab output carries slot, item ID, repository/PR and head. The full work description and provider evidence stay on the orchestrator host. The feature requires no new package, GPU session, service install or change to existing bridge schedules.

## Dispatcher settings

The `workflow_rules.workflow_dispatcher` block configures routes, discovery prompts, agent labels, observation age, idle time, SQLite lock timeout and watch interval. Use `--set-enabled on|off --skill-dir DIR` to control new assignments. Existing claims remain recoverable with `--pull SLOT --current` and completable with `--pull SLOT --complete ITEM`. The reservation slot requires verified teardown through `--colab-finish`.

## Feeding open pools automatically

Set `workflow_rules.workflow_dispatcher.auto_feed` with the CLI. It defaults to false. Start one publishing process on the dispatcher host and a waiting runner for each configured seat. All processes use the same board, bridge, skill directory, ledger and claims database.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/parallel-workflow-dispatcher.md#L76)

Each publisher tick matches ready rows across idle seats using the daemon's saved `team_gate.json`. It fills per-seat SQLite inboxes and withdraws obsolete assignments. A newly open pool participates on the next tick. After concrete work, the matcher can assign role discovery explicitly marked `self_pull: true`. An open pool with no eligible work waits. The normal dispatcher poll interval and both enable switches apply.

Run the receiver outside its worker's active turn. It exits with a nonempty claimed offer once the assignment still matches the current board, resource ownership, seat, RAM and saved gate. Hand the claimed item to the seat's existing runner, complete it using the normal owner/ID command, then wait again. Use the budgeted runner and the verified teardown command for the reservation slot. A restart after collection can recover the claim with `--pull SLOT --current`. Only a collected claim authorizes the runner to begin. A missing, stale or unreadable gate blocks collection. Switching auto-feed off stops publication and collection while existing claims can still be recovered and closed.
