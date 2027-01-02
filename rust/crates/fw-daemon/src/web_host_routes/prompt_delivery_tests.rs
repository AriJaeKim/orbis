use super::*;
use crate::storage::tests::TempDir;
use std::sync::mpsc;

fn body(response: &Response) -> Value {
    serde_json::from_slice(&response.body).unwrap()
}

fn post(cfg: &WebHostConfig, path: &str, payload: &Value) -> Response {
    let body = payload.to_string();
    let raw = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let status = json!({});
    let providers = json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}});
    let snap = Snapshot { status: &status.into(), providers: &providers };
    crate::http::route_with_web_host(raw.as_bytes(), &snap, cfg, None, Utc::now())
}

fn steer(cfg: &WebHostConfig, request: &str) -> Response {
    post(cfg, V1_PROMPT_STEER_PATH, &json!({
        "thread_id":"thread", "message":"use the new name", "requestId":request, "whenIdle":"reject",
    }))
}

fn config(dir: &TempDir) -> WebHostConfig {
    let mut cfg = WebHostConfig::new();
    cfg.core_dir = Some(dir.path().to_owned());
    cfg
}

/// Reports each prompt, then holds the turn until released or interrupted.
struct Turns {
    started: mpsc::Sender<String>,
    release: Mutex<mpsc::Receiver<()>>,
    ignore_interrupt: bool,
}

impl PromptExecutor for Turns {
    fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        self.started.send(request.prompt.clone()).unwrap();
        let release = self.release.lock().unwrap();
        for _ in 0..1000 {
            if release.recv_timeout(Duration::from_millis(10)).is_ok()
                || (thread_prompt_interrupted() && !self.ignore_interrupt)
            {
                break;
            }
        }
        Ok(PromptExecutionOutput {
            reply: "done".into(),
            provider: request.provider.clone(),
            model: "claude-sonnet-4-5".into(),
            latency_ms: None,
        })
    }
}

fn turns(dir: &TempDir, ignore_interrupt: bool) -> (WebHostConfig, mpsc::Receiver<String>, mpsc::Sender<()>) {
    let (started, ready) = mpsc::channel();
    let (release, held) = mpsc::channel();
    let cfg = config(dir).with_prompt_executor(Arc::new(Turns {
        started, release: Mutex::new(held), ignore_interrupt,
    }));
    (cfg, ready, release)
}

fn prompt(text: &str, id: &str, mode: Option<&str>) -> Value {
    let mut value = json!({"prompt":text, "provider":"claude", "thread_id":"thread", "prompt_id":id});
    if let Some(mode) = mode {
        value["delivery_mode"] = json!(mode);
    }
    value
}

const TURN: Duration = Duration::from_secs(5);

#[test]
fn steer_is_reported_as_steered_only_after_the_runner_acknowledges_it() {
    let dir = TempDir::new("steer-ack");
    let cfg = config(&dir);
    let active = cfg.begin_thread_prompt("thread").unwrap();
    active.bind_request(None, Some("run".into()));

    // No live reader: the message is safe in the queue, and the answer says so.
    let queued = body(&steer(&cfg, "one"));
    assert_eq!(queued["delivered_mode"], "queued");
    assert_eq!(queued["delivery"], STEER_DELIVERY_ACTIVE_TURN);
    assert_eq!(queued["prompt_id"], "run");
    assert_eq!(queued["steer_id"], queued["steer"]["id"]);
    assert_eq!(cfg.prompt_steer_queue.drain("thread").len(), 1);

    // Same path a Codex app-server turn takes: reserve, acknowledge, then trace.
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let until = Instant::now() + TURN;
            let taken = loop {
                if let Some(taken) = cfg.prompt_steer_queue.reserve_live("run", Some("thread")) {
                    break taken;
                }
                assert!(Instant::now() < until, "steer was never queued");
                std::thread::sleep(Duration::from_millis(5));
            };
            let id = taken.commit().pop().unwrap().id;
            cfg.prompt_trace_store
                .push_event("run", PromptTraceEvent::new("status", ACCEPTED_EVENT, &id, "ok", 1));
        });
        let steered = body(&steer(&cfg, "two"));
        assert_eq!(steered["delivered_mode"], "steered");
        assert_eq!(steered["steer"]["message"], "use the new name");
    });
    assert!(cfg.prompt_steer_queue.list("thread").is_empty());
}

