use super::*;
use crate::runner::SessionService;
use crate::storage::tests::temp_root;
use crate::threads::{DelegateState, MAIN_CONSOLE_THREAD_ID, NewDelegate, ThreadStore};

#[test]
fn durable_completion_boundaries_recover_one_parent_message_and_cursor() {
    let dir = temp_root("durable-completion");
    let store = ThreadStore::open(&dir).unwrap();
    let now = Utc::now();
    let run = store
        .create_delegate(
            NewDelegate {
                parent_thread_id: MAIN_CONSOLE_THREAD_ID.into(),
                id: None,
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                worktree: None,
            },
            now,
        )
        .unwrap();
    store
        .transition_delegate(
            &run.id,
            DelegateState::Completed,
            Some("finished".into()),
            now,
        )
        .unwrap();
    assert!(store.delivery_pending(&run.id).unwrap());
    // Crash after terminal persistence, then after append before outbox ack.
    let path = dir
        .join("sessions/delegates")
        .join(format!("{}.json", run.id));
    let mut future: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    future["future_delivery_field"] = serde_json::json!(true);
    let bytes = serde_json::to_vec(&future).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    assert!(store.delivery_pending(&run.id).unwrap());
    let service = || SessionService::without_runner(ThreadStore::open(&dir).unwrap());
    let first = service();
    let events = first.wake_inbox().events_for(MAIN_CONSOLE_THREAD_ID);
    assert_eq!(events.len(), 1);
    assert!(!store.delivery_pending(&run.id).unwrap());
    drop(first);
    std::fs::write(&path, bytes).unwrap();
    let restarted = service();
    assert_eq!(
        restarted.wake_inbox().events_for(MAIN_CONSOLE_THREAD_ID),
        events
    );
    let thread = store.get_thread(MAIN_CONSOLE_THREAD_ID).unwrap();
    assert_eq!(thread.messages.len(), 1);
    assert_eq!(events[0].payload["message_id"], thread.messages[0].id);
    restarted
        .wake_inbox()
        .mark_applied_to_prompt(&[events[0].sequence].into_iter().collect());
    drop(restarted);
    let again = service();
    assert!(
        again
            .wake_inbox()
            .pending_for_prompt(MAIN_CONSOLE_THREAD_ID)
            .is_empty()
    );
    assert!(
        again
            .wake_inbox()
            .poll(None, events[0].sequence, 1)
            .events
            .is_empty()
    );
}

