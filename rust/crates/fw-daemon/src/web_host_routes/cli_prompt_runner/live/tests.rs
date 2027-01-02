use super::*;
use crate::web_host_routes::cli_prompt_effort::cli_prompt_runner_tests::burn_runner;

fn request() -> ResolvedPromptRequest {
    ResolvedPromptRequest {
        provider: "codex".into(),
        prompt: "begin".into(),
        prompt_id: Some("prompt_1".into()),
        effort: Some("persistent".into()),
        model: Some("gpt-6.3-astra".into()),
        history: vec![],
        attachments: vec![],
        project: None,
        permission_mode: None,
        agy_mode: Default::default(),
    }
}

fn session() -> Session {
    Session {
        prompt: "prompt_1".into(),
        thread: Some("thread_1".into()),
        queue: Arc::new(PromptSteerQueue::new()),
        recorded: String::new(),
        accepted_steer: Arc::default(),
    }
}

#[test]
fn restricted_turn_is_never_sent_without_authorization_for_actual_model() {
    for (runner, model) in [
        (StdCliPromptRunner::new(), "gpt-6.3-astra"),
        (burn_runner(), "gpt-6.2-astra"),
    ] {
        let (tx, rx) = mpsc::sync_channel(4);
        let (events, incoming) = mpsc::channel();
        events.send(Some(json!({"id":1,"result":{}}))).unwrap();
        events.send(Some(json!({"id":2,"result":{"thread":{"id":"t"},"model":model}}))).unwrap();
        drop(events);
        let result = session().exchange(
            &runner, &request(), "begin".into(), &PromptTraceStore::new(), Instant::now(),
            &mut || panic!("unauthorized turn handed off"),
            generated_media::Outputs::new("codex", None, None), tx, incoming,
        );
        assert_eq!(result.unwrap_err(), PromptError::InvalidInput("restricted_effort_unauthorized".into()));
        assert!(rx.try_iter().all(|frame| frame["method"] != "turn/start"));
    }
}

#[test]
fn app_server_sandbox_follows_every_access_level() {
    let sandboxes = PermissionMode::ALL.map(|access| (access.as_str(), codex_app_server_sandbox(access)));
    assert_eq!(sandboxes, [
        ("read_only", "read-only"),
        ("supervised", "read-only"),
        ("auto_accept_edits", "workspace-write"),
        ("auto", "workspace-write"),
        ("full_access", "danger-full-access"),
    ]);
}