#[test]
fn steer_reserved_but_never_acknowledged_stays_queued() {
    let dir = TempDir::new("steer-unacked");
    let cfg = config(&dir);
    let active = cfg.begin_thread_prompt("thread").unwrap();
    active.bind_request(None, Some("run".into()));
    let (item, _) = cfg.prompt_steer_queue.enqueue("thread", "hold", Utc::now()).unwrap();
    let reserved = cfg.prompt_steer_queue.reserve_live("run", Some("thread")).unwrap();
    assert_eq!(cfg.steer_outcome("thread", Some("run"), &item.id), "queued");
    drop(reserved);
    assert_eq!(cfg.prompt_steer_queue.list("thread").len(), 1);
}

#[test]
fn estop_blocks_steers_but_still_releases_claimed_ones() {
    let dir = TempDir::new("steer-estop");
    let cfg = config(&dir);
    let active = cfg.begin_thread_prompt("thread").unwrap();
    active.bind_request(None, Some("run".into()));
    cfg.prompt_steer_queue.enqueue("thread", "earlier", Utc::now()).unwrap();
    let claimed = cfg.prompt_steer_queue.claim("thread");
    crate::estop::engage(dir.path(), None, Utc::now()).unwrap();

    let blocked = steer(&cfg, "blocked");
    assert_eq!(blocked.status, 503);
    assert_eq!(body(&blocked)["error"]["code"], crate::estop::BLOCKED);
    for mode in ["steer", "interrupt"] {
        let refused = post(&cfg, "/v1/prompt", &prompt("change", "p2", Some(mode)));
        assert_eq!(body(&refused)["error"]["code"], crate::estop::BLOCKED);
    }
    assert!(cfg.prompt_steer_queue.list("thread").is_empty());
    assert!(cfg.is_thread_prompt_active("thread"));

    let ack = post(&cfg, V1_PROMPT_STEER_PATH, &json!({"thread_id":"thread", "ack_ids":[claimed[0].id]}));
    assert_eq!(body(&ack)["acknowledged"], 1);
    // Without a readable state directory the stop cannot be checked, so refuse.
    let unknown = steer(&WebHostConfig::new(), "blind");
    assert_eq!(body(&unknown)["error"]["code"], "estop_unavailable");
}

#[test]
fn idle_steer_starts_a_normal_turn_and_only_reports_when_asked() {
    let dir = TempDir::new("steer-idle");
    let (cfg, ready, release) = turns(&dir, false);
    for mode in ["steer", "interrupt"] {
        release.send(()).unwrap();
        let response = post(&cfg, "/v1/prompt", &prompt("hello", mode, Some(mode)));
        assert_eq!(response.status, 200);
        assert_eq!(body(&response)["delivered_mode"], STARTED);
        assert!(ready.recv_timeout(TURN).unwrap().contains("hello"));
    }
    release.send(()).unwrap();
    let plain = post(&cfg, "/v1/prompt", &prompt("hello", "plain", None));
    assert!(body(&plain).get("delivered_mode").is_none());
    assert!(cfg.prompt_steer_queue.list("thread").is_empty());
    let invalid = post(&cfg, "/v1/prompt", &prompt("hello", "bad", Some("shout")));
    assert_eq!(invalid.status, 400);
}

