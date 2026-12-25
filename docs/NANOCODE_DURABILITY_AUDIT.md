# Restart durability audit (BL-0035)

Orbis already follows most of the four durability patterns in this audit. One gap loses user work: **a prompt waiting for a usage limit to reset exists only in memory, so any daemon restart drops it without notice.** Two medium gaps affect error exits and a damaged completion store. The rest are low.

**Scope.** Source reading at commit `0df1527`. Line numbers refer to that commit. Nothing was crashed or power-cycled, and the Rust tests were not run for this audit. No daemon code changes here.

**Source of the patterns.** The backlog item names four Nanocode patterns: atomic rename with fsync, idempotent crash windows, WAL checkpoint safety and orphan lock recovery. The Nanocode source was not available during the audit, so this checks Orbis against those four patterns as general practice. It is not a comparison with Nanocode code.

Paths are relative to `rust/crates/fw-daemon/src/` unless they start with `fw-core/`, which means `rust/crates/fw-core/src/`.

The backlog item names `web_host_routes/held_prompt/durable.rs`. **That file does not exist.** Held prompts live in `web_host_routes/held_prompt.rs`, which has no storage code. Finding D1 covers this.

## Summary

| ID | Severity | Gap | Pattern |
|---|---|---|---|
| D1 | High when `usage_limit_recovery` is on | Held prompts are lost on restart | Crash windows |
| D2 | Medium | An error in the main loop skips the ordered shutdown | Crash windows |
| D3 | Medium | A damaged completion outbox disables delivery until someone repairs it by hand | Crash windows |
| D4 | Low | A write that was published can be reported as failed | Atomic rename |
| D5 | Low | Temporary files left by a crash are never removed | Atomic rename |
| D6 | Low | SQLite sync level is implicit and a blocked checkpoint is not reported | WAL |
| D7 | Low | A two-file read is described as atomic but is not | Crash windows |
| D8 | Low | Sync errors on schedule start markers are ignored | Atomic rename |
| D9 | Low | Closing the terminal (`SIGHUP`) skips graceful shutdown | Crash windows |

## What already holds

### Atomic rename and fsync

- `storage.rs:426-514` writes a uniquely named temporary file beside the target, syncs it (`storage.rs:470`), renames it (`storage.rs:506`) and syncs the directory (`storage.rs:507`). Windows uses a write-through replace (`storage.rs:488-492`).
- `unix_dir.rs:95-111` does the same through directory handles and records whether the rename happened (`unix_dir.rs:104`).
- The wake inbox (`wake_inbox/durable.rs:78-84`), execution journal (`execution_journal.rs:214`), steer queue (`web_host_routes/steer_journal.rs:322`) and heartbeat (`runtime/daemon_loop.rs:678`) all use these helpers.
- Thread logs sync each append (`threads/log_io.rs:732-733`) and cut a torn tail before the next one (`threads/log_io.rs:722-723`).

### Crash windows

- **Turns.** An attempt is stored as `accepted` before launch, and a repeated ID never starts a second one (`web_host_routes/durable_turn.rs:210-232`). Launch and finish check the owner (`web_host_routes/durable_turn.rs:329-338`, `web_host_routes/durable_turn.rs:362-370`). Startup marks a dead owner's attempts `interrupted` and does not replay them (`web_host_routes/durable_turn.rs:160-172`).
- **Wake order.** The inbox saves its sequence number before any other file, so a crash can leave a gap but never reuse a number (`wake_inbox/durable.rs:76-78`). Memory changes only after the disk write succeeds.
- **Partial batches.** The primary daemon publishes a waiting batch and removes it in the same file write (`wake_inbox/durable.rs:529-534`), so a repeated startup does not publish it twice.
- **Wake acknowledgements.** One acknowledgement can span several files, and those writes are not one transaction (`wake_inbox/durable.rs:78-101`). The assistant reply also records which wakes it used (`web_host_routes/prompt_execution_response.rs:102-106`), and the next prompt settles any that were missed (`web_host_routes/prompt_api.rs:151-163`). A crash after the provider starts but before its reply is saved still delivers the wake again. That is at-least-once delivery, and it is the safe choice.
- **Unknown outcomes.** A submitted request whose owner died becomes `OutcomeUnknown` rather than being retried (`execution_journal.rs:239-255`).

