//! Bounded lineage: crash-loop cap, quota cap, explicit hold and legacy import.
use super::*;
use crate::web_host_routes::durable_turn::Journal;

#[test]
fn unowned_starting_workers_fail_even_when_the_parent_is_settled_or_snoozed() {
    for preferences in [
        ThreadPreferences { settled_override: true, ..Default::default() },
        ThreadPreferences { snoozed_until_ms: Some(i64::MAX), ..Default::default() },
    ] {
        let mut fixture = Fixture::new();
        atomic(
            &fixture.store.preferences_path(THREAD),
            &serde_json::to_vec(&preferences).unwrap(),
            None,
        ).unwrap();
        fixture.store.create_delegate(NewDelegate {
            id: Some(CHILD.into()), parent_thread_id: THREAD.into(),
            provider: "codex".into(), model: "gpt-5.3-codex".into(), worktree: None,
        }, fixture.now).unwrap();
        fixture.boot();
        assert_eq!(fixture.store.get_delegate(CHILD).unwrap().state, DelegateState::Failed);
        assert!(fixture.store.delegate_launch_status(CHILD).unwrap().1);
        assert!(fixture.store.delivery_pending(CHILD).unwrap());
    }
}

/// `(kind, payload)` of every lifecycle event recorded for the fixture thread.
fn events(fixture: &Fixture) -> Vec<(String, serde_json::Value)> {
    let page = Journal::open(&fixture.root).unwrap().events(0, 500, Some(THREAD)).unwrap();
    page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| (event["kind"].as_str().unwrap().to_owned(), event["payload"].clone()))
        .collect()
}

fn write_status(fixture: &Fixture, status: serde_json::Value) {
    fs::write(fixture.root.join("status.json"), status.to_string()).unwrap();
}

#[test]
fn crash_loop_halt_is_a_durable_terminal_state_with_one_event() {
    let mut fixture = Fixture::new();
    for _ in 0..DEFAULT_MAX_CONSECUTIVE_RESTARTS {
        fixture.start();
        fixture.boot();
    }
    fixture.start();
    fixture.boot();
    let halted = fixture.record();
    assert_eq!(halted.runs.last().unwrap().status, RunStatus::Failed);
    assert_eq!(halted.halt_reason.as_deref(), Some("crash_loop_halted"));
    assert!(halted.continuation.is_none());
    let log = events(&fixture);
    let kinds: Vec<&str> = log.iter().map(|(kind, _)| kind.as_str()).collect();
    let mut expected = vec!["continuation_scheduled"; DEFAULT_MAX_CONSECUTIVE_RESTARTS as usize];
    expected.push("continuation_halted");
    assert_eq!(kinds, expected);
    let payload = &log.last().unwrap().1;
    assert_eq!(payload["reason"], "crash_loop_halted");
    assert_eq!(payload["provider"], "codex");
    // No meter evidence exists in this profile: unknown is null, never zero.
    assert!(payload["quota_pct"].is_null());

    // Further restarts neither resume the thread nor repeat the event.
    for _ in 0..2 {
        fixture.boot();
    }
    assert_eq!(fixture.record(), halted);
    assert_eq!(events(&fixture).len(), log.len());
}

#[test]
fn quota_cap_blocks_the_continuation_and_stays_blocked() {
    let mut fixture = Fixture::new();
    write_status(&fixture, serde_json::json!({"meters":{"codex":{"weekly":{"pct":85.0}}}}));
    let source = fixture.start();
    fixture.boot();
    let record = fixture.record();
    assert!(record.continuation.is_none());
    assert_eq!(record.halt_reason.as_deref(), Some("quota_cap"));
    let run = record.runs.last().unwrap();
    assert_eq!((run.id.as_str(), run.status), (source.as_str(), RunStatus::Interrupted));
    let note = fixture.thread().messages.last().unwrap().clone();
    assert_eq!(note.content, HELD_NOTE);
    assert_eq!(note.metadata, Some(serde_json::json!({"reason": "quota_cap", "quota_pct": 85.0})));
    let log = events(&fixture);
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].0, "continuation_halted");
    assert_eq!(log[0].1["quota_pct"], 85.0);
    assert_eq!(log[0].1["reason"], "quota_cap");

    // The halt is terminal for that run even after the meter drops.
    fs::remove_file(fixture.root.join("status.json")).unwrap();
    let before = fixture.thread();
    fixture.boot();
    assert_eq!(fixture.record(), record);
    assert_eq!(fixture.thread(), before);
    assert_eq!(events(&fixture).len(), 1);
}

#[test]
fn explicit_hold_blocks_below_the_cap_and_a_reading_below_the_cap_continues() {
    let mut held = Fixture::new();
    write_status(
        &held,
        serde_json::json!({"provider_pacing_modes":{"codex":"hold"},"meters":{"codex":{"weekly":{"pct":1.0}}}}),
    );
    held.start();
    held.boot();
    let record = held.record();
    assert!(record.continuation.is_none());
    assert_eq!(record.halt_reason.as_deref(), Some("provider_hold"));
    assert_eq!(events(&held)[0].0, "continuation_halted");

    let mut clear = Fixture::new();
    write_status(&clear, serde_json::json!({"meters":{"codex":{"weekly":{"pct":84.9}}}}));
    clear.start();
    clear.boot();
    let record = clear.record();
    assert!(record.continuation.is_some());
    assert_eq!(record.halt_reason, None);
    let log = events(&clear);
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].0, "continuation_scheduled");
}

#[test]
fn legacy_file_wins_is_imported_and_then_removed() {
    let mut fixture = Fixture::new();
    fixture.start();
    let running = fixture.record();
    // The database says the run settled. A file left by an older binary says it did not.
    fixture.store.finish_recorded_run(THREAD, RunStatus::Completed, fixture.now).unwrap();
    assert_eq!(fixture.record().runs[0].status, RunStatus::Completed);
    let dir = fixture.root.join("sessions/restart-runs");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{THREAD}.json"));
    fs::write(&file, serde_json::json!({"runs": running.runs, "continuation": null}).to_string()).unwrap();

    fixture.boot();
    assert!(!file.exists());
    assert!(!dir.exists());
    let record = fixture.record();
    assert_eq!(record.runs[0].status, RunStatus::Interrupted);
    assert!(record.continuation.is_some());
    // A second start persists to the database only.
    fixture.start();
    assert!(!dir.exists());
    assert_eq!(fixture.record().runs.len(), 2);
}

#[path = "restart_cut_points.rs"]
mod restart_cut_points;
