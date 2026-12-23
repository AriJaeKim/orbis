//! Restart cut points using the real transcript, lineage DB and delegate envelopes.
//! All state is disposable. No external provider, dispatcher or network is involved.
use super::*;
use std::time::Instant;

fn recover(f: &mut Fixture, cut: &str) {
    let old = f.store.recorded_run(THREAD).unwrap();
    let messages = f.thread().messages.len();
    let count = events(f).len();
    let now = Instant::now();
    f.boot();
    let micros = now.elapsed().as_micros();
    let record = f.store.recorded_run(THREAD).unwrap();
    eprintln!(
        "cut={cut} elapsed_us={micros} transcript_appends={} event_appends={} lineage_changed={} latest={:?}",
        f.thread().messages.len() - messages,
        events(f).len() - count,
        record != old,
        record
            .as_ref()
            .and_then(|r| r.runs.last())
            .map(|r| r.status)
    );
}

fn assert_paused(f: &Fixture) {
    let record = f.record();
    assert!(record.continuation.is_none());
    assert_ne!(record.runs.last().unwrap().status, RunStatus::Running);
    assert!(
        f.store
            .lineage()
            .unwrap()
            .running_threads()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn interrupted_before_user_append_leaves_no_running_work_or_phantom_turn() {
    let mut f = Fixture::new();
    f.store
        .begin_recorded_run(THREAD, "unwritten".into(), f.now)
        .unwrap();
    recover(&mut f, "intent-only");
    let first = f.record();
    recover(&mut f, "intent-only-retry");
    assert_eq!(f.record(), first);
    assert!(f.thread().messages.is_empty());
    assert_paused(&f);
}

#[test]
fn durable_reply_before_settlement_is_not_replayed_or_left_running() {
    let mut f = Fixture::new();
    f.start();
    f.store
        .append_message(
            THREAD,
            NewMessage {
                id: Some("committed-reply".into()),
                role: "assistant".into(),
                content: "The result is 42".into(),
                finish_reason: None,
                partial: false,
            },
            f.now,
        )
        .unwrap();
    let transcript = f.thread();
    recover(&mut f, "reply-before-settlement");
    let first = f.record();
    recover(&mut f, "reply-before-settlement-retry");
    assert_eq!(f.thread(), transcript);
    assert_eq!(f.record(), first);
    assert_paused(&f);
}

#[test]
fn result_unknown_after_effect_does_not_repeat_or_create_multiple_notes() {
    let mut f = Fixture::new();
    let source = f.start();
    // The durable transcript cannot distinguish a process loss just before
    // an external effect from one just after it. Recovery allows review only.
    recover(&mut f, "effect-before-receipt");
    recover(&mut f, "effect-before-receipt-retry");
    assert!(f.store.list_delegates().unwrap().is_empty());
    assert!(
        f.store
            .lineage()
            .unwrap()
            .running_threads()
            .unwrap()
            .is_empty()
    );
    let plan = f.record().continuation.unwrap();
    assert_eq!(plan.source_run_id, source);
    let transcript = f.thread();
    assert_eq!(transcript.messages.len(), 2);
    assert_eq!(transcript.messages[1].content, RESUME_NOTE);
    assert_eq!(events(&f).len(), 1);
}

#[test]
fn full_transcript_during_hold_repairs_notification_after_reopen() {
    let mut f = Fixture::new();
    write_status(
        &f,
        serde_json::json!({"provider_pacing_modes":{"codex":"hold"}}),
    );
    f.start();
    f.store.max_thread_log_bytes = fs::metadata(f.store.messages_path(THREAD)).unwrap().len();
    f.store.reconcile_interrupted_runs(f.now).unwrap();
    assert_eq!(f.thread().messages.len(), 1);
    assert!(f.record().continuation.is_none());
    assert_eq!(f.store.lineage().unwrap().halted_threads().unwrap(), [THREAD]);
    // Capacity is restored. The original hold is still the decision of record.
    write_status(&f, serde_json::json!({}));
    recover(&mut f, "held-full");
    assert!(f.store.lineage().unwrap().halted_threads().unwrap().is_empty());
    recover(&mut f, "held-full-retry");
    assert_eq!(f.record().halt_reason.as_deref(), Some("provider_hold"));
    assert_eq!(f.thread().messages.len(), 2);
    assert_eq!(f.thread().messages[1].content, HELD_NOTE);
    assert_eq!(events(&f).len(), 1);
    assert_paused(&f);
}

fn concurrent_boot(f: &Fixture) {
    let other = ThreadStore::open(&f.root).unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for store in [&other, &f.store] {
            let gate = &barrier;
            let now = f.now;
            scope.spawn(move || {
                gate.wait();
                store.reconcile_interrupted_runs(now).unwrap();
            });
        }
    });
}

