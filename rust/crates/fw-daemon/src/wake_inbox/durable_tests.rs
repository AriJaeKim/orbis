use super::*;
use crate::storage::tests::temp_root;

fn complete(inbox: &WakeInbox, id: &str) -> io::Result<()> {
    inbox.complete_delegate(
        "parent",
        id,
        json!({"run_id":id,"parent_thread_id":"parent"}),
        "now".into(),
    )
}

#[test]
fn repeated_refresh_errors_preserve_events_and_rearm_after_repair() {
    let dir = crate::storage::tests::TempDir::new("inbox-refresh-log");
    let inbox = WakeInbox::open(dir.path()).unwrap();
    complete(&inbox, "first").unwrap();
    let path = dir.path().join("completion-outbox.json");
    let good = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"{").unwrap();
    for _ in 0..3 {
        assert_eq!(inbox.poll(None, 0, 10).events.len(), 1);
    }
    assert_eq!(inbox.refresh_log.suppressed(), 2);
    std::fs::write(&path, good).unwrap();
    assert_eq!(inbox.poll(None, 0, 10).events.len(), 1);
    std::fs::write(&path, b"{").unwrap();
    assert_eq!(inbox.poll(None, 0, 10).events.len(), 1);
    assert_eq!(inbox.refresh_log.suppressed(), 0);
}

#[test]
fn sidecar_warnings_retry_independently_without_losing_completions() {
    let dir = crate::storage::tests::TempDir::new("sidecar-retry");
    let inbox = WakeInbox::open(dir.path()).unwrap();
    complete(&inbox, "one").unwrap();
    let disk = inbox.disk.as_ref().unwrap();
    let paths = [disk.pr_events_path(), dir.path().join(account::FILE), disk.mailbox_path()];
    let logs = [&disk.pr_log, &disk.account_log, &disk.mailbox_log];
    for path in &paths {
        std::fs::write(path, b"{").unwrap();
    }
    let poll = || {
        let page = inbox.poll(Some("parent"), 0, 10);
        assert_eq!(page.events[0].payload["run_id"], "one");
        assert_eq!(inbox.refresh_log.suppressed(), 0);
    };
    for _ in 0..3 {
        poll();
    }
    assert_eq!(logs.map(LogThrottle::suppressed), [2, 2, 2]);
    for (index, path) in paths.iter().enumerate() {
        let before = logs.map(LogThrottle::suppressed);
        std::fs::remove_file(path).unwrap();
        poll();
        std::fs::write(path, b"{").unwrap();
        poll();
        for (other, log) in logs.iter().enumerate() {
            assert_eq!(log.suppressed(), if other == index { 0 } else { before[other] + 2 });
        }
    }
}

#[test]
fn another_producer_flushing_an_expired_batch_ends_the_warning() {
    let mut inbox = WakeInbox::new();
    let group = DelegateBatch::from_fields(Some("group".into()), Some(2)).unwrap().unwrap();
    inbox.register_batch_member("parent", &group, "one", || Ok::<_, ()>(())).unwrap();
    complete(&inbox, "one").unwrap();
    inbox.lock_state().batches.values_mut().next().unwrap().deadline = Some(Instant::now());
    inbox.unavailable = true;
    for _ in 0..3 {
        assert!(inbox.poll(Some("parent"), 0, 10).events.is_empty());
    }
    assert_eq!(inbox.batch_log.suppressed(), 2);
    inbox.unavailable = false;
    inbox.push("other", KIND_PR_UPDATE, json!({}), "now");
    let events = inbox.poll(Some("parent"), 0, 10).events;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, KIND_DELEGATE_COMPLETION_BATCH);
    assert_eq!(inbox.batch_log.suppressed(), 0);
}

#[test]
fn corrupt_pr_sidecar_preserves_delegate_delivery_and_recovery_data() {
    let dir = temp_root("bad-pr-sidecar");
    let inbox = WakeInbox::open(&dir).unwrap();
    complete(&inbox, "first").unwrap();
    let path = dir.join("pr-wake-outbox.json");
    std::fs::write(&path, b"{").unwrap();
    let reopened = WakeInbox::open(&dir).unwrap();
    complete(&reopened, "second").unwrap();
    let payload = json!({"event":"merged", "unwatched":true});
    assert_eq!(reopened.push("owner", KIND_PR_UPDATE, payload, "now"), 0);
    assert_eq!(std::fs::read(&path).unwrap(), b"{");
    let pending = WakeInbox::open(&dir).unwrap().pending_for_prompt("parent");
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].payload["run_id"], "first");
    assert_eq!(pending[1].payload["run_id"], "second");
}