### WAL checkpoint safety

- Maintenance runs outside transactions (`db_maintenance.rs:214-216`), uses SQLite's own `wal_checkpoint(TRUNCATE)` and treats a busy result as normal (`db_maintenance.rs:223-233`). It never deletes a `-wal` file itself.
- The first switch to WAL is serialized between processes (`web_host_routes/durable_turn.rs:64-65`), and redirected database side files are refused (`web_host_routes/durable_turn.rs:66-69`).
- The daemon does not checkpoint at shutdown. SQLite replays the WAL on the next open, so this is not a loss.

### Orphan lock recovery

- Writer locks are operating system locks on a stable file (`fw-core/storage/locks.rs:121-127`). The system releases them when a process dies, so there is no stale file to clean up. The single-daemon lock works the same way (`storage.rs:325-339`).
- Records that name an owner store its PID and start time. An owner counts as gone only if the process is dead or the start times differ. An unknown start time never proves reuse (`fw-core/storage/locks.rs:153-168`, `execution_journal.rs:63-66`).

## Findings and fixes

### D1. Held prompts are lost on restart

When a provider reports a usage limit, the interrupted turn is held and resumed after the reset. The hold is an in-memory map (`web_host_routes.rs:448`), created empty at startup (`web_host_routes/host_config.rs:92-95`). The only production path that adds a new hold is the usage-limit branch (`web_host_routes/prompt_execution_response.rs:320-331`). Nothing writes it to disk or rebuilds it.

**Effect.** Resets can be hours away. A restart, update or crash in that time removes the hold. The thread keeps its messages, but "Continue where you left off." is never sent and nothing tells the user. The feature is off unless `usage_limit_recovery.enabled` is true (`runtime/options.rs:331`).

**Related.** At 256 holds, a new one is dropped without a log line (`web_host_routes/host_config.rs:183-186`).

**Fix.**

1. Save holds to a private sidecar such as `held-prompts.json` with `storage::atomic_private`, under a sidecar lock. Write it before returning the quota error.
2. Store the thread, last message ID, provider, model, project, effort, delegate settings, permission limits and reset time. Do not store prompt text. The resume text is a constant.
3. On primary startup, load the holds and drop any whose thread no longer matches (`matches_thread`, `web_host_routes/held_prompt.rs:61-67`).
4. Resume under a fixed prompt ID built from the thread and last message ID, so `Journal::start` refuses a second launch. Remove the hold only after that row is stored.
5. Log and surface a hold that is refused because the map is full.

**Tests.** Reopen before and after the reset time. Crash between storing the turn and removing the hold, and expect one launch. Tighten a permission limit while the daemon is down, and expect the tighter limit.

### D2. A main loop error skips the ordered shutdown

A normal stop drains the failover lease, tells connected clients and then stops workers (`runtime/daemon_loop.rs:756-788`). Several errors inside the loop return early instead: the stop-file check (`runtime/daemon_loop.rs:629`), the heartbeat write (`runtime/daemon_loop.rs:678`), the local API (`runtime/daemon_loop.rs:731`) and the dispatch check (`runtime/daemon_loop.rs:750`).

**Effect.** One failed heartbeat write, for example on a full disk, ends the daemon without the lease handoff or the draining notice. Workers with drop handlers still stop.

**Fix.** Run the loop body in an inner function that returns a result, then always run the shutdown block and return the error afterwards. Treat a heartbeat write error as a degraded state: log it, retry on the next poll, and exit only after repeated failures.

**Tests.** Make the heartbeat write fail once and expect the daemon to continue. Make it fail repeatedly and expect the lease drain to run before exit.

### D3. A damaged completion outbox needs manual repair

If `completion-outbox.json` cannot be read, startup prints one line and continues with an unavailable inbox (`runner/service.rs:226-229`). New delegates are then refused (`runner/service/dispatch.rs:124-126`). The original file is kept, which is correct. A damaged side file has a narrower effect: its own events stop, and other events continue (`wake_inbox/durable.rs:280-319`).

