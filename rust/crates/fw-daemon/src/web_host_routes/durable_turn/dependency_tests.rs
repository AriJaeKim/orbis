//! Parent dependency, consumption and settlement tests.
use super::dependencies::{
    ChildRun, Consumption, DependencyError, MAX_PENDING_DEPENDENCY_SECONDS, MISSING_CHILD_GRACE_SECONDS,
    REASON_PARENT_CANCELLED, backdate, status_of,
};
use super::*;
use crate::approval_inbox::{
    ApprovalCategory, ApprovalInboxStore, ApprovalRisk, NewApproval, RequestBinding, RuntimeRequestKind,
};
use fw_contract::turn_settlement::{DependencyKind as Kind, DependencyStatus, SettlementState};

const PARENT: &str = "thread-parent";
const PROMPT: &str = "prompt-parent";

fn journal(name: &str) -> (std::path::PathBuf, Journal) {
    let root = crate::storage::tests::temp_root(name);
    std::fs::create_dir_all(&root).unwrap();
    let journal = Journal::open(&root).unwrap();
    (root, journal)
}

fn state(journal: &Journal) -> SettlementState {
    journal.settlement(PARENT, Some(PROMPT), Utc::now()).unwrap().state
}

fn clarification(root: &std::path::Path, prompt: &str) -> String {
    let new = NewApproval {
        category: ApprovalCategory::ProdDeploy,
        risk: ApprovalRisk::Low,
        title: "Which branch?".into(),
        summary: "Parent needs input".into(),
        requested_by: "run-parent".into(),
    };
    let binding = RequestBinding {
        kind: RuntimeRequestKind::Clarification,
        thread_id: Some(PARENT.into()),
        prompt_id: Some(prompt.into()),
        ..RequestBinding::default()
    };
    ApprovalInboxStore::new(root)
        .create_runtime_request(new, binding, Utc::now().timestamp_millis())
        .unwrap()
        .id
}

fn columns(db: &Connection, table: &str) -> Vec<(String, String)> {
    db.prepare(&format!("SELECT name, type FROM pragma_table_info('{table}')"))
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn durable_turn_dependency_migration_v3_to_v4_is_additive() {
    let root = crate::storage::tests::temp_root("dependency-migration");
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("prompt-turns.sqlite3");
    let before = {
        // A database exactly as a v3 binary leaves it, with one finished turn.
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE turns(prompt_id TEXT PRIMARY KEY, thread_id TEXT, provider TEXT, model TEXT,
             status TEXT NOT NULL, started_at TEXT NOT NULL, updated_at TEXT NOT NULL,
             error TEXT, reply_id TEXT, owner TEXT NOT NULL, payload_sha256 TEXT, launched_at TEXT);",
        )
        .unwrap();
        db.execute_batch(V3_SCHEMA).unwrap();
        db.execute(
            "INSERT INTO turns(prompt_id,thread_id,status,started_at,updated_at,owner)
             VALUES('old','t','completed','s','s','{}')",
            [],
        )
        .unwrap();
        db.pragma_update(None, "user_version", 3).unwrap();
        ["turns", "continuation_runs", "turn_events"].map(|t| columns(&db, t))
    };
    let journal = Journal::open(&root).unwrap();
    assert_eq!(journal.lookup("old").unwrap()["status"], "completed");
    drop(journal);
    let db = Connection::open(&path).unwrap();
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
    assert_eq!(version, 4);
    // v3 columns retain their positions. Old inserts omit the nullable additions.
    let mut before = before;
    for (column, kind) in [
        ("tool_calls", "TEXT"), ("accepted_at", "TEXT"), ("rag_ms", "INTEGER"),
        ("spawned_at", "TEXT"), ("first_event_at", "TEXT"), ("first_token_at", "TEXT"),
    ] {
        before[0].push((column.into(), kind.into()));
    }
    before[1].push(("halt_note_appended_at".into(), "TEXT".into()));
    assert_eq!(["turns", "continuation_runs", "turn_events"].map(|t| columns(&db, t)), before);
    assert!(!columns(&db, "turn_dependencies").is_empty());
    assert!(!columns(&db, "dependency_deliveries").is_empty());
    // A newer binary's version fails closed without being lowered or modified.
    db.pragma_update(None, "user_version", 9).unwrap();
    drop(db);
    assert!(Journal::open(&root).is_err());
    let db = Connection::open(&path).unwrap();
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
    assert_eq!(version, 9);
}

