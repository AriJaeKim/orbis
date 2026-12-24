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
    let snap = Snapshot { status: &status, providers: &providers };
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
        for (field, value) in [("read_only", json!(true)), ("permission_mode", json!("default"))] {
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

#[test]
fn interrupt_that_cannot_stop_in_time_queues_the_message() {
    let dir = TempDir::new("steer-slow-stop");
    let (cfg, ready, release) = turns(&dir, true);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| post(&cfg, "/v1/prompt", &prompt("first", "p1", None)));
        ready.recv_timeout(TURN).unwrap();
        let kept = body(&post(&cfg, "/v1/prompt", &prompt("second", "p2", Some("interrupt"))));
        assert_eq!(kept["delivered_mode"], "queued");
        assert_eq!(cfg.prompt_steer_queue.list("thread")[0].message, "second");
        release.send(()).unwrap();
        first.join().unwrap();
    });
}