#[test]
fn app_server_steers_a_started_turn_without_replaying_it_in_the_reply() {
    let session = session();
    let queue = Arc::clone(&session.queue);
    let request = request();
    let (tx, rx) = mpsc::sync_channel::<Value>(4);
    let (from_server, incoming) = mpsc::channel();
    let server = thread::spawn(move || {
        let receive = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let reply = |msg| from_server.send(Some(msg)).unwrap();
        assert_eq!(receive()["method"], "initialize");
        reply(json!({"id":1,"result":{}}));
        assert_eq!(receive()["method"], "initialized");
        let start = receive();
        assert_eq!(start["method"], "thread/start");
        assert_eq!(start["params"]["model"], "gpt-6.3-astra");
        assert_eq!(start["params"]["sandbox"], "workspace-write");
        reply(json!({"id":2,"result":{"thread":{"id":"t"}}}));
        let turn = receive();
        assert_eq!(turn["method"], "turn/start");
        assert_eq!(turn["params"]["input"][0]["text"], "begin");
        assert_eq!(turn["params"]["effort"], "persistent");
        reply(json!({"id":3,"result":{"turn":{"id":"a","status":"inProgress","error":null}}}));
        queue.enqueue("prompt_1", "now stop", Utc::now()).unwrap();
        let steer = receive();
        assert_eq!(steer["method"], "turn/steer");
        assert_eq!(steer["params"]["expectedTurnId"], "a");
        reply(json!({"id":steer["id"],"result":{"turnId":"a"}}));
        reply(
            json!({"method":"item/completed","params":{"threadId":"t","turnId":"a",
                "item":{"type":"agentMessage","text":"stopped"}}}),
        );
        reply(json!({"method":"thread/tokenUsage/updated","params":{"threadId":"t","turnId":"a",
            "tokenUsage":{"last":{"inputTokens":123,"cachedInputTokens":100,"outputTokens":7,
                "totalTokens":130,"unexpected":42}}}}));
        reply(json!({"method":"thread/tokenUsage/updated","params":{"threadId":"t","turnId":"a",
            "tokenUsage":{
                "last":{"inputTokens":150,"cachedInputTokens":120,"outputTokens":9,"totalTokens":159},
                "total":{"inputTokens":273,"cachedInputTokens":220,"outputTokens":16,"totalTokens":289}
            }}}));
        reply(json!({"method":"turn/completed","params":{"threadId":"t",
                "turn":{"id":"a","status":"completed"}}}));
        queue
    });
    let store = PromptTraceStore::new();
    store.push_event("prompt_1", PromptTraceEvent::new("status", "Run", "", "running", 0)
        .with_execution(json!({"provider":"codex","effort":"persistent"})));
    let mut handed = 0;
    let observed = session.clone();
    let result = session
        .exchange(
            &burn_runner(),
            &request,
            request.prompt.clone(),
            &store,
            Instant::now(),
            &mut || handed += 1,
            generated_media::Outputs::new("codex", None, None),
            tx,
            incoming,
        )
        .unwrap();
    assert!(observed.accepted_steer.load(Ordering::Relaxed));
    assert_eq!(handed, 1);
    assert_eq!(result.reply, "stopped");
    assert!(server.join().unwrap().list("prompt_1").is_empty());
    let trace = store.snapshot("prompt_1", None);
    assert!(trace.done);
    let fields = store.execution("prompt_1", "codex");
    assert_eq!(fields["model"], "gpt-6.3-astra");
    assert_eq!(fields["effort"], "persistent");
    assert_eq!(fields["usage"], json!({
        "input_tokens":273,"cached_input_tokens":220,"output_tokens":16,"total_tokens":289
    }));
    assert!(
        trace
            .events
            .iter()
            .any(|event| event.title == "Steer accepted")
    );
    assert_eq!(
        trace
            .events
            .iter()
            .filter(|event| event.detail == "stopped")
            .count(),
        1
    );
}

#[test]
fn failed_steered_turn_does_not_replay_the_original_prompt() {
    struct FailedAfterSteer;
    impl PromptExecutor for FailedAfterSteer {
        fn execute(
            &self,
            req: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            assert_eq!(req.provider, "codex", "must not replay a corrected prompt");
            let session = current(req, Some(&PromptTraceStore::new())).unwrap();
            session.accepted_steer.store(true, Ordering::Relaxed);
            Err(PromptError::Backend("cli_failed".into()))
        }

        fn supports_local_auto_fallback(&self) -> bool {
            true
        }
    }

    let req = request();
    let now = Utc::now();
    let cfg = WebHostConfig::new();
    let scope = Scope::enter(Some(&cfg), None, req.prompt_id.clone(), &req.prompt);
    let context = AutoFallbackContext {
        restore: None,
        status: json!({}).into(),
        providers: json!({}),
        policy: AutoRoutePolicy::from_stores(None, None, "summarize this", &[], now),
        cloud_risk: RiskLevel::Medium,
        has_image: false,
        local_auto_fallback: true,
        scheduled_auto: false,
        requested_model: None,
        task_rule: None,
        toggles: None,
        thread_effort: None,
        now,
    };
    let failure = dispatch_auto(
        &FailedAfterSteer,
        &req,
        Some(&cfg.prompt_trace_store),
        context,
        &mut || {},
    )
    .err()
    .unwrap();
    assert!(matches!(failure.error, PromptError::Backend(msg) if msg == "steered_turn_failed"));
    assert!(was_steered(Some("prompt_1")));
    assert!(!was_steered(Some("prompt_2")));
    drop(scope);
    assert!(!was_steered(Some("prompt_1")));
}