#[test]
fn dependency_completion_before_or_during_registration_is_kept() {
    let (_root, journal) = journal("dependency-race");
    // Completion recorded first: registration picks it up.
    journal.record_delivery(Kind::ChildDelegate, "child-early").unwrap();
    assert_eq!(
        journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, "child-early").unwrap(),
        DependencyStatus::Delivered
    );
    // A delivered result still blocks until the parent consumes it.
    assert_eq!(state(&journal), SettlementState::WaitingForDependencies);
    // Completion racing registration from another connection, in either order.
    let root = journal.1.clone();
    for n in 0..16 {
        let child = format!("child-{n}");
        std::thread::scope(|scope| {
            let peer = Journal::open(&root).unwrap();
            let theirs = child.clone();
            scope.spawn(move || peer.record_delivery(Kind::ChildDelegate, &theirs).unwrap());
            journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, &child).unwrap();
        });
        assert_eq!(
            status_of(&journal, PROMPT, Kind::ChildDelegate, &child).as_deref(),
            Some("delivered"),
            "{child}"
        );
    }
    // Registering again is idempotent and keeps the delivered status.
    assert_eq!(
        journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, "child-0").unwrap(),
        DependencyStatus::Delivered
    );
    for n in 0..16 {
        let child = format!("child-{n}");
        journal.mark_dependency_consumed(PROMPT, Kind::ChildDelegate, &child).unwrap();
    }
    assert_eq!(state(&journal), SettlementState::WaitingForDependencies);
    journal.mark_dependency_consumed(PROMPT, Kind::ChildDelegate, "child-early").unwrap();
    assert_eq!(state(&journal), SettlementState::Settled);
}

#[test]
fn dependency_concurrent_consumption_and_wake_ack_consume_once() {
    let (root, journal) = journal("dependency-consume");
    journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, "child").unwrap();
    assert_eq!(
        journal.mark_dependency_consumed(PROMPT, Kind::ChildDelegate, "child"),
        Err(DependencyError::NotDelivered)
    );
    journal.record_delivery(Kind::ChildDelegate, "child").unwrap();
    let barrier = std::sync::Barrier::new(8);
    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|n| {
                let (root, barrier) = (&root, &barrier);
                scope.spawn(move || {
                    let own = Journal::open(root).unwrap();
                    barrier.wait();
                    if n % 2 == 0 {
                        // The wake acknowledgement path repeats the delivery, then consumes.
                        own.record_delivery(Kind::ChildDelegate, "child").unwrap();
                    }
                    own.mark_dependency_consumed(PROMPT, Kind::ChildDelegate, "child").unwrap()
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(results.iter().filter(|r| **r == Consumption::Consumed).count(), 1);
    assert_eq!(results.iter().filter(|r| **r == Consumption::AlreadyConsumed).count(), 7);
    // A late delivery acknowledgement never reopens a consumed dependency.
    assert_eq!(journal.record_delivery(Kind::ChildDelegate, "child").unwrap(), 0);
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "child").as_deref(), Some("consumed"));
    assert_eq!(state(&journal), SettlementState::Settled);
}

#[test]
fn dependency_cycle_is_rejected() {
    let (_root, journal) = journal("dependency-cycle");
    journal.register_dependency("a", "pa", Kind::ChildDelegate, "b").unwrap();
    journal.register_dependency("b", "pb", Kind::ChildDelegate, "c").unwrap();
    let cycle = journal.register_dependency("c", "pc", Kind::ChildDelegate, "a").unwrap_err();
    assert_eq!(cycle, DependencyError::Cycle);
    assert_eq!(cycle.response().status, 409);
    let body: Value = serde_json::from_slice(&cycle.response().body).unwrap();
    assert_eq!(body["error"]["code"], "dependency_cycle");
    assert_eq!(
        journal.register_dependency("a", "pa2", Kind::ChildDelegate, "a"),
        Err(DependencyError::Cycle)
    );
    // Siblings and non-child kinds are not edges.
    journal.register_dependency("c", "pc", Kind::ChildDelegate, "d").unwrap();
    journal.register_dependency("c", "pc", Kind::PrWatch, "a").unwrap();
    // A finished edge no longer links the graph.
    journal.record_delivery(Kind::ChildDelegate, "b").unwrap();
    journal.mark_dependency_consumed("pa", Kind::ChildDelegate, "b").unwrap();
    journal.register_dependency("c", "pc", Kind::ChildDelegate, "a").unwrap();
    assert_eq!(
        journal.register_dependency("a", "pa", Kind::ChildDelegate, "bad id"),
        Err(DependencyError::InvalidId)
    );
}

