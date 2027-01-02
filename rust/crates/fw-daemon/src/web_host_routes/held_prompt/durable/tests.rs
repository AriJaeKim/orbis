use super::super::tests::make_held;
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

const ID: &str = "outage-thread";

/// Fails with the first `failures` outages, then answers.
struct Flaky {
    calls: AtomicUsize,
    failures: usize,
    stdout: &'static str,
}

impl Flaky {
    fn new(failures: usize, stdout: &'static str) -> Arc<Self> {
        Arc::new(Self { calls: AtomicUsize::new(0), failures, stdout })
    }
}

impl PromptExecutor for Flaky {
    fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) < self.failures {
            return Err(cli_runner_io::cli_exit_failure(
                "codex", Some(1), b"HTTP 503: overloaded", self.stdout.as_bytes(),
            ));
        }
        Ok(PromptExecutionOutput {
            reply: "recovered".into(),
            provider: req.provider.clone(),
            model: req.model.clone().unwrap_or_default(),
            latency_ms: None,
        })
    }
}

struct Fixture {
    dir: PathBuf,
    store: Arc<Mutex<ThreadStore>>,
    now: DateTime<Utc>,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let dir = crate::storage::tests::temp_root(&format!("fw-outage-{label}"));
        let store = Arc::new(Mutex::new(ThreadStore::open(&dir).unwrap()));
        let now = Utc::now();
        store.lock().unwrap().create_thread(crate::threads::NewThread {
            id: Some(ID.into()),
            title: "Outage".into(),
            provider: "codex".into(),
            model: "gpt-5.4".into(),
            project_id: None,
        }, now).unwrap();
        Self { dir, store, now }
    }

    /// A daemon start on this fixture's data directory.
    fn start(&self, executor: Arc<Flaky>) -> WebHostConfig {
        WebHostConfig::default()
            .with_usage_limit_recovery()
            .with_outage_recovery(&self.dir)
            .with_prompt_threads(Arc::clone(&self.store))
            .with_prompt_executor(executor)
    }

    fn ask(&self, cfg: &WebHostConfig) -> Value {
        let body = json!({"prompt":"task","thread_id":ID,"record_in_thread":true}).to_string();
        let mut turn = PromptTurn::default();
        let response = with_snapshot(|snap| respond_api_prompt_inner(
            None, body.as_bytes(), snap, Some(cfg), None, None, None, None, self.now, None, None,
            &mut turn,
        ));
        turn.finish(&response);
        serde_json::from_slice(&response.body).unwrap()
    }

    fn due(&self, cfg: &WebHostConfig, at: i64) -> Option<(HeldPrompt, crate::storage::FileLock)> {
        cfg.take_due_prompt(&self.store, &json!({}), DateTime::from_timestamp_millis(at).unwrap())
    }

    fn messages(&self) -> usize {
        self.store.lock().unwrap().get_thread(ID).unwrap().messages.len()
    }
}

fn with_snapshot<T>(run: impl FnOnce(&Snapshot<'_>) -> T) -> T {
    let providers = json!({"codex":{"enabled":true,"models":["gpt-5.4"]}});
    run(&Snapshot { status: &json!({}).into(), providers: &providers })
}

fn view(cfg: &WebHostConfig, at: i64) -> Option<crate::provider_outage::View> {
    cfg.outages.as_ref().unwrap().view(Owner::Thread(ID), at)
}

#[test]
fn an_outage_replays_after_a_restart_and_clears_when_the_provider_answers() {
    let fixture = Fixture::new("restart");
    let body = fixture.ask(&fixture.start(Flaky::new(1, "")));
    assert_eq!(body["error"]["code"], "provider_outage", "{body}");
    let due = body["error"]["next_retry_at_ms"].as_i64().unwrap();
    assert!(due > fixture.now.timestamp_millis());

    let executor = Flaky::new(0, "");
    let cfg = fixture.start(executor.clone());
    let waiting = view(&cfg, due - 1).unwrap();
    assert_eq!((waiting.state, waiting.attempts_used), ("waiting", Some(1)));
    assert!(fixture.due(&cfg, due - 1).is_none());
    let (held, lock) = fixture.due(&cfg, due).expect("the saved prompt is due");
    let at = DateTime::from_timestamp_millis(due).unwrap();
    with_snapshot(|snap| held.resume_with_lock(snap, &cfg, at, Some(lock)));
    assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.messages(), 3);
    assert_eq!(view(&cfg, due), None);
    // The claim is durable, so another start cannot replay the turn again.
    assert!(fixture.due(&fixture.start(Flaky::new(0, "")), due + 1).is_none());
}