#[test]
fn unapplied_completions_survive_pressure_and_restart() {
    let dir = temp_root("delegate-pressure");
    let inbox = WakeInbox::open(&dir).unwrap();
    inbox
        .update(&mut inbox.lock_state(), |state| {
            for n in 0..=MAX_INBOX_EVENTS {
                let id = format!("run-{n}");
                state.push(
                    "parent",
                    KIND_DELEGATE_COMPLETION,
                    json!({"run_id":id,"parent_thread_id":"parent"}),
                    "now".into(),
                    vec![id],
                );
                state.push("other", KIND_PR_UPDATE, json!({}), "now".into(), vec![]);
            }
        })
        .unwrap();
    let reopened = WakeInbox::open(&dir).unwrap();
    let pending = reopened.pending_for_prompt("parent");
    assert_eq!(pending.len(), MAX_INBOX_EVENTS + 1);
    reopened.mark_applied_to_prompt(&pending.iter().map(|e| e.sequence).collect());
    assert_eq!(
        WakeInbox::open(&dir).unwrap().events_for("parent").len(),
        MAX_INBOX_EVENTS
    );
}

#[test]
fn terminal_pr_survives_history_pressure_and_rollback_format() {
    let dir = temp_root("terminal-pressure");
    let inbox = WakeInbox::open(&dir).unwrap();
    let payload = json!({"event":"merged", "unwatched":true});
    let seq = inbox.push("owner", KIND_PR_UPDATE, payload, "now");
    assert_eq!(seq, 1);
    inbox
        .update(&mut inbox.lock_state(), |state| {
            for _ in 0..=MAX_INBOX_EVENTS {
                state.push("other", KIND_PR_UPDATE, json!({}), "now".into(), vec![]);
            }
        })
        .unwrap();
    complete(&inbox, "run").unwrap();
    let snapshot: Snapshot =
        serde_json::from_slice(&std::fs::read(dir.join("completion-outbox.json")).unwrap())
            .unwrap();
    assert!(snapshot.discarded_through > seq);
    assert_eq!(snapshot.events.len(), 1);
    assert_eq!(snapshot.events[0].event.kind, KIND_DELEGATE_COMPLETION);
    let restarted = WakeInbox::open(&dir).unwrap();
    assert_eq!(restarted.pending_for_prompt("owner")[0].sequence, seq);
    restarted.mark_applied_to_prompt(&HashSet::from([seq]));
    assert!(
        WakeInbox::open(&dir)
            .unwrap()
            .pending_for_prompt("owner")
            .is_empty()
    );
}

#[test]
fn pending_terminal_backlog_can_exceed_history_limit() {
    let dir = temp_root("terminal-backlog");
    let inbox = WakeInbox::open(&dir).unwrap();
    let payload = json!({"event":"closed", "unwatched":true});
    inbox
        .update(&mut inbox.lock_state(), |state| {
            for _ in 0..=MAX_INBOX_EVENTS {
                state.push(
                    "owner",
                    KIND_PR_UPDATE,
                    payload.clone(),
                    "now".into(),
                    vec![],
                );
            }
        })
        .unwrap();
    let other = WakeInbox::open(&dir).unwrap();
    complete(&other, "run").unwrap();
    assert_eq!(
        other.pending_for_prompt("owner").len(),
        MAX_INBOX_EVENTS + 1
    );
    inbox.mark_applied_to_prompt(&(1..=MAX_INBOX_EVENTS as u64).collect());
    let restarted = WakeInbox::open(&dir).unwrap();
    assert_eq!(restarted.pending_for_prompt("owner").len(), 1);
    assert_eq!(restarted.pending_for_prompt("parent").len(), 1);
    // Neither pending wake counts toward the applied history limit.
    assert_eq!(restarted.poll(None, 0, 1).discarded_through, 0);
    restarted.push("other", KIND_PR_UPDATE, json!({}), "now");
    assert_eq!(restarted.poll(None, 0, 1).discarded_through, 1);
}