#[test]
fn dependency_lost_child_is_bounded() {
    let (root, journal) = journal("dependency-lost");
    journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, "child-dies").unwrap();
    journal.register_dependency(PARENT, PROMPT, Kind::PrWatch, "watch-stale").unwrap();
    // The child's only turn belongs to an owner that is gone.
    journal.insert_for_test("child-turn", "child-dies", "running");
    assert_eq!(state(&journal), SettlementState::WaitingForDependencies);
    drop(journal);
    let journal = Journal::open(&root).unwrap();
    // Opening the journal leaves child rows to the reconciliation after recovery.
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "child-dies").as_deref(), Some("pending"));
    assert_eq!(journal.reconcile_dependencies().unwrap(), 1);
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "child-dies").as_deref(), Some("lost"));
    assert_eq!(state(&journal), SettlementState::WaitingForDependencies);
    // A pending dependency past the bound reads `lost` before and after it is persisted.
    backdate(&journal, "watch-stale", MAX_PENDING_DEPENDENCY_SECONDS + 1);
    assert_eq!(state(&journal), SettlementState::Settled);
    assert_eq!(status_of(&journal, PROMPT, Kind::PrWatch, "watch-stale").as_deref(), Some("pending"));
    assert_eq!(journal.reconcile_dependencies().unwrap(), 1);
    assert_eq!(status_of(&journal, PROMPT, Kind::PrWatch, "watch-stale").as_deref(), Some("lost"));
    // A lost dependency is terminal: no late delivery or consumption.
    assert_eq!(journal.record_delivery(Kind::PrWatch, "watch-stale").unwrap(), 0);
    assert_eq!(
        journal.mark_dependency_consumed(PROMPT, Kind::PrWatch, "watch-stale"),
        Err(DependencyError::Closed(DependencyStatus::Lost))
    );
}

#[test]
fn settlement_blocks_on_every_dependency_kind() {
    let (root, journal) = journal("settlement-kinds");
    assert_eq!(state(&journal), SettlementState::Settled);
    journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, "child").unwrap();
    journal.register_dependency(PARENT, PROMPT, Kind::PrWatch, "pr-7").unwrap();
    assert_eq!(state(&journal), SettlementState::WaitingForDependencies);
    let request = clarification(&root, PROMPT);
    let view = journal.settlement(PARENT, Some(PROMPT), Utc::now()).unwrap();
    assert_eq!(view.state, SettlementState::WaitingForInput);
    assert!(!view.can_settle());
    assert_eq!(view.waiting_runtime_requests, vec![request.clone()]);
    // The thread view sees the same open request.
    assert_eq!(
        journal.settlement(PARENT, None, Utc::now()).unwrap().state,
        SettlementState::WaitingForInput
    );
    ApprovalInboxStore::new(&root)
        .cancel_request(&request, "answered_elsewhere", Utc::now().timestamp_millis())
        .unwrap();
    assert_eq!(state(&journal), SettlementState::WaitingForDependencies);
    journal.register_dependency(PARENT, PROMPT, Kind::RuntimeRequest, "rr-1").unwrap();
    assert_eq!(state(&journal), SettlementState::WaitingForInput);
    for (kind, id) in [(Kind::ChildDelegate, "child"), (Kind::PrWatch, "pr-7"), (Kind::RuntimeRequest, "rr-1")] {
        journal.record_delivery(kind, id).unwrap();
        assert!(!journal.settlement(PARENT, Some(PROMPT), Utc::now()).unwrap().can_settle());
        journal.mark_dependency_consumed(PROMPT, kind, id).unwrap();
    }
    let view = journal.settlement(PARENT, Some(PROMPT), Utc::now()).unwrap();
    assert!(view.can_settle());
    assert_eq!(view.dependencies.len(), 3);
    // Another thread's dependencies never block this one.
    journal.register_dependency("thread-other", "prompt-other", Kind::PrWatch, "pr-8").unwrap();
    assert_eq!(state(&journal), SettlementState::Settled);
}