#[test]
fn a_second_outage_draws_on_the_same_budget_and_a_new_turn_resets_it() {
    let fixture = Fixture::new("budget");
    let cfg = fixture.start(Flaky::new(2, ""));
    let due = fixture.ask(&cfg)["error"]["next_retry_at_ms"].as_i64().unwrap();
    let (held, lock) = fixture.due(&cfg, due).unwrap();
    let at = DateTime::from_timestamp_millis(due).unwrap();
    with_snapshot(|snap| held.resume_with_lock(snap, &cfg, at, Some(lock)));
    let state = view(&cfg, due).unwrap();
    assert_eq!((state.state, state.attempts_used), ("waiting", Some(2)));
    assert!(state.next_attempt_at_ms.unwrap() >= due + 60_000);

    // The breaker is open now, but it never holds back the user's own turn.
    let body = fixture.ask(&cfg);
    assert!(body.get("error").is_none(), "{body}");
    assert_eq!(view(&cfg, due), None);
    assert!(fixture.due(&cfg, due + 600_000).is_none());
}

#[test]
fn a_turn_that_produced_output_is_not_replayed() {
    let fixture = Fixture::new("output");
    let cfg = fixture.start(Flaky::new(1, "half an answer"));
    let body = fixture.ask(&cfg);
    assert_eq!(body["error"]["code"], "provider_outage", "{body}");
    assert!(body["error"]["next_retry_at_ms"].is_null());
    assert!(fixture.due(&cfg, fixture.now.timestamp_millis() + 600_000).is_none());
}

#[test]
fn a_full_queue_is_reported_and_parks_the_outage() {
    let fixture = Fixture::new("capacity");
    let cfg = fixture.start(Flaky::new(1, ""));
    let thread = fixture.store.lock().unwrap().get_thread(ID).unwrap();
    let far = fixture.now.timestamp_millis() + 3_600_000;
    for n in 0..MAX_HELD_PROMPTS {
        let mut filler = make_held(&thread, "m", far);
        filler.candidate.id = format!("filler-{n}");
        cfg.held_prompts.as_ref().unwrap().lock().unwrap()
            .insert(filler.candidate.id.clone(), filler);
    }
    let body = fixture.ask(&cfg);
    assert_eq!(body["error"]["recovery_error"], HELD_PROMPT_CAPACITY, "{body}");
    assert_eq!(view(&cfg, far).unwrap().state, "parked");
}

#[test]
fn a_dropped_prompt_leaves_no_pending_outage() {
    for overdue in [false, true] {
        let fixture = Fixture::new("dropped");
        let cfg = fixture.start(Flaky::new(1, ""));
        let due = fixture.ask(&cfg)["error"]["next_retry_at_ms"].as_i64().unwrap();
        assert_eq!(view(&cfg, due - 1).unwrap().state, "waiting");
        let outages = cfg.outages.as_ref().unwrap();
        if overdue {
            let thread = fixture.store.lock().unwrap().get_thread(ID).unwrap();
            let past = fixture.now.timestamp_millis() - MAX_OVERDUE_ARM_MS - 60_000;
            let (saved, payload) = make_held(&thread, "m", past).payload().unwrap();
            outages.save_held(ID, &saved.class, &payload, past);
        } else {
            outages.save_held(ID, "provider_outage", "{}", due);
        }
        drop(cfg);
        let cfg = fixture.start(Flaky::new(0, ""));
        assert_eq!(view(&cfg, due - 1), None);
        assert!(fixture.due(&cfg, due + 1).is_none());
    }
}

#[test]
fn a_saved_prompt_keeps_its_access_and_a_damaged_one_is_refused() {
    let fixture = Fixture::new("payload");
    let thread = fixture.store.lock().unwrap().get_thread(ID).unwrap();
    let mut held = make_held(&thread, "m", fixture.now.timestamp_millis());
    held.permission_mode = Some(ClaudePermissionMode::DontAsk);
    held.agy_mode = HeadlessMode::resolve(Some("plan"), false, None);
    let (_, text) = held.payload().unwrap();
    let back = HeldPrompt::from_payload(ID, &text).unwrap();
    assert_eq!(back.permission_mode, held.permission_mode);
    assert_eq!(back.agy_mode, held.agy_mode);
    assert!(back.matches_thread(&thread) == held.matches_thread(&thread));
    let saved: Value = serde_json::from_str(&text).unwrap();
    for (field, value) in [
        ("agy_mode", json!("yolo")),
        ("access", json!("root")),
        ("permission_mode", json!("everything")),
        ("class", json!("provider_outage")),
        ("class", json!("other")),
        ("extra", json!(1)),
    ] {
        let mut damaged = saved.clone();
        damaged[field] = value;
        assert!(HeldPrompt::from_payload(ID, &damaged.to_string()).is_none(), "{field}");
    }
}
