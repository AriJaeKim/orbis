//! Run routes: where a fired schedule goes (legacy thread, its own work
//! thread, or the durable backlog).
use super::*;

fn routed(name: &str, route: RunRoute) -> CreateScheduleRequest {
    let mut req = interval_req(name, MIN_INTERVAL_SECS);
    req.route = route;
    req.target_thread_id = None;
    req
}

#[test]
fn schedule_dispatch_auto_requires_read_only_and_survives_firing() {
    let store = ScheduleStore::in_memory();
    let mut req = routed("portable", RunRoute::WorkThread);
    req.execution_mode = ExecutionMode::Delegate;
    req.target_node = Some("auto".into());
    assert!(invalid_input(store.create(req.clone(), 1000)));
    req.read_only = true;
    let created = store.create(req, 1000).unwrap();
    assert!(created.to_compact().read_only);
    let runs = store.tick_due(61_000).unwrap();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].routing.read_only);
    assert_eq!(runs[0].routing.target_node.as_deref(), Some("auto"));
}

#[test]
fn legacy_records_default_to_thread_and_reserialize_without_route_keys() {
    let legacy = r#"{"id":"sched-legacy1","name":"legacy","prompt":"check",
        "cadence":{"kind":"interval","interval_secs":300},"status":"active",
        "run_count":0,"created_at_ms":1000,"next_run_at_ms":301000}"#;
    let parsed: ScheduleRecord = serde_json::from_str(legacy).unwrap();
    assert_eq!(parsed.route, RunRoute::Thread);
    assert_eq!(parsed.backlog_repo, None);
    let json = serde_json::to_string(&parsed).unwrap();
    assert!(!json.contains("route") && !json.contains("backlog_repo"));
    let compact = serde_json::to_string(&parsed.to_compact()).unwrap();
    assert!(!compact.contains("route") && !compact.contains("backlog_repo"));

    // A default (thread) schedule persists exactly as before this field existed.
    let dir = temp_test_dir("fw-sched-route-legacy");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&file).unwrap();
    let mut req = interval_req("thread", MIN_INTERVAL_SECS);
    req.execution_mode = ExecutionMode::Console;
    let created = store.create(req, 1_000_000).unwrap();
    assert_eq!(created.target_thread_id.as_deref(), Some("neon-main"));
    let on_disk = fs::read_to_string(&file).unwrap();
    assert!(!on_disk.contains("route") && !on_disk.contains("backlog_repo"));
    let due = store.tick_due(1_000_000 + 60_000).unwrap();
    assert!(due.iter().all(|r| r.routing == ScheduleRouting::default()));
    let due_json = serde_json::to_string(&due[0]).unwrap();
    assert!(!due_json.contains("routing"));
}