#[test]
fn settlement_cancelled_parent_cascades() {
    let (root, journal) = journal("settlement-cancel");
    journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, "child").unwrap();
    journal.register_dependency(PARENT, PROMPT, Kind::PrWatch, "pr-9").unwrap();
    journal.record_delivery(Kind::PrWatch, "pr-9").unwrap();
    let request = clarification(&root, PROMPT);
    assert_eq!(journal.cancel_parent(PROMPT).unwrap(), (2, 1));
    let store = ApprovalInboxStore::new(&root);
    let closed = store
        .list_runtime_requests(
            &crate::approval_inbox::RuntimeFilter { all_states: true, ..Default::default() },
            Utc::now().timestamp_millis(),
        )
        .unwrap();
    let record = closed.iter().find(|r| r.id == request).unwrap();
    assert_eq!(record.cancelled.as_ref().unwrap().reason, REASON_PARENT_CANCELLED);
    assert_eq!(state(&journal), SettlementState::Settled);
    assert_eq!(journal.cancel_parent(PROMPT).unwrap(), (0, 0));
}

#[test]
fn settlement_cancelled_turn_closes_dependencies_with_its_status() {
    let (root, journal) = journal("settlement-turn-cancel");
    let journal = Arc::new(journal);
    let owner = serde_json::to_string(&Owner::new().unwrap()).unwrap();
    journal
        .0
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO turns(prompt_id,thread_id,status,started_at,updated_at,owner)
             VALUES(?,?,'running','s','s',?)",
            params![PROMPT, PARENT, owner],
        )
        .unwrap();
    journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, "child").unwrap();
    let request = clarification(&root, PROMPT);
    let mut run = Running {
        journal: journal.clone(),
        id: PROMPT.into(),
        owner,
        finished: false,
        reply_id: None,
        tool_calls: None,
        rag_ms: None,
        marks: TurnMarks::default(),
    };
    run.update("cancelled", Some("prompt_cancelled"));
    assert!(run.finished);
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "child").as_deref(), Some("cancelled"));
    let open = ApprovalInboxStore::new(&root)
        .list_runtime_requests(&Default::default(), Utc::now().timestamp_millis())
        .unwrap();
    assert!(open.iter().all(|r| r.id != request));
    assert_eq!(state(&journal), SettlementState::Settled);
}

#[test]
fn settlement_route_validates_and_fails_closed() {
    assert_eq!(respond_turn_settlement(None, None).status, 400);
    for (query, code) in [
        ("prompt_id=p", "missing_thread_id"),
        ("thread_id=", "invalid_thread_id"),
        ("thread_id=a%20b", "invalid_thread_id"),
        ("thread_id=t&prompt_id=bad id", "invalid_prompt_id"),
        ("thread_id=t&thread_id=u", "duplicate_query_parameter"),
        ("thread_id=t&other=1", "unknown_query_parameter"),
        ("thread_id", "invalid_query"),
    ] {
        let response = respond_turn_settlement(Some(query), None);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!((response.status, body["error"]["code"].as_str()), (400, Some(code)), "{query}");
    }
    assert_eq!(respond_turn_settlement(Some("thread_id=t"), None).status, 503);
    // The route reports the journal's view.
    let (root, journal) = journal("settlement-unreadable");
    journal.register_dependency(PARENT, PROMPT, Kind::PrWatch, "pr-1").unwrap();
    let mut config = WebHostConfig::new();
    config.journal = Some(Arc::new(Journal::open(&root).unwrap()));
    let response = respond_turn_settlement(Some("thread_id=thread-parent"), Some(&config));
    assert_eq!(response.status, 200);
    let view: fw_contract::turn_settlement::TurnSettlementResponse =
        serde_json::from_slice(&response.body).unwrap();
    assert_eq!((view.state, view.can_settle, view.dependencies.len()), (SettlementState::WaitingForDependencies, false, 1));
    // An unreadable runtime request store never reads as settled.
    std::fs::write(root.join(crate::approval_inbox::APPROVAL_INBOX_FILE_NAME), b"{not json").unwrap();
    assert_eq!(
        journal.settlement(PARENT, None, Utc::now()).unwrap_err(),
        DependencyError::Unavailable
    );
}