#[test]
fn durable_prompt_retries_reuse_root_and_reject_conflicts() {
    use crate::web_host_routes::{
        PromptError, PromptExecutionOutput, PromptExecutor, ResolvedPromptRequest, WebHostConfig,
        respond_api_prompt,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Executor(AtomicUsize);
    impl PromptExecutor for Executor {
        fn execute(
            &self,
            req: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            assert!(req.prompt_id.is_some());
            Ok(PromptExecutionOutput {
                reply: "test private reply".into(),
                provider: req.provider.clone(),
                model: "gpt-example".into(),
                latency_ms: None,
            })
        }
    }
    let dir = temp_root("durable-prompt");
    let executor = Arc::new(Executor(AtomicUsize::new(0)));
    let send = |text: &str, key: &str| {
        let sessions = SessionService::without_runner(ThreadStore::open(&dir).unwrap());
        let config = WebHostConfig::new()
            .with_prompt_threads(sessions.thread_store())
            .with_prompt_executor(executor.clone());
        let empty = serde_json::json!({});
        let snap = crate::http::Snapshot {
            status: &empty.clone().into(),
            providers: &empty,
        };
        let body = serde_json::json!({"provider":"codex","model":"gpt-example","prompt":text,"client_request_id":key});
        respond_api_prompt(
            None,
            body.to_string().as_bytes(),
            &snap,
            Some(&config),
            Utc::now(),
        )
    };
    let first = send("test private prompt", "original");
    assert_eq!(
        first.status,
        200,
        "{}",
        String::from_utf8_lossy(&first.body)
    );
    let retry = send("test private prompt", "original");
    let json =
        |r: &crate::http::Response| serde_json::from_slice::<serde_json::Value>(&r.body).unwrap();
    assert_eq!(json(&retry)["prompt_id"], json(&first)["prompt_id"]);
    assert_eq!(json(&retry)["replayed"], true);
    assert_eq!(send("different", "original").status, 409);
    assert_eq!(send("test", "bad key").status, 400);
    assert_eq!(executor.0.load(Ordering::SeqCst), 1);
    let raw = std::fs::read_to_string(dir.join(JOURNAL)).unwrap();
    assert!(!raw.contains("private") && !raw.contains("original"));
}

#[test]
fn durable_post_effect_crash_suppresses_replay_and_releases_loop_capacity() {
    let dir = temp_root("durable-unknown");
    let reserve = |id: &str| {
        Ticket::begin_submitted(
            &dir,
            "occurrence",
            id,
            &"private",
            "root",
            Some("loop:test"),
        )
        .unwrap()
    };
    let Admission::New(t) = reserve("tick") else {
        panic!()
    };
    reconcile(&dir).unwrap();
    assert!(matches!(reserve("next"), Admission::Busy));
    mutate(&dir, |rows, _| {
        rows[0].owner.pid = std::process::id();
        rows[0].owner.start_s = Some(1);
        Ok(((), true))
    })
    .unwrap();
    reconcile(&dir).unwrap();
    assert!(matches!(reserve("tick"),Admission::Replay(r) if r.phase==Phase::Submitted));
    assert!(matches!(reserve("next"), Admission::Busy));
    mutate(&dir, |rows, now| {
        assert!(rows[0].orphaned_ms.is_some());
        rows[0].orphaned_ms = Some(now - LOOP_ORPHAN_GRACE_MS);
        Ok(((), true))
    })
    .unwrap();
    reconcile(&dir).unwrap();
    assert!(matches!(reserve("tick"),Admission::Replay(r) if r.phase==Phase::OutcomeUnknown));
    assert!(matches!(reserve("next"), Admission::New(_)));
    assert!(t.confirm(200).is_err());
}

#[test]
fn durable_ttl_scope_and_corrupt_journal_fail_closed() {
    let dir = temp_root("durable-ttl");
    let reserve = |scope: &str| Ticket::begin_submitted(&dir, scope, "key", &"body", "root", None);
    let Admission::New(t) = reserve("one").unwrap() else {
        panic!()
    };
    t.confirm(201).unwrap();
    assert!(matches!(reserve("two").unwrap(), Admission::New(_)));
    mutate(&dir, |rows, now| {
        let r = &mut rows[0];
        r.prepared_ms = now - TTL_MS;
        r.submitted_ms = Some(r.prepared_ms);
        r.finished_ms = r.submitted_ms;
        r.owner.heartbeat_ms = r.prepared_ms;
        Ok(((), true))
    })
    .unwrap();
    assert!(matches!(reserve("one").unwrap(), Admission::New(_)));
    std::fs::write(
        dir.join(JOURNAL),
        br#"{"version":1,"version":1,"entries":[]}"#,
    )
    .unwrap();
    assert!(reserve("one").is_err());
}

#[test]
fn durable_crash_after_effect_leaves_unknown_receipt() {
    const CHILD_DIR: &str = "FW_TEST_EXECUTION_CRASH_DIR";
    const EXIT_AFTER_EFFECT: i32 = 72;
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        let dir = PathBuf::from(dir);
        let Admission::New(_ticket) =
            Ticket::begin_submitted(&dir, "test", "crash", &"payload", "root", None).unwrap()
        else {
            panic!()
        };
        std::fs::write(dir.join("effect"), b"once").unwrap();
        std::process::exit(EXIT_AFTER_EFFECT);
    }
    let dir = temp_root("execution-crash");
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "execution_journal::tests::durable_crash_after_effect_leaves_unknown_receipt",
        ])
        .env(CHILD_DIR, &dir)
        .output()
        .unwrap();
    assert_eq!(child.status.code(), Some(EXIT_AFTER_EFFECT));
    assert_eq!(std::fs::read(dir.join("effect")).unwrap(), b"once");
    reconcile(&dir).unwrap();
    mutate(&dir, |rows, now| {
        let row = &mut rows[0];
        let expired = now - TTL_MS;
        row.prepared_ms = expired;
        row.submitted_ms = Some(expired);
        row.finished_ms = Some(expired);
        row.owner.heartbeat_ms = expired;
        Ok(((), true))
    })
    .unwrap();
    reconcile(&dir).unwrap();
    assert!(
        matches!(Ticket::begin_submitted(&dir,"test","crash",&"payload","root",None).unwrap(),
        Admission::Replay(r) if r.phase==Phase::OutcomeUnknown)
    );
}