#[test]
fn create_thread_with_a_delivery_mode_never_touches_the_running_thread() {
    let dir = TempDir::new("steer-create");
    let cfg = config(&dir);
    let active = cfg.begin_thread_prompt("thread").unwrap();
    active.bind_request(None, Some("run".into()));
    for mode in ["steer", "interrupt"] {
        let mut request = prompt("change", "p2", Some(mode));
        request.as_object_mut().unwrap().remove("thread_id");
        request["create_thread"] = json!({"id":"thread"});
        let refused = post(&cfg, "/v1/prompt", &request);
        assert_eq!((refused.status, code(&refused)), (400, json!("create_thread_conflict")), "{mode}");
        assert!(cfg.prompt_steer_queue.list("thread").is_empty(), "{mode}");
        let running = cfg.active_thread_prompts.lock().unwrap();
        assert_eq!(running["thread"].signal.load(Ordering::Acquire), 0, "{mode}");
    }
}

#[test]
fn prompt_with_steer_mode_joins_the_running_turn_and_keeps_its_limits() {
    let dir = TempDir::new("steer-mode");
    let (cfg, ready, release) = turns(&dir, false);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| post(&cfg, "/v1/prompt", &prompt("first", "p1", None)));
        ready.recv_timeout(TURN).unwrap();
        assert_eq!(post(&cfg, "/v1/prompt", &prompt("second", "p2", None)).status, 409);

        let sent = body(&post(&cfg, "/v1/prompt", &prompt("second", "p2", Some("steer"))));
        assert_eq!(sent["delivered_mode"], "queued");
        assert_eq!(sent["prompt_id"], "p1");
        let again = post(&cfg, "/v1/prompt", &prompt("second", "p2", Some("steer")));
        assert_eq!(body(&again)["error"]["code"], "duplicate_request_id");
        // A retry of the running turn must not steer or stop itself.
        for mode in ["steer", "interrupt"] {
            assert_eq!(post(&cfg, "/v1/prompt", &prompt("first", "p1", Some(mode))).status, 409);
        }
        for (field, value) in [
            ("read_only", json!(true)),
            ("permission_mode", json!("default")),
            ("mode", json!("plan")),
            ("mode", json!("read_only")),
            ("mode", json!(" Read-Only ")),
        ] {
            let mut limited = prompt("limited", "p3", Some("steer"));
            limited[field] = value;
            let refused = post(&cfg, "/v1/prompt", &limited);
            assert_eq!(body(&refused)["error"]["code"], "steer_options_unsupported");
        }
        assert_eq!(cfg.prompt_steer_queue.list("thread").len(), 1);
        release.send(()).unwrap();
        assert_eq!(first.join().unwrap().status, 200);
    });
}

#[test]
fn interrupt_mode_stops_the_running_turn_and_starts_the_new_one() {
    let dir = TempDir::new("steer-interrupt");
    let (cfg, ready, release) = turns(&dir, false);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| post(&cfg, "/v1/prompt", &prompt("first", "p1", None)));
        ready.recv_timeout(TURN).unwrap();
        let second = scope.spawn(|| post(&cfg, "/v1/prompt", &prompt("second", "p2", Some("interrupt"))));
        assert!(ready.recv_timeout(TURN).unwrap().contains("second"));
        assert_eq!(body(&first.join().unwrap())["error"]["code"], "prompt_interrupted");
        release.send(()).unwrap();
        assert_eq!(body(&second.join().unwrap())["delivered_mode"], STARTED);
    });
}

fn code(response: &Response) -> Value {
    body(response)["error"]["code"].clone()
}