#[test]
fn terminal_pr_survives_restart_and_shared_ack() {
    let dir = temp_root("terminal-pr");
    let first = WakeInbox::open(&dir).unwrap();
    for event in ["merged", "closed"] {
        let payload = json!({"event":event, "unwatched":true});
        assert_ne!(first.push("owner", KIND_PR_UPDATE, payload, "now"), 0);
    }
    let second = WakeInbox::open(&dir).unwrap();
    assert_eq!(second.pending_for_prompt("owner").len(), 2);
    assert!(second.pending_for_prompt("other").is_empty());
    second.mark_applied_to_prompt(&HashSet::from([1]));
    complete(&first, "other-run").unwrap();
    let restarted = WakeInbox::open(&dir).unwrap();
    let pending = restarted.pending_for_prompt("owner");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].payload["event"], "closed");
    assert_eq!(restarted.events_for("owner").len(), 2);
}

#[test]
fn durable_pr_cursor_survives_restart_and_shared_writers_merge_acks() {
    let dir = temp_root("shared-outbox");
    let a = WakeInbox::open(&dir).unwrap();
    let b = WakeInbox::open(&dir).unwrap();
    let cursor = a.push("parent", KIND_PR_UPDATE, json!({"private":"pr"}), "now");
    assert_eq!(cursor, 1);
    assert_eq!(WakeInbox::open(&dir).unwrap().latest_sequence(), cursor);
    complete(&b, "b").unwrap();
    let page = b.poll(None, cursor, 2);
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].sequence, 2);
    complete(&a, "a").unwrap();
    assert_eq!(a.events_for("parent").len(), 3);
    b.mark_applied_to_prompt(&HashSet::from([2]));
    complete(&a, "a").unwrap();
    complete(&b, "c").unwrap();
    let restarted = WakeInbox::open(&dir).unwrap();
    assert_eq!(restarted.latest_sequence(), 4);
    assert_eq!(restarted.poll(None, cursor, 4).events.len(), 3);
    assert_eq!(
        restarted
            .pending_for_prompt("parent")
            .iter()
            .map(|e| e.sequence)
            .collect::<Vec<_>>(),
        [3, 4]
    );
}

#[test]
fn durable_shared_writer_preserves_pending_batch_and_flushes_once() {
    let dir = temp_root("shared-batch");
    let a = WakeInbox::open(&dir).unwrap();
    let batch = DelegateBatch::from_fields(Some("group".into()), Some(2))
        .unwrap()
        .unwrap();
    for id in ["first", "second"] {
        a.register_batch_member("parent", &batch, id, || Ok::<_, ()>(()))
            .unwrap();
    }
    complete(&a, "first").unwrap();
    let b = WakeInbox::open_for_role(&dir, true).unwrap();
    assert!(b.poll(None, 0, 4).events.is_empty());
    assert_eq!(b.push("parent", KIND_PR_UPDATE, json!({}), "now"), 1);
    complete(&a, "second").unwrap();
    complete(&b, "first").unwrap();
    let page = WakeInbox::open(&dir).unwrap().poll(None, 0, 4);
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].kind, KIND_DELEGATE_COMPLETION_BATCH);
    assert_eq!(page.events[0].payload["timed_out"], false);
    assert_eq!(page.events[0].sequence, 2);
}

#[test]
fn durable_outbox_failed_mutations_publish_nothing() {
    let dir = temp_root("failed-outbox");
    let inbox = WakeInbox::open(&dir).unwrap();
    complete(&inbox, "first").unwrap();
    let path = dir.join("completion-outbox.json");
    let good = std::fs::read(&path).unwrap();
    std::fs::write(&path, "invalid").unwrap();
    assert!(complete(&inbox, "second").is_err());
    inbox.mark_applied_to_prompt(&HashSet::from([1]));
    assert_eq!(inbox.push("parent", KIND_PR_UPDATE, json!({}), "now"), 0);
    assert_eq!(inbox.latest_sequence(), 1);
    assert_eq!(inbox.pending_for_prompt("parent").len(), 1);
    std::fs::write(&path, good).unwrap();
    complete(&inbox, "second").unwrap();
    assert_eq!(inbox.latest_sequence(), 2);
    let unavailable = WakeInbox::unavailable();
    assert!(complete(&unavailable, "first").is_err());
    assert_eq!(unavailable.latest_sequence(), 0);
}