#[test]
fn dependency_wake_delivery_then_consumption_are_separate_steps() {
    use crate::wake_inbox::{InboxEvent, KIND_DELEGATE_COMPLETION, KIND_DELEGATE_COMPLETION_BATCH};
    let (_root, journal) = journal("dependency-wake-wiring");
    for child in ["child-a", "child-b"] {
        journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, child).unwrap();
    }
    let event = |sequence, kind: &str, payload| InboxEvent {
        sequence,
        thread_id: PARENT.into(),
        kind: kind.into(),
        emitted_at: Utc::now().to_rfc3339(),
        payload,
    };
    let events = [
        event(1, KIND_DELEGATE_COMPLETION, serde_json::json!({"run_id": "child-a"})),
        event(2, KIND_DELEGATE_COMPLETION_BATCH, serde_json::json!({"completed": [{"run_id": "child-b"}]})),
        event(3, "pr_status", serde_json::json!({"run_id": "ignored"})),
    ];
    let children = completed_children(&events);
    assert_eq!(children, ["child-a", "child-b"]);
    // Before delivery nothing is consumed.
    assert_eq!(journal.consume_children(PARENT, &children).unwrap(), 0);
    record_child_deliveries(&journal, &children);
    assert_eq!(state(&journal), SettlementState::WaitingForDependencies);
    assert_eq!(journal.consume_children(PARENT, &children).unwrap(), 2);
    assert_eq!(journal.consume_children(PARENT, &children).unwrap(), 0);
    assert_eq!(state(&journal), SettlementState::Settled);
}

#[test]
fn dependency_lost_child_follows_delegate_run_state() {
    let (_root, journal) = journal("dependency-lost-probe");
    let runs = [
        ("run-open", ChildRun::Open),
        ("run-delivering", ChildRun::Delivering),
        ("run-ended", ChildRun::Ended),
        ("run-missing-new", ChildRun::Missing),
        ("run-missing-old", ChildRun::Missing),
        ("run-unknown", ChildRun::Unknown),
        ("run-raced", ChildRun::Ended),
    ];
    for (id, _) in runs {
        journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, id).unwrap();
    }
    let probe: std::collections::HashMap<_, _> = runs.into_iter().collect();
    journal.set_child_probe(Arc::new(move |id: &str| probe[id]));
    // A completion still owed to the inbox is not overdue, however long it waits.
    backdate(&journal, "run-delivering", MAX_PENDING_DEPENDENCY_SECONDS + 1);
    backdate(&journal, "run-missing-old", MISSING_CHILD_GRACE_SECONDS + 1);
    // Delivered before reconciliation: an acknowledged run is not lost.
    journal.record_delivery(Kind::ChildDelegate, "run-raced").unwrap();
    let read = |id: &str| {
        journal.settlement(PARENT, Some(PROMPT), Utc::now()).unwrap().dependencies.into_iter()
            .find(|d| d.dep_id == id).unwrap().status
    };
    let expected = [
        ("run-open", DependencyStatus::Pending),
        ("run-delivering", DependencyStatus::Pending),
        ("run-ended", DependencyStatus::Lost),
        ("run-missing-new", DependencyStatus::Pending),
        ("run-missing-old", DependencyStatus::Lost),
        ("run-unknown", DependencyStatus::Pending),
        ("run-raced", DependencyStatus::Delivered),
    ];
    for (id, status) in expected {
        assert_eq!(read(id), status, "read {id}");
    }
    assert_eq!(journal.reconcile_dependencies().unwrap(), 2);
    for (id, status) in expected {
        let stored = status_of(&journal, PROMPT, Kind::ChildDelegate, id).unwrap();
        assert_eq!(stored, serde_json::to_value(status).unwrap().as_str().unwrap(), "stored {id}");
    }
}

