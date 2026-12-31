# Balance input refresher (source-only until signoff)

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/BALANCE_REFRESH.md)

The legacy refresh command ran with explicit --config,
--queue, --claude-source, --status-source, --output and --work-dir paths.
Before signoff, --output must name a scratch file, not an installed daemon file.

The caller config supplies two complete source/plan bindings, flat per-window
cost estimates, fit assertions and channel. Costs are estimates, not measured
agent costs. The script replaces task_id, owner and each usage_upper_pct:
min(100, ceil(saved usage_percent) + 1). The one-point pad is a chosen estimate
of current usage, not a future-usage guarantee. Frozen copies of the same saved
snapshots feed builder and runner. Nothing requests provider readings or modifies
saved meters.

The daemon heartbeat and per-source checks must still be fresh. The Claude
meter is written independently, about every ten minutes. With a 120-second
daemon interval its write can be at most 660 seconds old (one minute of
scheduling margin), or less if the caller requests a tighter age. The Claude
observation and the Codex meter retain their own age limits. Future or
inconsistent timestamps are not accepted.

If a Claude write is newer than the daemon's last check, or its observation
timestamp differs from the daemon's projection, refresh polls for a newer
`status.json` update that agrees with the current Claude meter file. Polling
runs every 5 seconds, bounded at 240 seconds. An updated heartbeat with an old
or incomplete projection does not end the wait. Refresh validates all sources
together at the new time and refuses if they still disagree. Other initial
failures do not trigger a retry.

When a saved source is refused, the JSON result identifies the source and check,
for example `{"ok":false,"reason":"source_stale","source":"claude","check":"written_at"}`.
The diagnostics do not include raw records, paths or exception text.

Task selection uses owned open rows under To-Do, In Progress or Needs Review.
Parked/held/done and unclaimed/ambiguous rows are ignored. Owners C or Mai may
have a role suffix; a row naming both is ambiguous. A stable title hash supplies
task_id; titles are not emitted. Selection is advisory only, not dispatch or queue
reprioritization. No matching row means no writes.

An optional `queue_selection` object in the refresher's caller config controls
the primary task selection. Its defaults are:

```json
{"queue_selection":{"enabled":true,"state_order":["queued","in_progress","review"],"skip_reviewer_turn":true}}
```

`state_order` must list each of those states once. They map to the row states
Queued/to-do, In Progress, and Ready/Needs Review, respectively. File order
breaks ties. With `skip_reviewer_turn` on, a review row is skipped only when
its next step starts with a reviewer other than the owner. Reviewer aliases
are matched without regard to case. With `enabled:false`, the first eligible
row in file order wins with no reviewer-turn filtering. The switch does not
change per-agent work titles. Invalid configuration refuses the refresh.

Rows with a next-due ISO date after the run's UTC date are not open yet; an
unparseable next-due date is unknown and skipped, not assumed due.

The output-specific refresh lock preserves fresh locks. A lock older than600s
is unlinked and retaken exclusively, with stale_lock_replaced reported. A
kernel-released OS guard spans takeover and the entire run so another current
refresher cannot overlap even an old active lock. Its sidecar is never deleted.
Builder and runner use disposable staging. The final input is
validated and published atomically only after both succeed and the queue, read
again, still selects the same task_id and owner (at the run's original time).
Edits elsewhere in the shared queue can land during projection polling or work
selection. A different selected row, a changed owner, no owned row, changed
candidate work titles after selection, or an oversized queue refuses the run
with queue_changed. Refusals preserve previous input, which ages out normally. Returned
decide output is diagnostic only; no message or reminder state is delivered.

usage-ledger/balance-refresh.schedule.json is an inert OFF definition:
enabled=false, registered=false, interval_seconds=900. It creates no OS task,
daemon change or workflow entry. Replace placeholders and register only through
the separately approved scheduler after C signoff. Caller max_age_seconds may
be1800; producer-specific tighter limits still apply.
The installer includes refresher, assertions builder, runner and writer.
The approved schedule references <skill>/scripts/usage_balance_refresh.py,
not a worktree. Installation alone is not evidence of scheduler registration
or a running refresher; verify installed imports before activation.

Example (all paths explicit):
[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/BALANCE_REFRESH.md#L82)

Task-cost training, labels, audit/build and partial-source mode are intentionally
absent from this flat-estimate path. Historical cost research remains separate.