#[test]
fn steer_is_committed_only_on_matching_turn_and_rejected_input_is_restored() {
    let session = session();
    let mut live = Delivery {
        thread_id: "server_thread".into(),
        turn_id: "server_turn".into(),
        sequence: 3,
        pending: None,
        rejected: Vec::new(),
    };
    let (first, _) = session
        .queue
        .enqueue("prompt_1", "change direction", Utc::now())
        .unwrap();
    let (second, _) = session
        .queue
        .enqueue("thread_1", "also test", Utc::now())
        .unwrap();
    let call = live.next(&session).unwrap();
    assert_eq!(call["method"], "turn/steer");
    assert_eq!(call["params"]["threadId"], "server_thread");
    assert_eq!(call["params"]["expectedTurnId"], "server_turn");
    assert_eq!(call["params"]["input"][0]["text"], first.message);
    assert!(
        live.acknowledge(&json!({"id":99,"result":{"turnId":"server_turn"}}))
            .is_none()
    );
    assert!(live.next(&session).is_none());
    assert_eq!(
        live.acknowledge(&json!({"id":4,"result":{"turnId":"server_turn"}})),
        Some(first.id)
    );
    assert!(session.queue.list("prompt_1").is_empty());
    assert_eq!(
        live.next(&session).unwrap()["params"]["input"][0]["text"],
        second.message
    );
    assert!(
        live.acknowledge(&json!({"id":5,"result":{"turnId":"other"}}))
            .is_none()
    );
    assert!(live.next(&session).is_none());
    let (later, _) = session
        .queue
        .enqueue("thread_1", "new arrival", Utc::now())
        .unwrap();
    assert_eq!(
        live.next(&session).unwrap()["params"]["input"][0]["text"],
        later.message
    );
    assert_eq!(
        live.acknowledge(&json!({"id":6,"result":{"turnId":"server_turn"}})),
        Some(later.id)
    );
    assert!(live.next(&session).is_none());
    drop(live);
    assert_eq!(session.queue.list("thread_1"), vec![second]);
}

#[test]
fn turn_start_write_failure_or_negative_response_preserves_prepared_input() {
    for response in [
        None,
        Some(json!({"id":3,"error":{"code":-1}})),
        Some(json!({"id":3,"result":{"turn":{"id":" "}}})),
        Some(json!({"id":3,"result":{"turn":{"id":"a","status":"failed"}}})),
        Some(json!({"id":3,"result":{"threadId":"another","turn":{"id":"a"}}})),
    ] {
        let session = session();
        let queue = Arc::clone(&session.queue);
        let first = queue.enqueue("thread_1", "prepared", Utc::now()).unwrap().0;
        let mut request = request();
        request.effort = None;
        let (held, _) = queue.apply_to_prompt("thread_1", &WakeInbox::new(), &mut request.prompt);
        let mut reservation = Some(held);
        let later = queue.enqueue("thread_1", "later", Utc::now()).unwrap().0;
        let (tx, rx) = mpsc::sync_channel::<Value>(4);
        let (events, incoming) = mpsc::sync_channel(4);
        let server = thread::spawn(move || {
            let receive = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(receive()["method"], "initialize");
            events.send(Some(json!({"id":1,"result":{}}))).unwrap();
            assert_eq!(receive()["method"], "initialized");
            assert_eq!(receive()["method"], "thread/start");
            events
                .send(Some(json!({"id":2,"result":{"thread":{"id":"t"}}})))
                .unwrap();
            if let Some(frame) = response {
                assert_eq!(receive()["method"], "turn/start");
                events.send(Some(frame)).unwrap();
            } else {
                // A zero-capacity slice fails write_all. Keep the other event
                // sender open so the writer itself has to end the exchange.
                let mut full = [0_u8; 0];
                write_frames(&mut full[..], rx, events.clone());
            }
            events
        });
        let result = session.exchange(
            &StdCliPromptRunner::new().with_timeout(Duration::from_secs(5)),
            &request,
            request.prompt.clone(),
            &PromptTraceStore::new(),
            Instant::now(),
            &mut || {
                reservation.take().unwrap().commit();
            },
            generated_media::Outputs::new("codex", None, None),
            tx,
            incoming,
        );
        drop(server.join().unwrap());
        assert!(matches!(result, Err(PromptError::Backend(_))));
        assert!(reservation.is_some());
        drop(reservation);
        assert_eq!(queue.list("thread_1"), vec![first, later]);
    }
}