#[test]
fn durable_capacity_never_evicts_an_active_claim() {
    let dir = temp_root("execution-cap");
    let Admission::New(ticket) =
        Ticket::begin_submitted(&dir, "test", "one", &"payload", "root", None).unwrap()
    else {
        panic!()
    };
    mutate(&dir, |rows, _| {
        let template = rows[0].clone();
        for i in 1..MAX_TRACKED_REQUEST_IDS {
            let mut row = template.clone();
            row.key = digest(&i)?;
            row.root = format!("root_{i}");
            rows.push(row);
        }
        Ok(((), true))
    })
    .unwrap();
    assert!(matches!(
        Ticket::begin_submitted(&dir, "test", "two", &"payload", "root", None).unwrap(),
        Admission::Busy
    ));
    ticket.confirm(200).unwrap();
}

#[test]
fn peer_unknown_survives_restart_and_ttl_without_another_write() {
    let dir = temp_root("peer-restart");
    let claim = || Ticket::begin_submitted(&dir, "delegate/parent", "client", &"edit", "child", None).unwrap();
    let Admission::New(ticket) = claim() else {panic!()};
    ticket.bind_peer("worker.test.ts.net", 8444, None).unwrap();
    let writes = std::cell::Cell::new(1);
    mutate(&dir, |rows, now| {
        let row = &mut rows[0];
        row.owner.pid = std::process::id();
        row.owner.start_s = Some(1);
        row.owner.heartbeat_ms = now - TTL_MS;
        row.prepared_ms = row.owner.heartbeat_ms;
        row.submitted_ms = Some(row.prepared_ms);
        Ok(((),true))
    }).unwrap();
    reconcile(&dir).unwrap();
    mutate(&dir, |rows, _| {
        assert_eq!(rows[0].phase, Phase::OutcomeUnknown);
        rows[0].finished_ms = rows[0].submitted_ms;
        Ok(((),true))
    }).unwrap();
    for _ in 0..2 {
        match claim() {
            Admission::New(_) => writes.set(writes.get()+1),
            Admission::Replay(row) => {
                assert_eq!(row.peer.as_ref().unwrap().0,"worker.test.ts.net");
                Ticket::lookup(&dir,&row).resolve_peer(200).unwrap();
            }
            _ => panic!(),
        }
    }
    assert_eq!(writes.get(),1);
    assert!(matches!(claim(),Admission::Replay(row) if row.phase == Phase::Confirmed));
}
pub(crate) fn t3_assignment(probe: bool) -> worker::Assignment {
    worker::Assignment {
        provider: crate::dispatch_eval::ProviderKind::Codex,
        model: "gpt-6.2-sol".into(),
        task_kind: crate::dispatch_eval::TaskKind::Review,
        worktree: false,
        probe,
        worker_id: None,
        outcome: None,
        projected: false,
    }
}

#[test]
fn recovery_probe_blocks_until_host_reconciles() {
    let dir = crate::storage::tests::temp_root("t3-probe-window");
    let assign = |id| {
        let Admission::New(ticket) =
            Ticket::begin_submitted(&dir, worker::SCOPE, id, &"review probe", id, None).unwrap()
        else {
            panic!("expected new probe");
        };
        (ticket.assign(t3_assignment(true)).unwrap(), ticket)
    };
    let (assigned, orphan) = assign("orphan");
    assert!(assigned);
    let (assigned, held) = assign("held");
    assert!(!assigned);
    held.release().unwrap();
    // A previous daemon could mark an unacknowledged probe unknown on restart.
    orphan.unknown().unwrap();
    assert_eq!(worker::active_count(&dir).unwrap(), 1);
    let Admission::New(other) =
        Ticket::begin_submitted(&dir, worker::SCOPE, "other", &"different probe", "other", None).unwrap()
    else { panic!("expected distinct request") };
    assert!(!other.assign(t3_assignment(true)).unwrap());
    other.release().unwrap();
    assert!(worker::not_started(&dir, "orphan", "orphan").unwrap().is_some());
    let (assigned, expired) = assign("expired");
    assert!(assigned);
    mutate(&dir, |rows, now| {
        let row = expired.owned(rows)?;
        row.prepared_ms = now - 600_000;
        row.submitted_ms = Some(row.prepared_ms);
        Ok(((), true))
    }).unwrap();
    assert_eq!(worker::active_count(&dir).unwrap(), 1);
    let (assigned, blocked) = assign("blocked");
    assert!(!assigned);
    blocked.release().unwrap();
    assert!(worker::not_started(&dir, "expired", "expired").unwrap().is_some());
    assert!(assign("next").0);
}