#[test]
fn concurrent_recovery_after_cancellation_observes_one_terminal_outcome() {
    let f = Fixture::new();
    f.delegate(CHILD, Some("synthetic-workspace".into()));
    f.store
        .request_delegate_cancel(CHILD, "owner stopped", f.now)
        .unwrap();
    concurrent_boot(&f);
    let done = f.store.get_delegate(CHILD).unwrap();
    assert_eq!(done.state, DelegateState::Cancelled);
    assert_eq!(done.summary.as_deref(), Some("owner stopped"));
    assert!(done.restart_continuation.is_none());
    assert!(f.store.delivery_pending(CHILD).unwrap());
    assert!(f.thread().messages.is_empty());
}

#[test]
fn delegate_result_waits_for_parent_ack_once_across_reopens() {
    let mut f = Fixture::new();
    f.delegate(CHILD, Some("synthetic-workspace".into()));
    let done = f
        .store
        .transition_delegate(
            CHILD,
            DelegateState::Completed,
            Some("delivered".into()),
            f.now,
        )
        .unwrap();
    recover(&mut f, "result-before-ack");
    assert_eq!(f.store.get_delegate(CHILD).unwrap(), done);
    assert!(f.store.delivery_pending(CHILD).unwrap());
    f.store.acknowledge_delivery(&done).unwrap();
    recover(&mut f, "result-after-ack");
    assert!(!f.store.delivery_pending(CHILD).unwrap());
    assert_eq!(f.store.get_delegate(CHILD).unwrap(), done);
    assert!(f.thread().messages.is_empty());
}

#[test]
fn delegate_retry_after_event_before_envelope_writes_one_event() {
    let mut f = Fixture::new();
    f.delegate(CHILD, Some("synthetic-workspace".into()));
    let path = f.store.delegate_path(CHILD).unwrap();
    let working = fs::read(&path).unwrap();
    f.boot();
    let done = f.store.get_delegate(CHILD).unwrap();
    let target = &done.restart_continuation.as_ref().unwrap().thread_id;
    // Recreate the on-disk cut between the committed event and the envelope write.
    fs::write(&path, &working).unwrap();
    f.boot();
    f.boot();
    let page = Journal::open(&f.root)
        .unwrap()
        .events(0, 500, Some(target))
        .unwrap();
    let rows = page["events"].as_array().unwrap();
    eprintln!("cut=event-before-envelope events={}", rows.len());
    assert_eq!(f.store.get_thread(target).unwrap().messages.len(), 1);
    assert!(f.store.delivery_pending(CHILD).unwrap());
    assert_eq!(rows.len(), 1);
}

#[test]
fn delegate_scheduled_event_recovers_even_when_child_thread_is_missing() {
    let mut f = Fixture::new();
    f.delegate(CHILD, Some("synthetic-workspace".into()));
    let path = f.store.delegate_path(CHILD).unwrap();
    let working = fs::read(&path).unwrap();
    f.boot();
    let done = f.store.get_delegate(CHILD).unwrap();
    let target = done.restart_continuation.as_ref().unwrap().thread_id.clone();
    // Simulate missing recovery child transcript + unpersisted delegate envelope.
    let _ = fs::remove_file(f.store.thread_path(&target).unwrap());
    let _ = fs::remove_file(f.store.messages_path(&target));
    fs::write(&path, &working).unwrap();
    f.boot();
    let recovered = f.store.get_delegate(CHILD).unwrap();
    assert_eq!(recovered.restart_continuation, done.restart_continuation);
    assert_eq!(f.store.get_thread(&target).unwrap().messages.len(), 1);
    let page = Journal::open(&f.root)
        .unwrap()
        .events(0, 500, Some(&target))
        .unwrap();
    assert_eq!(page["events"].as_array().unwrap().len(), 1);
}