#[test]
fn interrupt_that_cannot_stop_in_time_queues_the_message_once() {
    let dir = TempDir::new("steer-slow-stop");
    let (cfg, ready, release) = turns(&dir, true);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| post(&cfg, "/v1/prompt", &prompt("first", "p1", None)));
        ready.recv_timeout(TURN).unwrap();
        let second = prompt("second", "p2", Some("interrupt"));
        let kept = body(&post(&cfg, "/v1/prompt", &second));
        assert_eq!(kept["delivered_mode"], "queued");
        // The old turn is still running, and the receipt says so.
        assert_eq!(kept["target_active"], true);
        assert_eq!(kept["delivery"], STEER_DELIVERY_ACTIVE_TURN);
        assert_eq!(kept["prompt_id"], "p1");
        assert_eq!(kept["steer"]["requestId"], "p2");
        assert_eq!(code(&post(&cfg, "/v1/prompt", &second)), "duplicate_request_id");
        let waiting = cfg.prompt_steer_queue.list("thread");
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].message, "second");
        release.send(()).unwrap();
        first.join().unwrap();
    });
}

#[test]
fn interrupt_fallback_refuses_limits_it_cannot_apply() {
    let packet = json!({"version": 1, "task_id": "t", "objective": "Check"});
    let limits = [
        ("read_only", json!(true)),
        ("permission_mode", json!("default")),
        ("mode", json!("plan")),
        ("task_packet", packet),
    ];
    // Every request waits out the interrupt, so run them side by side.
    std::thread::scope(|scope| {
        for (field, value) in limits {
            scope.spawn(move || {
                let dir = TempDir::new("steer-fallback-limits");
                let (cfg, ready, release) = turns(&dir, true);
                std::thread::scope(|scope| {
                    let first = scope.spawn(|| post(&cfg, "/v1/prompt", &prompt("first", "p1", None)));
                    ready.recv_timeout(TURN).unwrap();
                    let mut limited = prompt("limited", "p2", Some("interrupt"));
                    limited[field] = value;
                    let refused = post(&cfg, "/v1/prompt", &limited);
                    release.send(()).unwrap();
                    first.join().unwrap();
                    assert_eq!(code(&refused), "steer_options_unsupported", "{field}");
                    assert_eq!(refused.status, 409);
                    assert!(cfg.prompt_steer_queue.list("thread").is_empty(), "{field}");
                });
            });
        }
    });
}

#[test]
fn estop_pressed_during_the_interrupt_wait_refuses_the_message() {
    for stops_late in [false, true] {
        let dir = TempDir::new("steer-estop-wait");
        let (cfg, ready, release) = turns(&dir, true);
        std::thread::scope(|scope| {
            let first = scope.spawn(|| post(&cfg, "/v1/prompt", &prompt("first", "p1", None)));
            ready.recv_timeout(TURN).unwrap();
            let second = scope.spawn(|| post(&cfg, "/v1/prompt", &prompt("second", "p2", Some("interrupt"))));
            // Admission has passed once the running turn has been told to stop.
            wait_for_interrupt(&cfg);
            crate::estop::engage(dir.path(), None, Utc::now()).unwrap();
            if stops_late {
                release.send(()).unwrap();
            }
            let refused = second.join().unwrap();
            if !stops_late {
                release.send(()).unwrap();
            }
            first.join().unwrap();
            assert_eq!(refused.status, 503);
            assert_eq!(code(&refused), crate::estop::BLOCKED);
        });
        assert!(cfg.prompt_steer_queue.list("thread").is_empty());
        assert!(ready.try_recv().is_err(), "the refused message ran");
    }
}