#[test]
fn full_writer_after_start_restores_unsent_steer_and_leaves_the_rest_in_order() {
    let session = session();
    let queue = Arc::clone(&session.queue);
    let first = queue.enqueue("prompt_1", "first", Utc::now()).unwrap().0;
    let second = queue.enqueue("prompt_1", "second", Utc::now()).unwrap().0;
    let mut request = request();
    request.effort = Some("ultra".into());
    // Only initialize, initialized, thread/start and turn/start fit.
    let (tx, rx) = mpsc::sync_channel::<Value>(4);
    let (events, incoming) = mpsc::channel();
    for frame in [
        json!({"id":1,"result":{}}),
        json!({"id":2,"result":{"thread":{"id":"t"},"model":"gpt-6.2-astra"}}),
        json!({"id":3,"result":{"turn":{"id":"a"}}}),
    ] {
        events.send(Some(frame)).unwrap();
    }
    drop(events);
    let mut handed = 0;
    let result = session.exchange(
        &burn_runner(),
        &request,
        request.prompt.clone(),
        &PromptTraceStore::new(),
        Instant::now(),
        &mut || handed += 1,
        generated_media::Outputs::new("codex", None, None),
        tx,
        incoming,
    );
    assert!(matches!(result, Err(PromptError::Backend(_))));
    assert_eq!(handed, 1);
    assert_eq!(rx.try_iter().last().unwrap()["params"]["effort"], "ultra");
    assert_eq!(queue.list("prompt_1"), vec![first, second]);
}

#[test]
fn rejection_allows_later_steers_and_completion_settles_only_the_pending_one() {
    for late_ack in [false, true] {
        let session = session();
        let queue = Arc::clone(&session.queue);
        let enqueue = |msg| queue.enqueue("prompt_1", msg, Utc::now()).unwrap().0;
        let rejected = enqueue("rejected");
        let wrong_turn = enqueue("wrong turn");
        let accepted = enqueue("valid");
        let pending = enqueue("last in flight");
        let untouched = enqueue("not attempted");
        let thread = queue
            .enqueue("thread_1", "thread input", Utc::now())
            .unwrap()
            .0;
        let mut request = request();
        request.effort = None;
        let (tx, rx) = mpsc::sync_channel::<Value>(16);
        let (events, incoming) = mpsc::channel();
        for frame in [
            json!({"id":1,"result":{}}),
            json!({"id":2,"result":{"thread":{"id":"t"},"model":"gpt-6.2-astra"}}),
            json!({"id":3,"result":{"turn":{"id":"a"}}}),
            json!({"id":3,"result":{"turn":{"id":"a"}}}),
            json!({"id":4,"error":{"code":-1}}),
            json!({"id":5,"result":{"turnId":"other"}}),
            json!({"id":6,"result":{"turnId":"a"}}),
            json!({"id":6,"result":{"turnId":"a"}}),
            json!({"method":"item/completed","params":{"threadId":"t","turnId":"a",
                "item":{"type":"agentMessage","text":"ok"}}}),
            json!({"method":"turn/completed","params":{"threadId":"t",
                "turn":{"id":"a","status":"completed"}}}),
        ] {
            events.send(Some(frame)).unwrap();
        }
        if late_ack {
            events
                .send(Some(json!({"id":7,"result":{"turnId":"a"}})))
                .unwrap();
        }
        drop(events);
        let mut handed = 0;
        let store = PromptTraceStore::new();
        let result = session
            .exchange(
                &StdCliPromptRunner::new(),
                &request,
                request.prompt.clone(),
                &store,
                Instant::now(),
                &mut || handed += 1,
                generated_media::Outputs::new("codex", None, None),
                tx,
                incoming,
            )
            .unwrap();
        assert_eq!(result.reply, "ok");
        assert_eq!(handed, 1);
        let frames: Vec<_> = rx.try_iter().collect();
        assert_eq!(frames[3]["method"], "turn/start");
        assert!(frames[3]["params"]["effort"].is_null());
        assert_eq!(frames.len(), 8);
        for (i, item) in [&rejected, &wrong_turn, &accepted, &pending]
            .into_iter()
            .enumerate()
        {
            let frame = &frames[4 + i];
            assert_eq!(frame["method"], "turn/steer");
            assert_eq!(frame["id"], json!(4 + i));
            assert_eq!(frame["params"]["input"][0]["text"], item.message);
        }
        let mut remaining = vec![rejected, wrong_turn];
        if !late_ack {
            remaining.push(pending);
        }
        remaining.push(untouched);
        assert_eq!(queue.list("prompt_1"), remaining);
        assert_eq!(queue.list("thread_1"), vec![thread]);
        assert_eq!(
            store
                .snapshot("prompt_1", None)
                .events
                .iter()
                .filter(|event| event.title == "Steer accepted")
                .count(),
            1 + usize::from(late_ack)
        );
    }
}