#[test]
fn work_thread_route_owns_no_target_and_refuses_main_console_or_direct() {
    let store = ScheduleStore::in_memory();
    let mut req = routed("work", RunRoute::WorkThread);
    req.execution_mode = ExecutionMode::Console;
    let created = store.create(req, 1_000_000).unwrap();
    assert_eq!(created.route, RunRoute::WorkThread);
    assert_eq!(created.target_thread_id, None);
    assert!(!created.legacy_target);
    let json = serde_json::to_string(&created).unwrap();
    assert!(json.contains(r#""route":"work_thread""#));

    let mut explicit = routed("work-main", RunRoute::WorkThread);
    explicit.execution_mode = ExecutionMode::Console;
    explicit.target_thread_id = Some("main-console".into());
    assert!(invalid_input(store.create(explicit, 1_000_000)));

    // Direct runs have no thread to own, so the route is meaningless there.
    assert!(invalid_input(
        store.create(routed("work-direct", RunRoute::WorkThread), 1_000_000)
    ));

    let (_, manual) = store.run_now(&created.id, 1_010_000).unwrap();
    assert_eq!(manual.routing.route, RunRoute::WorkThread);
    assert_eq!(manual.target_thread_id, None);
}

#[test]
fn backlog_route_requires_and_normalizes_a_repo() {
    let store = ScheduleStore::in_memory();
    assert!(invalid_input(
        store.create(routed("no-repo", RunRoute::Backlog), 1_000_000)
    ));
    let mut bad = routed("bad-repo", RunRoute::Backlog);
    bad.backlog_repo = Some("owner/\nrepo".into());
    assert!(invalid_input(store.create(bad, 1_000_000)));
    let mut with_target = routed("target", RunRoute::Backlog);
    with_target.backlog_repo = Some("owner/repo".into());
    with_target.target_thread_id = Some("neon-main".into());
    assert!(invalid_input(store.create(with_target, 1_000_000)));

    let mut req = routed("ok", RunRoute::Backlog);
    req.backlog_repo = Some(" Owner/Repo.git ".into());
    let created = store.create(req, 1_000_000).unwrap();
    assert_eq!(created.backlog_repo.as_deref(), Some("owner/repo"));
    assert_eq!(created.target_thread_id, None);
    let (_, run) = store.run_now(&created.id, 1_010_000).unwrap();
    assert_eq!(run.routing.route, RunRoute::Backlog);
    assert_eq!(run.routing.backlog_repo.as_deref(), Some("owner/repo"));
    assert_eq!(
        created.to_compact().backlog_repo.as_deref(),
        Some("owner/repo")
    );
}

#[test]
fn update_switches_routes_and_back_to_thread_restores_main_console() {
    let store = ScheduleStore::in_memory();
    let mut req = interval_req("switch", MIN_INTERVAL_SECS);
    req.execution_mode = ExecutionMode::Console;
    req.target_thread_id = None;
    let created = store.create(req, 1_000_000).unwrap();
    assert_eq!(created.target_thread_id.as_deref(), Some("main-console"));

    let backlog = store
        .update(
            &created.id,
            UpdateScheduleRequest {
                route: Some(RunRoute::Backlog),
                backlog_repo: Some("owner/repo".into()),
                ..UpdateScheduleRequest::default()
            },
            1_001_000,
        )
        .unwrap();
    assert_eq!(backlog.route, RunRoute::Backlog);
    assert_eq!(backlog.target_thread_id, None);

    // Clearing the repo while still on the backlog route fails closed.
    assert!(invalid_input(store.update(
        &created.id,
        UpdateScheduleRequest {
            backlog_repo: Some(String::new()),
            ..UpdateScheduleRequest::default()
        },
        1_002_000,
    )));

    let work = store
        .update(
            &created.id,
            UpdateScheduleRequest {
                route: Some(RunRoute::WorkThread),
                ..UpdateScheduleRequest::default()
            },
            1_003_000,
        )
        .unwrap();
    assert_eq!(work.route, RunRoute::WorkThread);
    assert_eq!(work.backlog_repo, None);

    let thread = store
        .update(
            &created.id,
            UpdateScheduleRequest {
                route: Some(RunRoute::Thread),
                ..UpdateScheduleRequest::default()
            },
            1_004_000,
        )
        .unwrap();
    assert_eq!(thread.route, RunRoute::Thread);
    assert_eq!(thread.target_thread_id.as_deref(), Some("main-console"));
}

/// Fails the test if any run reaches the AI dispatcher.
struct NoAiDispatcher;

impl ScheduleDispatcher for NoAiDispatcher {
    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        panic!("backlog route must not dispatch an AI run: {}", run.name)
    }
}

#[test]
fn backlog_occurrences_land_in_the_ledger_without_an_ai_run() {
    let dir = temp_test_dir("fw-sched-route-backlog");
    fs::create_dir_all(&dir).unwrap();
    let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let service = ScheduleService::new(store, Box::new(NoAiDispatcher));
    let mut req = routed("backlogged", RunRoute::Backlog);
    req.backlog_repo = Some("owner/repo".into());
    let id = service.store().create(req, 0).unwrap().id;

    let report = service.tick(MIN_INTERVAL_SECS as i64 * 1_000);
    assert_eq!((report.succeeded, report.failed), (1, 0));
    assert_eq!(
        outcome_of(&service, &id).as_deref(),
        Some("backlogged: BL-0001")
    );

    let again = service.tick(MIN_INTERVAL_SECS as i64 * 2_000);
    assert_eq!((again.succeeded, again.failed), (1, 0));
    assert_eq!(
        outcome_of(&service, &id).as_deref(),
        Some("backlogged: BL-0001 (refreshed)")
    );
}

#[test]
fn hand_edited_invalid_routes_are_paused_on_load_and_refused_at_dispatch() {
    let dir = temp_test_dir("fw-sched-route-invalid");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&file).unwrap();
    let mut work = routed("work", RunRoute::WorkThread);
    work.execution_mode = ExecutionMode::Console;
    let work_id = store.create(work, 0).unwrap().id;
    let mut backlog = routed("backlog", RunRoute::Backlog);
    backlog.backlog_repo = Some("owner/repo".into());
    let backlog_id = store.create(backlog, 0).unwrap().id;
    drop(store);

    // Hand-edit: work_thread + direct, and backlog + core_id.
    let mut doc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    for item in doc["items"].as_array_mut().unwrap() {
        if item["id"] == work_id.as_str() {
            item["execution_mode"] = "direct".into();
        } else if item["id"] == backlog_id.as_str() {
            item["core_id"] = "review".into();
        }
    }
    fs::write(&file, serde_json::to_string(&doc).unwrap()).unwrap();

    let store = ScheduleStore::open(&file).unwrap();
    for id in [&work_id, &backlog_id] {
        let record = store.get(id).unwrap().unwrap();
        assert_eq!(record.status, ScheduleStatus::Paused, "{id}");
        assert_eq!(record.next_run_at_ms, None);
        assert!(record.last_outcome.unwrap().contains("invalid_routing"));
    }
    assert!(store.tick_due(i64::MAX / 2).unwrap().is_empty());

    // A manual run of the paused record still never reaches a dispatcher.
    let loaded = outcome_of_store(&store, &backlog_id);
    let service = ScheduleService::new(store, Box::new(NoAiDispatcher));
    service.request_run(&backlog_id, 1_000).unwrap();
    let report = service.drain_pending(2_000);
    assert_eq!((report.succeeded, report.failed), (0, 1));
    let outcome = outcome_of(&service, &backlog_id);
    assert_ne!(outcome, loaded);
    assert!(outcome.is_some_and(|o| o.contains("invalid_routing")));
}