fn pr_event(event: &str) -> Value {
    json!({"watch_id":"pr_1", "event":event, "unwatched":false})
}

#[test]
fn nonterminal_pr_wakes_survive_restart_once_in_their_own_sidecar() {
    let dir = temp_root("nonterminal-pr");
    let first = WakeInbox::open(&dir).unwrap();
    for event in ["checks_failed", "conflict", "review_changed"] {
        assert_ne!(first.push("owner", KIND_PR_UPDATE, pr_event(event), "now"), 0);
    }
    // Rollback binaries read only the terminal file, which stays free of these rows.
    let terminal: Vec<Value> =
        serde_json::from_slice(&std::fs::read(dir.join("pr-wake-outbox.json")).unwrap()).unwrap();
    assert!(terminal.is_empty());
    let second = WakeInbox::open(&dir).unwrap();
    let pending = second.pending_for_prompt("owner");
    assert_eq!(pending.len(), 3);
    assert_eq!(pending[0].payload["event"], "checks_failed");
    second.mark_applied_to_prompt(&HashSet::from([1, 2]));
    // A peer write merges the acknowledgement; the next restart delivers only the rest.
    complete(&first, "other-run").unwrap();
    let restarted = WakeInbox::open(&dir).unwrap();
    let pending = restarted.pending_for_prompt("owner");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].payload["event"], "review_changed");
}

#[test]
fn pending_nonterminal_pr_wakes_are_bounded_and_corrupt_sidecar_fails_closed() {
    let dir = temp_root("nonterminal-cap");
    let inbox = WakeInbox::open(&dir).unwrap();
    inbox
        .update(&mut inbox.lock_state(), |state| {
            for _ in 0..MAX_INBOX_EVENTS + 8 {
                state.push("owner", KIND_PR_UPDATE, pr_event("checks_failed"), "now".into(), vec![]);
            }
        })
        .unwrap();
    let restarted = WakeInbox::open(&dir).unwrap();
    let pending = restarted.pending_for_prompt("owner").len();
    assert_eq!(pending, MAX_PENDING_PR_EVENTS);
    std::fs::write(dir.join(PR_EVENTS_FILE), "bad").unwrap();
    let degraded = WakeInbox::open(&dir).unwrap();
    assert_eq!(degraded.push("owner", KIND_PR_UPDATE, pr_event("conflict"), "now"), 0);
}

#[test]
fn refresh_reuses_unchanged_sidecars_and_rechecks_coarse_stamps() {
    let dir = temp_root("wake-selective-refresh");
    let inbox = WakeInbox::open(&dir).unwrap();
    let peer = WakeInbox::open(&dir).unwrap();
    assert_eq!(inbox.push("owner", KIND_PR_UPDATE, pr_event("conflict"), "now"), 1);
    let path = dir.join(PR_EVENTS_FILE);
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    let meta = file.metadata().unwrap();
    std::fs::write(&path, vec![b'!'; meta.len() as usize]).unwrap();
    file.set_modified(meta.modified().unwrap()).unwrap();
    drop(file);
    // A peer changes only the completion snapshot. Simulate a coarse PR
    // timestamp explicitly so this check works on every supported filesystem.
    complete(&peer, "run").unwrap();
    let mut state = inbox.lock_state();
    let disk = inbox.disk.as_ref().unwrap();
    let mut stamps = disk.stamps();
    stamps[0] = None;
    state.disk_stamps = Some((Instant::now(), stamps));
    inbox.refresh_if_changed(&mut state).unwrap();
    assert_eq!(state.events.len(), 2);
    state.disk_stamps.as_mut().unwrap().0 -= Duration::from_secs(3);
    inbox.refresh_if_changed(&mut state).unwrap();
    assert_eq!(state.events.len(), 1);
    assert_eq!(state.events[0].event.thread_id, "parent");
}