fn delegate_service(
    root: &std::path::Path,
    journal: Option<&Arc<Journal>>,
) -> (crate::runner::SessionService, Arc<crate::runner::StubAgentRunner>) {
    let stub = Arc::new(crate::runner::StubAgentRunner::new());
    let svc = crate::runner::SessionService::for_daemon(
        crate::threads::ThreadStore::open(root).unwrap(),
        Some(stub.clone()),
        false,
        journal.map(|journal| child_delivery_recorder(Arc::clone(journal))),
    );
    // A restarted service finds the parent already stored.
    let _ = svc.create_thread(
        crate::threads::NewThread {
            id: Some(PARENT.into()),
            title: "Parent".into(),
            provider: "claude".into(),
            model: "claude-opus-4-6".into(),
            project_id: None,
        },
        Utc::now(),
    );
    assert!(svc.get_thread(PARENT).is_ok());
    if let Some(journal) = journal {
        journal.set_child_probe(delegate_store_probe(svc.thread_store()));
    }
    (svc, stub)
}

fn start_child(svc: &crate::runner::SessionService, id: &str) {
    let request = crate::runner::StartDelegateRequest {
        id: Some(id.into()),
        parent_thread_id: PARENT.into(),
        provider: "codex".into(),
        model: "gpt-5.3-codex".into(),
        prompt: "Do the work".into(),
        worktree: None,
        ..Default::default()
    };
    svc.create_delegate(request, Utc::now()).unwrap();
}

#[test]
fn dependency_child_delivered_at_inbox_arrival_before_parent_prompt() {
    let (root, journal) = journal("dependency-inbox-arrival");
    let journal = Arc::new(journal);
    let (svc, stub) = delegate_service(&root, Some(&journal));
    // Registered before launch, as prompt dispatch does for a known child id.
    journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, "d-real").unwrap();
    start_child(&svc, "d-real");
    assert_eq!(journal.reconcile_dependencies().unwrap(), 0);
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "d-real").as_deref(), Some("pending"));
    stub.finish_success("d-real", "done").unwrap();
    // The wake is in the inbox and the row is delivered; no parent prompt ran.
    assert_eq!(svc.wake_inbox().events_for(PARENT).len(), 1);
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "d-real").as_deref(), Some("delivered"));
    // An idle parent does not lose it after the pending bound.
    backdate(&journal, "d-real", MAX_PENDING_DEPENDENCY_SECONDS + 1);
    assert_eq!(journal.reconcile_dependencies().unwrap(), 0);
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "d-real").as_deref(), Some("delivered"));
    assert_eq!(state(&journal), SettlementState::WaitingForDependencies);
    assert_eq!(journal.consume_children(PARENT, &["d-real".to_owned()]).unwrap(), 1);
    assert_eq!(state(&journal), SettlementState::Settled);
}

#[test]
fn dependency_lost_child_uses_real_delegate_store() {
    let (root, journal) = journal("dependency-lost-store");
    let journal = Arc::new(journal);
    // This service delivers without the journal hook, as a lost journal write would.
    let (svc, stub) = delegate_service(&root, None);
    journal.set_child_probe(delegate_store_probe(svc.thread_store()));
    for id in ["d-ended", "d-missing"] {
        journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, id).unwrap();
    }
    start_child(&svc, "d-ended");
    stub.finish_failure("d-ended", "exit status 2").unwrap();
    // `d-missing` never launched; it is lost only after the grace period.
    assert_eq!(journal.reconcile_dependencies().unwrap(), 1);
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "d-ended").as_deref(), Some("lost"));
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "d-missing").as_deref(), Some("pending"));
    backdate(&journal, "d-missing", MISSING_CHILD_GRACE_SECONDS + 1);
    assert_eq!(journal.reconcile_dependencies().unwrap(), 1);
    assert_eq!(state(&journal), SettlementState::Settled);
}

#[test]
fn dependency_owed_child_survives_restart_until_recovery_delivers() {
    let (root, journal) = journal("dependency-restart-owed");
    let journal = Arc::new(journal);
    // The child finishes while no journal hook is installed: its completion is
    // in the inbox, but the run stays unacknowledged so delivery is still owed.
    let (svc, stub) = delegate_service(&root, None);
    journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, "d-owed").unwrap();
    start_child(&svc, "d-owed");
    stub.finish_success("d-owed", "done").unwrap();
    svc.thread_store().lock().unwrap().set_delivery_pending_for_test("d-owed");
    backdate(&journal, "d-owed", MAX_PENDING_DEPENDENCY_SECONDS + 1);
    drop((svc, stub, journal));
    // Restart order: journal first, then the service recovers owed completions.
    let journal = Arc::new(Journal::open(&root).unwrap());
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "d-owed").as_deref(), Some("pending"));
    let (svc, _stub) = delegate_service(&root, Some(&journal));
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "d-owed").as_deref(), Some("delivered"));
    assert_eq!(journal.reconcile_dependencies().unwrap(), 0);
    assert_eq!(state(&journal), SettlementState::WaitingForDependencies);
    drop(svc);
}