fn outcome_of_store(store: &ScheduleStore, id: &str) -> Option<String> {
    store.get(id).unwrap().unwrap().last_outcome
}

#[test]
fn scheduled_actions_reach_sqlite_and_run_receipt() {
    let dir = temp_test_dir("fw-sched-action");
    fs::create_dir_all(&dir).unwrap();
    let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let mut req = routed("actions", RunRoute::WorkThread);
    req.execution_mode = ExecutionMode::Console;
    req.actions_mode = ActionsMode::Review;
    req.backlog_repo = Some("Owner/Repo".into());
    let id = store.create(req, 0).unwrap().id;
    store
        .update(
            &id,
            UpdateScheduleRequest {
                actions_mode: Some(ActionsMode::Backlog),
                ..Default::default()
            },
            1,
        )
        .unwrap();
    let service = ScheduleService::new(store, Box::new(ActionReply));
    assert_eq!(
        service.tick(MIN_INTERVAL_SECS as i64 * 1000 + 1).succeeded,
        1
    );
    assert!(
        outcome_of(&service, &id)
            .unwrap()
            .ends_with("actions: +1 todo, +0 approval")
    );
    let db = rusqlite::Connection::open(dir.join("backlog.sqlite3")).unwrap();
    let notes: String = db.query_row("SELECT notes FROM backlog_items JOIN backlog_events ON item_id=backlog_items.id
         WHERE status='todo' AND repo='owner/repo' AND source=?1 AND event_kind='schedule_action_created'",[format!("schedule_action:{id}")],|r|r.get(0)).unwrap();
    assert!(notes.starts_with("action-sha256:") && notes.contains("Scheduled occurrence "));
}

struct ActionReply;
impl ScheduleDispatcher for ActionReply {
    fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
        Ok("```orbis-actions\n{\"version\":1,\"actions\":[{\"kind\":\"backlog_todo\",\"title\":\"Inspect docs\"}]}\n```".into())
    }
}