#[test]
fn sqlite_v09_outbox_import_and_json_only_restore() {
    use crate::execution_journal::state_store_tests::{future, original};
    use crate::storage::tests::TempDir;
    use std::fs;

    let dir = TempDir::new("import-outbox");
    let path = dir.path().join("completion-outbox.json");
    let db = path.with_extension("sqlite3");
    let fixture = br#"{"version":1,"sequence":1,"discarded_through":0,"batches":[],
      "events":[{"event":{"sequence":1,"thread_id":"parent","kind":"delegate_completion",
        "emitted_at":"now","payload":{"run_id":"one","parent_thread_id":"parent"}},
        "applied_to_prompt":false,"completed_batch_runs":["one"]}]}"#;
    fs::write(&path, fixture).unwrap();
    let inbox = WakeInbox::open(dir.path()).unwrap();
    assert_eq!(inbox.events_for("parent").len(), 1);
    assert_eq!(fs::read(&path).unwrap(), fixture);
    complete(&inbox, "two").unwrap();
    original(&db, "snapshot", fixture, 1);
    let rollback = fs::read(&path).unwrap();
    let old: Snapshot = serde_json::from_slice(&rollback).unwrap();
    assert_eq!(old.events.len(), 2);
    assert_eq!(old.events[1].event.payload["run_id"], "two");
    let restored = TempDir::new("restore-outbox");
    fs::write(restored.path().join("completion-outbox.json"), &rollback).unwrap();
    assert_eq!(WakeInbox::open(restored.path()).unwrap().events_for("parent"), inbox.events_for("parent"));
    fs::remove_file(&path).unwrap();
    assert_eq!(WakeInbox::open(dir.path()).unwrap().latest_sequence(), 2);
    assert_eq!(fs::read(&path).unwrap(), rollback);
    future(&db);
    assert!(complete(&inbox, "three").is_err());
    assert_eq!(fs::read(&path).unwrap(), rollback);
}

#[test]
fn v09_successor_after_new_write_advances_sqlite_without_reusing_sequences() {
    use crate::execution_journal::state_store_tests::original;
    use crate::storage::tests::TempDir;
    use std::fs;
    let dir = TempDir::new("outbox-reupgrade");
    let path = dir.path().join("completion-outbox.json");
    let fixture = br#"{"version":1,"sequence":4,"events":[],"batches":[],"discarded_through":0}"#;
    fs::write(&path, fixture).unwrap();
    let inbox = WakeInbox::open(dir.path()).unwrap();
    complete(&inbox, "new").unwrap();
    drop(inbox);
    let before = fs::read(&path).unwrap();
    let mut old: Snapshot = serde_json::from_slice(&before).unwrap();
    assert_eq!(old.sequence, 5);
    old.sequence += 1;
    old.events[0].applied_to_prompt = true;
    let successor = serde_json::to_vec(&old).unwrap();
    fs::write(&path, &successor).unwrap();
    let reopened = WakeInbox::open(dir.path()).unwrap();
    assert_eq!(reopened.latest_sequence(), 6);
    assert!(reopened.pending_for_prompt("parent").is_empty());
    original(&path.with_extension("sqlite3"), "snapshot", fixture, 1);
    fs::write(&path, before).unwrap();
    assert!(WakeInbox::open(dir.path()).is_err());
    fs::remove_file(&path).unwrap();
    let restored = WakeInbox::open(dir.path()).unwrap();
    assert_eq!(fs::read(&path).unwrap(), successor);
    complete(&restored, "next").unwrap();
    assert_eq!(restored.latest_sequence(), 7);
}

#[test]
fn queued_ids_never_migrate_lock_or_repair_an_export() {
    use crate::storage::tests::TempDir;
    use std::fs;
    let dir = TempDir::new("outbox-read-only");
    let path = dir.path().join("completion-outbox.json");
    fs::write(&path, br#"{"version":1,"sequence":0,"events":[],"batches":[],"discarded_through":0}"#).unwrap();
    assert!(WakeInbox::queued_t3_ids(dir.path()).unwrap().is_empty());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    WakeInbox::open(dir.path()).unwrap();
    fs::remove_file(&path).unwrap();
    let database = path.with_extension("sqlite3");
    let before = fs::read(&database).unwrap();
    state_store::transaction(&database, |_, _| {
        assert!(WakeInbox::queued_t3_ids(dir.path())?.is_empty());
        Ok(())
    }).unwrap();
    assert!(!path.exists());
    assert_eq!(fs::read(database).unwrap(), before);
}