/// Ends `pred` as a checkpoint handover to a running `next`, with its delivery still owed.
fn hand_over(svc: &crate::runner::SessionService, pred: &str, next: &str) {
    start_child(svc, next);
    let view = fw_contract::work::DelegateCheckpoint {
        relaunched_as: Some(next.into()),
        ..Default::default()
    };
    let store = svc.thread_store();
    let store = store.lock().unwrap();
    let state = crate::threads::DelegateState::Continued;
    let summary = Some("CONTINUE".into());
    store.transition_with_checkpoint(pred, state, summary, Some(view), Utc::now()).unwrap();
}

/// The parent consumes `first`, must keep waiting for `second`, then settles.
fn consume_chain(journal: &Journal, svc: &crate::runner::SessionService) {
    assert_eq!(journal.consume_children(PARENT, &["d-a".to_owned()]).unwrap(), 1);
    let settlement = journal.settlement(PARENT, Some(PROMPT), Utc::now()).unwrap();
    assert_eq!(settlement.state, SettlementState::WaitingForDependencies);
    assert!(!settlement.can_settle());
    let state_of_child = crate::threads::DelegateState::Completed;
    svc.thread_store()
        .lock()
        .unwrap()
        .transition_delegate("d-b", state_of_child, Some("done".into()), Utc::now())
        .unwrap();
    svc.recover_completions().unwrap();
    assert_eq!(status_of(journal, PROMPT, Kind::ChildDelegate, "d-b").as_deref(), Some("delivered"));
    assert_eq!(journal.consume_children(PARENT, &["d-b".to_owned()]).unwrap(), 1);
    assert_eq!(state(journal), SettlementState::Settled);
    svc.recover_completions().unwrap();
    assert_eq!(state(journal), SettlementState::Settled);
}

#[test]
fn dependency_handover_keeps_the_parent_waiting_for_the_successor() {
    let (root, journal) = journal("dependency-handover");
    let journal = Arc::new(journal);
    let (svc, _stub) = delegate_service(&root, Some(&journal));
    journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, "d-a").unwrap();
    start_child(&svc, "d-a");
    hand_over(&svc, "d-a", "d-b");
    svc.recover_completions().unwrap();
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "d-a").as_deref(), Some("delivered"));
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "d-b").as_deref(), Some("pending"));
    consume_chain(&journal, &svc);
}

#[test]
fn dependency_handover_survives_a_restart_before_delivery() {
    let (root, journal) = journal("dependency-handover-restart");
    let journal = Arc::new(journal);
    let (svc, stub) = delegate_service(&root, None);
    journal.register_dependency(PARENT, PROMPT, Kind::ChildDelegate, "d-a").unwrap();
    start_child(&svc, "d-a");
    hand_over(&svc, "d-a", "d-b");
    drop((svc, stub, journal));
    let journal = Arc::new(Journal::open(&root).unwrap());
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "d-b"), None);
    let (svc, _stub) = delegate_service(&root, Some(&journal));
    assert_eq!(status_of(&journal, PROMPT, Kind::ChildDelegate, "d-a").as_deref(), Some("delivered"));
    consume_chain(&journal, &svc);
}

#[test]
fn an_open_turn_with_an_unreadable_owner_makes_the_count_unknown() {
    let (_root, journal) = journal("open-count-owner");
    assert_eq!(journal.open_count(), Some(0));
    let db = journal.0.lock().unwrap();
    db.execute(
        "INSERT INTO turns(prompt_id,thread_id,status,started_at,updated_at,owner)
         VALUES('p','t','running','s','s','not json')",
        [],
    )
    .unwrap();
    drop(db);
    assert_eq!(journal.open_count(), None);
}