#[test]
fn interrupt_estop_check_fails_closed_without_a_state_directory() {
    let missing = estop_refusal(&WebHostConfig::new()).unwrap();
    assert_eq!(missing.status, 503);
    assert_eq!(code(&missing), "estop_unavailable");

    // The same fallbacks as admission: the thread store, then the routing toggles.
    let dir = TempDir::new("steer-estop-dir");
    let threads = Arc::new(Mutex::new(ThreadStore::open(dir.path()).unwrap()));
    let by_threads = WebHostConfig::new().with_prompt_threads(Arc::clone(&threads));
    let mut by_toggles = WebHostConfig::new();
    by_toggles.task_routing_toggles = Some(ToggleStore::new(dir.path()));
    let by_core = config(&dir);
    for cfg in [&by_threads, &by_toggles, &by_core] {
        assert!(estop_refusal(cfg).is_none());
        assert!(!prompt_dispatch::estopped(cfg));
    }
    crate::estop::engage(dir.path(), None, Utc::now()).unwrap();
    for cfg in [&by_threads, &by_toggles, &by_core] {
        assert_eq!(code(&estop_refusal(cfg).unwrap()), crate::estop::BLOCKED);
        assert!(prompt_dispatch::estopped(cfg));
    }
    std::thread::scope(|scope| {
        let _ = scope.spawn(|| {
            let _held = threads.lock().unwrap();
            panic!("poison the thread store");
        }).join();
    });
    assert_eq!(code(&estop_refusal(&by_threads).unwrap()), "estop_unavailable");
    assert!(prompt_dispatch::estopped(&by_threads));
}

#[test]
fn steer_retried_after_its_turn_ended_never_runs_twice() {
    for durable in [false, true] {
        let dir = TempDir::new("steer-lost-response");
        let (mut cfg, ready, release) = turns(&dir, false);
        if durable {
            cfg.prompt_steer_queue = Arc::new(PromptSteerQueue::durable(dir.path()));
        }
        std::thread::scope(|scope| {
            let first = scope.spawn(|| post(&cfg, "/v1/prompt", &prompt("first", "p1", None)));
            ready.recv_timeout(TURN).unwrap();
            // The caller never sees this answer.
            let lost = post(&cfg, "/v1/prompt", &prompt("second", "p2", Some("steer")));
            assert_eq!(body(&lost)["delivered_mode"], "queued");
            release.send(()).unwrap();
            assert_eq!(first.join().unwrap().status, 200);
        });
        assert!(!cfg.is_thread_prompt_active("thread"));
        // Refused while the message waits, and after a turn has read it.
        for delivered in [false, true] {
            if delivered {
                assert_eq!(cfg.prompt_steer_queue.drain("thread").len(), 1);
            }
            for mode in ["steer", "interrupt"] {
                let again = post(&cfg, "/v1/prompt", &prompt("second", "p2", Some(mode)));
                assert_eq!(again.status, 409);
                assert_eq!(code(&again), "duplicate_request_id", "{durable} {delivered} {mode}");
            }
        }
        assert!(ready.try_recv().is_err(), "the steer ran again as its own turn");
        assert!(cfg.prompt_steer_queue.list("thread").is_empty());
    }
}

#[test]
fn only_read_only_modes_count_as_a_limit() {
    for (mode, limited) in [("plan", true), ("read_only", true), ("READ-ONLY", true), ("auto", false), ("accept-edits", false)] {
        let req: PromptRequest = serde_json::from_value(json!({"prompt":"hi", "mode":mode})).unwrap();
        assert_eq!(has_unsupported_steer_options(&req), limited, "{mode}");
    }
}

#[test]
fn every_valid_prompt_id_keeps_its_duplicate_check() {
    let long = "a".repeat(128);
    let ids = ["turn.1", "run:42", "_lead", "con", long.as_str()];
    for id in ids {
        assert!(is_valid_thread_output_id(id) && validate_id(id).is_err(), "{id}");
        assert!(validate_id(&steer_key(id)).is_ok(), "{id}");
        assert_eq!(steer_key(id), steer_key(id));
    }
    assert_ne!(steer_key("turn.1"), steer_key("turn:1"));
    assert_eq!(steer_key("p2"), "p2");

    let dir = TempDir::new("steer-any-id");
    let (cfg, ready, release) = turns(&dir, false);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| post(&cfg, "/v1/prompt", &prompt("first", "p1", None)));
        ready.recv_timeout(TURN).unwrap();
        for id in ids {
            let message = prompt("second", id, Some("steer"));
            assert_eq!(body(&post(&cfg, "/v1/prompt", &message))["delivered_mode"], "queued", "{id}");
            assert_eq!(code(&post(&cfg, "/v1/prompt", &message)), "duplicate_request_id", "{id}");
        }
        assert_eq!(cfg.prompt_steer_queue.list("thread").len(), ids.len());
        release.send(()).unwrap();
        first.join().unwrap();
    });
    // The retry is still refused once the turn has ended.
    for id in ids {
        let again = post(&cfg, "/v1/prompt", &prompt("second", id, Some("interrupt")));
        assert_eq!(code(&again), "duplicate_request_id", "{id}");
    }
}