#[test]
fn host_reconciles_lost_prepare_and_lost_started_after_daemon_restart() {
    let dir = crate::storage::tests::temp_root("t3-start-deadline");
    let prepare = |id| {
        Ticket::begin_submitted(&dir, worker::SCOPE, id, &"review", id, None).unwrap()
    };
    let binding = |id: &str| worker::Binding {
        run_id: id.into(),
        worker_id: format!("worker-{id}"),
        provider: crate::dispatch_eval::ProviderKind::Codex,
        model: "gpt-6.2-sol".into(),
        worktree: false,
    };
    for id in ["lost", "running", "late"] {
        let Admission::New(ticket) = prepare(id) else { panic!("expected new reservation") };
        assert!(ticket.assign(t3_assignment(false)).unwrap());
    }
    worker::report(&dir, "running", binding("running"), None).unwrap().unwrap();
    mutate(&dir, |rows, now| {
        for row in rows {
            row.owner.start_s = Some(1);
            row.prepared_ms = now - 86_400_000;
            row.submitted_ms = Some(row.prepared_ms);
        }
        Ok(((), true))
    }).unwrap();
    reconcile(&dir).unwrap();
    assert_eq!(worker::active_count(&dir).unwrap(), 3);
    assert!(matches!(prepare("lost"), Admission::Replay(r) if r.phase == Phase::Submitted));
    worker::report(&dir, "late", binding("late"), None).unwrap().unwrap();
    reconcile(&dir).unwrap();
    assert_eq!(worker::active_count(&dir).unwrap(), 3);
    for (id, run) in [("late", "late"), ("running", "running"), ("lost", "other")] {
        assert!(worker::not_started(&dir, id, run).unwrap().is_none());
    }
    for _ in 0..2 {
        let row = worker::not_started(&dir, "lost", "lost").unwrap().unwrap();
        assert_eq!(row.status, Some(204));
    }
    assert_eq!(worker::active_count(&dir).unwrap(), 2);
    assert!(matches!(prepare("lost"), Admission::Replay(r) if r.phase == Phase::Confirmed));
    assert!(worker::report(&dir, "lost", binding("lost"), None).unwrap().is_none());
    mutate(&dir, |rows, now| {
        rows.iter_mut().find(|r| r.root == "lost").unwrap().finished_ms = Some(now - TTL_MS - 1);
        Ok(((), true))
    }).unwrap();
    assert!(matches!(prepare("other"), Admission::New(_)));
    mutate(&dir, |rows, _| {
        assert!(!rows.iter().any(|r| r.root == "lost"));
        Ok(((), false))
    }).unwrap();
}

#[test]
fn reported_gateway_failure_survives_ttl_and_can_be_reconciled() {
    let dir = crate::storage::tests::temp_root("t3-gateway-unknown");
    let prepare = |id, root| {
        Ticket::begin_submitted(&dir, worker::SCOPE, id, &"review request", root, None).unwrap()
    };
    let Admission::New(ticket) = prepare("original", "first") else {
        panic!("expected new assignment");
    };
    assert!(ticket.assign(t3_assignment(false)).unwrap());
    let binding = || worker::Binding {
        run_id: "first".into(),
        worker_id: "worker-1".into(),
        provider: crate::dispatch_eval::ProviderKind::Codex,
        model: "gpt-6.2-sol".into(),
        worktree: false,
    };
    worker::report(&dir, "original", binding(), None).unwrap().unwrap();
    let outcome = |http_status| crate::model_registry::WorkerOutcome {
        http_status,
        success: http_status == 200,
        accepted: None,
        latency_ms: None,
        input_tokens: None,
        cached_tokens: None,
        output_tokens: None,
    };
    let row = worker::report(&dir, "original", binding(), Some(outcome(502)))
        .unwrap().unwrap();
    assert_eq!(row.phase, Phase::OutcomeUnknown);
    assert_eq!(row.status, Some(502));
    // Simulate a receipt written before the fix and read it past the dedup TTL.
    mutate(&dir, |rows, now| {
        let row = ticket.owned(rows)?;
        assert!(row.worker.as_ref().unwrap().projected);
        row.phase = Phase::Confirmed;
        row.prepared_ms = now - TTL_MS - 1;
        row.submitted_ms = Some(row.prepared_ms);
        row.finished_ms = row.submitted_ms;
        Ok(((), true))
    }).unwrap();
    for id in ["original", "fresh-key"] {
        let Admission::Replay(row) = prepare(id, "second") else {
            panic!("unresolved gateway failure must block a fresh launch");
        };
        assert_eq!(row.phase, Phase::OutcomeUnknown);
        assert_eq!(row.root, "first");
    }
    assert_eq!(worker::active_count(&dir).unwrap(), 1);
    // A rollback writer resolves the 502 using only the JSON export.
    let legacy = temp_root("t3-gateway-v09");
    std::fs::copy(dir.join(JOURNAL), legacy.join(JOURNAL)).unwrap();
    let row = worker::report(&legacy, "original", binding(), Some(outcome(200)))
        .unwrap().unwrap();
    std::fs::copy(legacy.join(JOURNAL), dir.join(JOURNAL)).unwrap();
    reconcile(&dir).unwrap();
    assert_eq!(worker::active_count(&dir).unwrap(), 0);
    assert_eq!(row.phase, Phase::Confirmed);
}