#[test]
fn scheduled_actions_recheck_queued_permissions() {
    for mode in [ActionsMode::Off, ActionsMode::Review] {
        let dir = temp_test_dir(&format!("queued-{mode:?}"));
        fs::create_dir_all(&dir).unwrap();
        let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
        let mut req = routed("queued", RunRoute::WorkThread);
        req.execution_mode = ExecutionMode::Console;
        req.actions_mode = ActionsMode::Backlog;
        req.backlog_repo = Some("owner/repo".into());
        let id = store.create(req, 0).unwrap().id;
        let (_, run) = store.run_now(&id, 1).unwrap();
        assert!(run.prompt.contains("orbis-actions"));
        store
            .update(
                &id,
                UpdateScheduleRequest {
                    actions_mode: Some(mode),
                    ..Default::default()
                },
                2,
            )
            .unwrap();
        let service = ScheduleService::new(store, Box::new(ActionReply));
        let report =
            service.dispatch_runs(vec![run], 3, std::time::Instant::now(), Default::default());
        assert_eq!(report.succeeded, 1);
        let outcome = outcome_of(&service, &id).unwrap();
        if mode.is_off() {
            assert!(!outcome.contains("actions: +"));
            assert!(!dir.join("backlog.sqlite3").exists());
        } else {
            assert!(outcome.ends_with("actions: +0 todo, +1 approval"));
        }
    }
}

#[test]
fn scheduled_actions_reject_invalid_repos() {
    for repo in [
        "owner/../repo",
        ".",
        "..",
        "owner/.",
        "owner/..",
        "a/b\n",
        "-a/b",
        "a/b c",
        "a//b",
    ] {
        let mut req = routed("bad repo", RunRoute::Thread);
        req.actions_mode = ActionsMode::Review;
        req.backlog_repo = Some(repo.into());
        assert!(
            ScheduleStore::in_memory().create(req, 0).is_err(),
            "{repo:?}"
        );
    }
}

#[test]
fn transferred_owner_cannot_publish_a_delayed_reply_or_actions_after_reacquiring() {
    use crate::failover_leases::tests::{pair, poll, transfer};
    use crate::workload_balancer::WorkloadBalancer;
    struct Delayed(Arc<WorkloadBalancer>, Arc<WorkloadBalancer>);
    impl ScheduleDispatcher for Delayed {
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            let admitted = run.routing.fence_epoch;
            assert!(admitted > 0);
            assert_eq!(run.occurrence_id, super::super::occurrence::fleet_once_id(&run.schedule_id, run.scheduled_for_ms));
            poll(&self.0).unwrap();
            assert_eq!(self.0.schedule_epoch(), Ok(Some(admitted)));
            transfer(&self.0, &self.1);
            transfer(&self.1, &self.0);
            assert!(self.0.schedule_epoch().unwrap().unwrap() > admitted);
            ActionReply.dispatch(run)
        }
    }
    let dir = crate::storage::tests::TempDir::new("delayed-fleet-reply");
    let (a, b) = pair();
    let access = ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(Delayed(a.clone(), b)));
    access.bind_failover(a);
    let service = access.service().unwrap();
    let mut req = routed("delayed", RunRoute::WorkThread);
    req.execution_mode = ExecutionMode::Console;
    req.actions_mode = ActionsMode::Backlog;
    req.backlog_repo = Some("owner/repo".into());
    let job = service.store().create(req, 0).unwrap();
    let report = service.tick(job.next_run_at_ms.unwrap());
    assert_eq!(report.store_error.as_deref(), Some("lease_fenced"));
    assert_eq!((report.succeeded, report.failed), (0, 1));
    let stored = service.store().get(&job.id).unwrap().unwrap();
    assert_eq!(stored.run_history[0].status, OccurrenceStatus::Pending);
    assert!(stored.last_outcome.is_none());
    assert!(!dir.path().join("backlog.sqlite3").exists());
}