**Effect.** Every restart repeats the same state. The cause is printed only to standard error, which a background service may not show. Users see delegates fail with `completion_outbox_unavailable`.

**Fix.** Report the unavailable store and its file name in `--status --json` and `fleet-watch doctor --json`. Add an explicit repair command that moves the damaged file aside, keeps it, and rebuilds from delegate records. Never repair automatically.

**Tests.** Start with a truncated outbox. Expect a visible status, an unchanged file, and recovery only after the repair command.

### D4. A published write can be reported as failed

After the rename, a directory sync error is returned as an ordinary failure (`storage.rs:506-512`). The new content is already visible.

**Effect.** The inbox reports failure and reloads from disk on the next change, so its state stays correct. A mailbox sender without a `dedupe_key` may retry and create a second message, because only a key prevents duplicates (`wake_inbox/mailbox.rs:434-446`).

**Fix.** Return a distinct "published, durability unknown" result, as `unix_dir.rs:104` already does. For mailbox sends, treat it as accepted and log a warning.

### D5. Temporary files are never swept

Temporary files are removed by a drop handler (`storage.rs:397-402`), which does not run after `SIGKILL` or power loss. Readers skip leftovers (`threads/delegates.rs:407-409`), but no cleanup was found.

**Effect.** Slow disk growth, bounded by the number of crashes. A leftover can hold a copy of private state.

**Fix.** At primary startup, remove regular `.fw-<nonce>.tmp` files older than one day from the known state directories. Do not follow links. The age limit protects a second daemon that shares the directory.

### D6. SQLite sync level and blocked checkpoints

- Neither the turn journal (`web_host_routes/durable_turn.rs:74-77`) nor the backlog (`backlog/mod.rs:216-218`) sets `synchronous`. SQLite's documented default is `FULL`, which syncs each commit in WAL mode. The build flags of the bundled library were not checked.
- `journal_size_limit` is set only on the short-lived maintenance connection (`db_maintenance.rs:217`), not on the long-lived ones.
- The maintenance ticker logs failures but ignores a busy checkpoint (`db_maintenance.rs:197-201`), so a reader that blocks every pass goes unnoticed.

**Fix.** Set `PRAGMA synchronous=FULL` and the size limit where each canonical store is opened, and test the values. Log a warning with the WAL size after several busy passes in a row.

### D7. A two-file read is not atomic

`queued_t3_ids` reads the outbox and then the mailbox without the lock (`wake_inbox/durable.rs:504-514`). Its comment calls this an atomic snapshot. If a writer saves both files between the reads, the mailbox can hold a sequence newer than the outbox copy, and validation rejects it (`wake_inbox/mailbox.rs:260-262`).

**Effect.** None today. The caller keeps all receipts when the read fails (`execution_journal.rs:355-356`).

**Fix.** Correct the comment and state that callers must treat an error as "keep". Retry once if the outbox changed during the read.

### D8. Schedule start markers ignore sync errors

`ensure_started_marker` discards file and directory sync errors (`schedules/artifacts.rs:208-214`).

**Effect.** After power loss the marker may be missing even though the run began. Whether that can repeat a scheduled run was not traced.

**Fix.** Trace the claim path first. If the marker is evidence for deduplication, return the error and refuse the launch. If not, log it.

### D9. `SIGHUP` skips graceful shutdown

Only `SIGINT` and `SIGTERM` are handled on Unix (`runtime/signals.rs:36`). Closing the terminal of a foreground daemon ends it at once. The recovery paths above still apply, so this costs the handoff and notices, not stored data.

**Fix.** Handle `SIGHUP` like `SIGTERM`, unless the process was started to ignore it.

## Suggested order

1. **D1**, as its own change with the crash tests above.
2. **D2**, then **D3**.
3. **D4** and **D5** together, since both change `storage.rs`.
4. **D6** to **D9** as small follow-ups.

## Not covered

- Fault injection, power-loss tests and filesystem-specific behavior.
- macOS full-flush behavior for SQLite.
- Windows crash behavior beyond reading the replace call.
- Desktop, Android and iOS client storage.