#[test]
fn inline_unknown_overflow_preserves_replay_and_unrelated_admission() {
    let dir = temp_root("inline-overflow");
    let reserve = |id: &str, payload: &str| {
        Ticket::begin_submitted(&dir, "prompt/p", id, &payload, "root", None)
    };
    let Admission::New(ticket) = reserve("original", "body").unwrap() else { panic!() };
    ticket.unknown().unwrap();
    mutate(&dir, |rows, _| {
        for i in 1..MAX_TRACKED_REQUEST_IDS {
            let mut row = rows[0].clone();
            row.key = digest(&i)?;
            rows.push(row);
        }
        Ok(((), true))
    }).unwrap();
    for scope in ["delegate/p", worker::SCOPE, "occurrence", "prompt/p"] {
        assert!(matches!(
            Ticket::begin_submitted(&dir, scope, "fresh", &"body", "new", None).unwrap(),
            Admission::New(_)
        ));
    }
    reconcile(&dir).unwrap();
    assert!(matches!(reserve("original", "body").unwrap(),
        Admission::Replay(r) if r.phase == Phase::OutcomeUnknown));
    assert!(matches!(reserve("original", "other").unwrap(), Admission::Conflict));
    let key = digest(&("prompt/p", "original")).unwrap();
    std::fs::write(overflow_path(&dir, &key), b"broken").unwrap();
    assert!(reserve("original", "body").is_err());
    assert!(matches!(reserve("unrelated", "body").unwrap(), Admission::New(_)));
}

#[test]
fn a_t3_reply_claim_outlives_the_ttl_until_t3_closes_the_request() {
    let dir = temp_root("t3-reply-pin");
    let (one, two) = ("one".to_owned(), "two".to_owned());
    let reserve = |id: &str| Ticket::begin_submitted(&dir, T3_REPLY_SCOPE, id, &"body", "root", None).unwrap();
    let phase = |id: &str, root: &str| Ticket::inspect_root(&dir, T3_REPLY_SCOPE, id, root).unwrap();
    assert_eq!(phase("one", "root"), None);
    assert!(!dir.join(JOURNAL).exists(), "looking creates nothing");

    let Admission::New(ticket) = reserve("one") else { panic!() };
    assert_eq!(phase("one", "root"), Some(Phase::Submitted));
    ticket.confirm(200).unwrap();
    let Admission::New(unsettled) = reserve("two") else { panic!() };
    drop(unsettled);
    let age = || mutate(&dir, |rows, now| {
        for row in rows.iter_mut() {
            row.prepared_ms = now - 2 * TTL_MS;
            row.submitted_ms = Some(row.prepared_ms);
            row.finished_ms = row.finished_ms.and(row.submitted_ms);
            row.owner.heartbeat_ms = row.prepared_ms;
        }
        Ok(((), true))
    }).unwrap();
    age();
    reconcile(&dir).unwrap();

    assert!(matches!(reserve("one"), Admission::Replay(r) if r.phase == Phase::Confirmed));
    assert_eq!(phase("one", "root"), Some(Phase::Confirmed));
    assert_eq!(phase("one", "another root"), None);
    assert_eq!(phase("three", "root"), None);
    let phases = Ticket::phases(&dir, T3_REPLY_SCOPE, &[one.clone(), two.clone(), "three".into()]).unwrap();
    assert_eq!((phases.len(), phases["one"]), (2, Phase::Confirmed));

    // Closing both frees only the one whose outcome is known.
    Ticket::unpin(&dir, "another scope", std::slice::from_ref(&one)).unwrap();
    assert!(matches!(reserve("one"), Admission::Replay(_)));
    Ticket::unpin(&dir, T3_REPLY_SCOPE, &[one, two]).unwrap();
    age();
    assert!(matches!(reserve("one"), Admission::New(_)));
    assert!(matches!(reserve("two"), Admission::Replay(_)));

    std::fs::write(dir.join(JOURNAL), b"damaged").unwrap();
    assert!(Ticket::inspect_root(&dir, T3_REPLY_SCOPE, "one", "root").is_err());
    assert!(Ticket::phases(&dir, T3_REPLY_SCOPE, &["one".into()]).is_err());
}