#[test]
fn delegate_scheduled_event_recovers_when_only_child_message_log_is_missing_or_truncated() {
    for truncate in [false, true] {
        let mut f = Fixture::new();
        f.delegate(CHILD, Some("synthetic-workspace".into()));
        let path = f.store.delegate_path(CHILD).unwrap();
        let working = fs::read(&path).unwrap();
        f.boot();
        let done = f.store.get_delegate(CHILD).unwrap();
        let target = done.restart_continuation.as_ref().unwrap().thread_id.clone();
        // Leave child metadata JSON intact; delete or truncate ONLY the message log.
        if truncate {
            fs::write(f.store.messages_path(&target), b"").unwrap();
        } else {
            fs::remove_file(f.store.messages_path(&target)).unwrap();
        }
        fs::write(&path, &working).unwrap();
        f.boot();
        let recovered = f.store.get_delegate(CHILD).unwrap();
        assert_eq!(recovered.restart_continuation, done.restart_continuation);
        assert_eq!(f.store.get_thread(&target).unwrap().messages.len(), 1);
        let page = Journal::open(&f.root)
            .unwrap()
            .events(0, 500, Some(&target))
            .unwrap();
        assert_eq!(page["events"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn delegate_recovery_preserves_intact_orphaned_log_on_both_fresh_and_replay_paths() {
    // 1. Fresh Decision::Resume path: intact log exists without thread metadata.
    let mut fresh = Fixture::new();
    fresh.delegate(CHILD, Some("synthetic-workspace".into()));
    let target = restart_id("delegate_recovery_", CHILD);
    let log_path = fresh.store.messages_path(&target);
    fs::create_dir_all(log_path.parent().unwrap()).unwrap();
    let sentinel = b"{\"preserved\":\"fresh\"}\n";
    fs::write(&log_path, sentinel).unwrap();
    fresh.boot();
    assert_eq!(fs::read(&log_path).unwrap(), sentinel);
    assert_eq!(fresh.store.get_delegate(CHILD).unwrap().state, DelegateState::Working);

    // 2. Replay path (recorded continuation_scheduled event): metadata removed, intact log kept.
    let mut replay = Fixture::new();
    replay.delegate(CHILD, Some("synthetic-workspace".into()));
    let del_path = replay.store.delegate_path(CHILD).unwrap();
    let working = fs::read(&del_path).unwrap();
    replay.boot();
    let replay_log_path = replay.store.messages_path(&target);
    let before_log = fs::read(&replay_log_path).unwrap();
    assert!(!before_log.is_empty());
    fs::remove_file(replay.store.thread_path(&target).unwrap()).unwrap();
    fs::write(&del_path, &working).unwrap();
    replay.boot();
    assert_eq!(fs::read(&replay_log_path).unwrap(), before_log);
    assert_eq!(replay.store.get_delegate(CHILD).unwrap().state, DelegateState::Working);
}

#[test]
fn delegate_recovery_thread_inherits_the_parent_permission_ceiling() {
    use crate::runner::PermissionMode::{Auto, ReadOnly, Supervised};
    let sidecar = |f: &Fixture, id: &str| fs::read(f.store.permission_ceiling_path(id).unwrap()).unwrap();
    let child = restart_id("delegate_recovery_", CHILD);
    for limit in [None, Some(ReadOnly), Some(Supervised), Some(Auto)] {
        let mut f = Fixture::new();
        if let Some(limit) = limit {
            f.store.set_permission_ceiling(THREAD, limit).unwrap();
        }
        f.delegate(CHILD, Some("synthetic-workspace".into()));
        f.boot();
        // The whole record matches, including whether a user chose `supervised`.
        assert_eq!(sidecar(&f, &child), sidecar(&f, THREAD), "{limit:?}");
    }
    // A parent with no readable limit gives read only.
    let mut f = Fixture::new();
    f.delegate(CHILD, Some("synthetic-workspace".into()));
    fs::write(f.store.permission_ceiling_path(THREAD).unwrap(), b"{corrupt").unwrap();
    f.boot();
    assert_eq!(f.store.permission_ceiling(&child).unwrap(), "read_only");
}

#[test]
fn delegate_envelope_retry_preserves_a_recorded_hold_after_settings_change() {
    let mut f = Fixture::new();
    f.delegate(CHILD, Some("synthetic-workspace".into()));
    write_status(
        &f,
        serde_json::json!({"provider_pacing_modes":{"codex":"hold"}}),
    );
    let path = f.store.delegate_path(CHILD).unwrap();
    let working = fs::read(&path).unwrap();
    f.boot();
    let held = f.store.get_delegate(CHILD).unwrap();
    assert_eq!(held.summary.as_deref(), Some(HELD_NOTE));
    // Only the delegate envelope missed the commit. A settings change must
    // not replace the decision already recorded for this delegate.
    fs::write(&path, &working).unwrap();
    write_status(&f, serde_json::json!({}));
    f.boot();
    let child = restart_id("delegate_recovery_", CHILD);
    let page = Journal::open(&f.root)
        .unwrap()
        .events(0, 500, Some(&child))
        .unwrap();
    let rows = page["events"].as_array().unwrap();
    let current = f.store.get_delegate(CHILD).unwrap();
    eprintln!(
        "cut=held-event-before-envelope events={} planned={}",
        rows.len(),
        current.restart_continuation.is_some()
    );
    assert_eq!(current.summary, held.summary);
    assert!(current.restart_continuation.is_none());
    assert!(f.store.delivery_pending(CHILD).unwrap());
    assert!(matches!(
        f.store.get_thread(&child),
        Err(StoreError::NotFound(_))
    ));
    assert_eq!(rows.len(), 1);
}

#[test]
fn concurrent_reopen_commits_one_delegate_outcome() {
    let f = Fixture::new();
    f.delegate(CHILD, Some("synthetic-workspace".into()));
    concurrent_boot(&f);
    let done = f.store.get_delegate(CHILD).unwrap();
    let target = &done.restart_continuation.as_ref().unwrap().thread_id;
    let page = Journal::open(&f.root)
        .unwrap()
        .events(0, 500, Some(target))
        .unwrap();
    assert_eq!(page["events"].as_array().unwrap().len(), 1);
    assert_eq!(f.store.get_thread(target).unwrap().messages.len(), 1);
    assert!(f.store.delivery_pending(CHILD).unwrap());
}