#[test]
fn reply_actions_wait_for_the_original_vote_to_return() {
    use crate::failover_leases::tests::{lose_vote, pair, poll};
    struct Delayed(Arc<crate::workload_balancer::WorkloadBalancer>);
    impl ScheduleDispatcher for Delayed {
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            lose_vote(&self.0);
            ActionReply.dispatch(run)
        }
    }
    let dir = crate::storage::tests::TempDir::new("delayed-actions");
    let (a, _b) = pair();
    let access = ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(Delayed(a.clone())));
    access.bind_failover(a.clone());
    let service = access.service().unwrap();
    let mut req = routed("delayed", RunRoute::WorkThread);
    req.execution_mode = ExecutionMode::Console;
    req.actions_mode = ActionsMode::Backlog;
    req.backlog_repo = Some("owner/repo".into());
    let job = service.store().create(req, 0).unwrap();
    service.tick(job.next_run_at_ms.unwrap());
    assert!(!dir.path().join("backlog.sqlite3").exists());
    poll(&a).unwrap();
    service.flush_pending_commits(&mut ScheduleTickReport::default());
    assert!(outcome_of(service, &job.id).unwrap().ends_with("actions: +1 todo, +0 approval"));
}

#[test]
fn pairing_during_a_dispatch_materializes_actions_in_the_first_term() {
    use crate::failover_leases::tests::{alone, join};
    /// Pairs mid-run and moves the backlog ledger into the first term.
    struct Pairing(Arc<crate::workload_balancer::WorkloadBalancer>, std::path::PathBuf);
    impl ScheduleDispatcher for Pairing {
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            std::mem::forget(join(&self.0));
            // Another schedule writes the backlog in the first term.
            let mut other = run.clone();
            other.schedule_id = "other".into();
            other.routing.fence_epoch = self.0.schedule_epoch().unwrap().unwrap();
            let reply = ActionReply.dispatch(run)?;
            let receipt = crate::backlog::scheduled_actions::materialize_reply_actions(
                Some(&self.1), &other, &reply.replace("Inspect docs", "Inspect tests"));
            assert!(receipt.append_to(String::new()).ends_with("+1 todo, +0 approval"));
            Ok(reply)
        }
    }
    let dir = crate::storage::tests::TempDir::new("pair-actions");
    let a = alone();
    let access = ScheduleAccess::open_with_dispatcher(
        dir.path(), Box::new(Pairing(a.clone(), dir.path().to_path_buf())));
    access.bind_failover(a);
    let service = access.service().unwrap();
    let mut req = routed("paired", RunRoute::WorkThread);
    req.execution_mode = ExecutionMode::Console;
    req.actions_mode = ActionsMode::Backlog;
    req.backlog_repo = Some("owner/repo".into());
    let job = service.store().create(req, 0).unwrap();
    service.tick(job.next_run_at_ms.unwrap());
    let outcome = outcome_of(service, &job.id).unwrap();
    assert!(outcome.ends_with("actions: +1 todo, +0 approval"), "{outcome}");
}