/// Waits until the running turn has been told to stop.
fn wait_for_interrupt(cfg: &WebHostConfig) {
    let until = Instant::now() + TURN;
    while cfg.active_thread_prompts.lock().unwrap()["thread"].signal.load(Ordering::Acquire) != PROMPT_INTERRUPTED {
        assert!(Instant::now() < until, "the turn was never interrupted");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn interrupt_rechecks_for_a_copy_queued_while_it_waited() {
    let dir = TempDir::new("steer-overlap-queued");
    let (cfg, ready, release) = turns(&dir, true);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| post(&cfg, "/v1/prompt", &prompt("first", "p1", None)));
        ready.recv_timeout(TURN).unwrap();
        let second = scope.spawn(|| post(&cfg, "/v1/prompt", &prompt("second", "run:2", Some("interrupt"))));
        wait_for_interrupt(&cfg);
        // The other copy gave up waiting and was queued, then its text was delivered.
        cfg.prompt_steer_queue.enqueue_submission(
            "thread", "second", Utc::now(), Some(&steer_key("run:2")), IdleDispatchMode::Queue, true,
        ).unwrap();
        assert_eq!(cfg.prompt_steer_queue.drain("thread").len(), 1);
        release.send(()).unwrap();
        first.join().unwrap();
        // Lets a wrongly started turn finish, so a regression fails instead of hanging.
        release.send(()).unwrap();
        assert_eq!(code(&second.join().unwrap()), "duplicate_request_id");
    });
    assert!(ready.try_recv().is_err(), "the message ran again");
}

#[test]
fn completed_interrupt_cannot_run_again_on_an_idle_thread() {
    let dir = TempDir::new("interrupt-idle-retry");
    let (cfg, ready, release) = turns(&dir, true);
    let message = prompt("second", "p2", Some("interrupt"));
    release.send(()).unwrap();
    assert_eq!(post(&cfg, "/v1/prompt", &message).status, 200);
    assert!(ready.recv_timeout(TURN).unwrap().contains("second"));
    release.send(()).unwrap();
    let retry = post(&cfg, "/v1/prompt", &message);
    assert_eq!(retry.status, 409);
    assert_eq!(code(&retry), "duplicate_request_id");
    assert!(ready.try_recv().is_err());
}

#[test]
fn overlapping_interrupts_with_one_prompt_id_run_once() {
    let dir = TempDir::new("steer-overlap-ran");
    let (cfg, ready, release) = turns(&dir, true);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| post(&cfg, "/v1/prompt", &prompt("first", "p1", None)));
        ready.recv_timeout(TURN).unwrap();
        let copies = [(); 2].map(|()| {
            scope.spawn(|| post(&cfg, "/v1/prompt", &prompt("second", "p2", Some("interrupt"))))
        });
        wait_for_interrupt(&cfg);
        for _ in 0..3 {
            release.send(()).unwrap();
        }
        first.join().unwrap();
        let mut statuses = copies.map(|copy| copy.join().unwrap().status);
        statuses.sort_unstable();
        assert_eq!(statuses, [200, 409]);
    });
    assert!(ready.recv_timeout(TURN).unwrap().contains("second"));
    assert!(ready.try_recv().is_err(), "both copies ran");
}