#[test]
fn missing_local_delegate_expires_only_after_confirmation_and_ttl() {
    let dir = temp_root("missing-local-delegate");
    crate::threads::ThreadStore::open(&dir).unwrap();
    let claim = || Ticket::begin_submitted(&dir, "delegate/parent", "key", &"task", "child", None).unwrap();
    let Admission::New(ticket) = claim() else { panic!("expected new claim") };
    mutate(&dir, |rows, now| {
        let expired = now - TTL_MS - 1;
        rows[0].prepared_ms = expired;
        rows[0].submitted_ms = Some(expired);
        Ok(((), true))
    }).unwrap();
    assert!(matches!(claim(), Admission::Replay(r) if r.phase == Phase::Submitted));
    ticket.confirm(201).unwrap();
    mutate(&dir, |rows, now| {
        rows[0].finished_ms = Some(now - TTL_MS - 1);
        Ok(((), true))
    }).unwrap();
    assert!(matches!(claim(), Admission::New(_)));
}

#[test]
fn local_delegate_stays_bound_across_five_minute_replay_boundary_until_terminal() {
    use crate::threads::{DelegateState, MAIN_CONSOLE_THREAD_ID, NewDelegate, ThreadStore};
    let dir = temp_root("local-delegate-replay-boundary");
    let store = ThreadStore::open(&dir).unwrap();
    let run = store
        .create_delegate(
            NewDelegate {
                id: Some("del-local-1".into()),
                parent_thread_id: MAIN_CONSOLE_THREAD_ID.into(),
                provider: "codex".into(),
                model: "gpt-6.2-sol".into(),
                worktree: None,
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let scope = format!("delegate/{MAIN_CONSOLE_THREAD_ID}");
    let claim = || Ticket::begin_submitted(&dir, &scope, "k-local", &"payload", &run.id, None).unwrap();
    let Admission::New(ticket) = claim() else {
        panic!("expected new claim");
    };
    ticket.confirm(201).unwrap();
    let age_past_ttl = || {
        mutate(&dir, |rows, now| {
            let row = &mut rows[0];
            let expired = now - TTL_MS - 1;
            row.prepared_ms = expired;
            row.submitted_ms = Some(expired);
            row.finished_ms = Some(expired);
            row.owner.heartbeat_ms = expired;
            Ok(((), true))
        })
        .unwrap();
    };
    // Advance past the 5-minute replay TTL while the local delegate is still Starting.
    age_past_ttl();
    assert!(matches!(claim(), Admission::Replay(r) if r.root == run.id && r.phase == Phase::Confirmed));
    // Unreadable/corrupt delegate file fails closed and retains the receipt past TTL.
    let path = dir.join("sessions/delegates").join(format!("{}.json", run.id));
    let saved = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"{corrupt").unwrap();
    assert!(matches!(claim(), Admission::Replay(r) if r.root == run.id));
    std::fs::write(&path, saved).unwrap();
    // Once the local delegate finishes, TTL expiry frees the receipt cleanly.
    store
        .transition_delegate(&run.id, DelegateState::Completed, Some("ok".into()), chrono::Utc::now())
        .unwrap();
    assert!(matches!(claim(), Admission::New(_)));
}
