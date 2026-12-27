use super::*;
use std::sync::atomic::AtomicUsize;

const ID: &str = "conv-1";

/// What a fake process does with each launch or prompt.
#[derive(Clone, Copy)]
enum Fake {
    /// Answers every prompt, with session totals that grow by 10 tokens a turn.
    Works,
    /// Ends before it reports any work.
    Refuses,
    /// Ends after the model started to answer.
    Breaks,
    /// Reports a conversation other than the requested one.
    OtherId,
    /// Leaves the conversation id out after the first turn.
    OmitsId,
    /// Answers this many turns, then only echoes the prompt and reports a failed result.
    Fails { after: u64, status: &'static str, message: &'static str },
    /// Runs out of quota after the model started to answer.
    Exhausts,
}

#[derive(Default)]
struct Log {
    launches: Vec<Vec<String>>,
    modes: Vec<Option<OsString>>,
    prompts: Vec<String>,
}

struct Rig {
    root: PathBuf,
    runner: StdCliPromptRunner,
    traces: PromptTraceStore,
    log: Arc<Mutex<Log>>,
    live: Arc<AtomicUsize>,
    handoffs: AtomicUsize,
}

struct Alive(Arc<AtomicUsize>);
impl Drop for Alive {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn result(turn: u64, reply: &str) -> Value {
    json!({"event":"result","result":{
        "conversation_id": ID, "status": "SUCCESS", "response": reply,
        "duration_seconds": turn as f64 * 1.5, "usage": {"input_tokens": turn * 10}
    }})
}

fn failed(id: &str, status: &str, message: &str) -> Value {
    json!({"event":"result","result":{
        "conversation_id": id, "status": status, "error": {"message": message}}})
}

fn answer(fake: Fake, turn: u64, out: &mpsc::SyncSender<Vec<u8>>) -> bool {
    let id = if matches!(fake, Fake::OtherId) { "conv-2" } else { ID };
    let mut events = vec![json!({"event":"init","conversation_id":id})];
    let step = json!({"event":"step_update","step_update":{
        "conversation_id": id, "step_type":"agent_response","state":"ACTIVE","text":"part"}});
    match fake {
        Fake::Refuses => {}
        Fake::Breaks => events.push(step),
        Fake::Fails { after, status, message } if turn > after => events.extend([
            json!({"event":"step_update","step_update":{
                "conversation_id": id, "step_type":"user_input","state":"DONE","text":"prompt"}}),
            failed(id, status, message),
        ]),
        Fake::Exhausts => events.extend([step, failed(id, "ERROR", "quota exceeded")]),
        Fake::OmitsId if turn > 1 => {
            let mut done = result(turn, &format!("reply {turn}"));
            done["result"].as_object_mut().unwrap().remove("conversation_id");
            events = vec![done];
        }
        Fake::Works | Fake::OtherId | Fake::OmitsId | Fake::Fails { .. } => {
            events.extend([step, result(turn, &format!("reply {turn}"))]);
        }
    }
    events.iter().all(|event| out.send(event.to_string().into_bytes()).is_ok())
        && !matches!(fake, Fake::Refuses | Fake::Breaks)
}

const WITHHELD: &str = "FW_DAEMON_TOKEN";

impl Rig {
    /// Launch number `n` behaves as `fakes[n]`. Further launches repeat the last one.
    fn new(label: &str, fakes: &'static [Fake]) -> Self {
        let root = crate::storage::tests::temp_root(&format!("fw-agy-warm-{label}"));
        let (log, live) = (Arc::new(Mutex::new(Log::default())), Arc::new(AtomicUsize::new(0)));
        let (seen, alive) = (Arc::clone(&log), Arc::clone(&live));
        let sessions = AgySessions::with_spawner(Arc::new(move |cmd: &mut Command| {
            let args: Vec<String> =
                cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
            let one_shot = args.iter().any(|arg| arg.starts_with("--print="));
            let launch = {
                let mut log = seen.lock().unwrap();
                log.launches.push(args);
                log.modes.push(cmd.get_envs().find(|(name, _)| *name == "FW_PERMISSION_MODE")
                    .and_then(|(_, value)| value.map(OsStr::to_owned)));
                assert!(cmd.get_envs().any(|(name, value)| name == WITHHELD && value.is_none()));
                log.launches.len() - 1
            };
            let fake = *fakes.get(launch).or(fakes.last()).unwrap();
            let (input, prompts) = mpsc::sync_channel::<String>(1);
            let (out, lines) = mpsc::sync_channel(64);
            let seen = Arc::clone(&seen);
            alive.fetch_add(1, Ordering::SeqCst);
            thread::spawn(move || {
                if one_shot {
                    answer(fake, 1, &out);
                    return;
                }
                for (turn, prompt) in (1..).zip(prompts) {
                    let frame: Value = serde_json::from_str(&prompt).unwrap();
                    seen.lock().unwrap().prompts
                        .push(frame["message"]["content"].as_str().unwrap().to_owned());
                    if !answer(fake, turn, &out) {
                        return;
                    }
                }
            });
            Ok(Proc::new(input, lines, Arc::default(), Box::new(Alive(Arc::clone(&alive)))))
        }));
        let rig = Self {
            runner: StdCliPromptRunner::new().with_media_state(root.clone()).with_agy_sessions(sessions),
            traces: PromptTraceStore::new(), root, log, live, handoffs: AtomicUsize::new(0),
        };
        rig.toggle(true);
        rig
    }

    fn toggle(&self, on: bool) {
        let patch = serde_json::from_value(json!({"agy_warm_sessions_enabled": on})).unwrap();
        crate::toggles::ToggleStore::new(&self.root).apply_patch(&patch, 1).unwrap();
    }

    fn sessions(&self) -> &AgySessions {
        self.runner.agy_sessions.as_ref().unwrap()
    }

    /// `None` means the caller must use the cold launch.
    fn turn_on(&self, thread: &str, request: &ResolvedPromptRequest)
        -> Option<Result<PromptExecutionOutput, PromptError>>
    {
        self.plan(thread, request, &request.prompt, &[], |plan, turn| {
            plan?.run(turn, &mut || { self.handoffs.fetch_add(1, Ordering::SeqCst); })
        })
    }

    /// Plan a turn whose thread recorded `recorded` and whose cold command sets `envs`.
    fn plan<T>(
        &self, thread: &str, request: &ResolvedPromptRequest, recorded: &str, envs: &[(&str, &str)],
        run: impl FnOnce(Option<Plan>, &Turn<'_>) -> T,
    ) -> T {
        let cfg = WebHostConfig::new();
        let _live = live::Scope::enter(
            Some(&cfg), Some(thread.into()), request.prompt_id.clone(), recorded,
        );
        let mut cmd = Command::new("agy");
        cmd.args(["--output-format", "stream-json", "--effort", "low", "--print=cold"]);
        // Like a cold launch from a daemon whose environment holds another credential.
        cmd.env_remove(WITHHELD);
        cmd.envs(envs.iter().copied());
        let turn = Turn {
            runner: &self.runner, request, cmd: &cmd, auth: None, model: "gemini-helium",
            store: &self.traces, prompt_id: "turn", started: Instant::now(),
        };
        run(Plan::new(&turn), &turn)
    }

    /// Start the trace, so that a blocked replay differs from a missing trace.
    fn open_trace(&self) {
        self.traces.push_event("turn", PromptTraceEvent::new("status", "Queued", "", "running", 0));
        assert!(!self.traces.replay_blocked("turn"));
    }

    fn wait_for_live(&self, count: usize) {
        let until = Instant::now() + Duration::from_secs(10);
        while self.live.load(Ordering::SeqCst) > count && Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(self.live.load(Ordering::SeqCst), count);
    }

    fn turn(&self, request: &ResolvedPromptRequest)
        -> Option<Result<PromptExecutionOutput, PromptError>>
    {
        self.turn_on("thread", request)
    }

    fn launches(&self) -> Vec<Vec<String>> {
        self.log.lock().unwrap().launches.clone()
    }

    fn drop_processes(&self) {
        let later = Instant::now() + IDLE_TTL;
        let (gone, has_warm) = self.sessions().expired(later);
        assert!(!has_warm);
        process::retire(gone);
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn request(prompt: &str, history: &[(&str, &str)]) -> ResolvedPromptRequest {
    ResolvedPromptRequest {
        prompt: prompt.into(), provider: "agy".into(), model: None, effort: None, project: None,
        attachments: vec![],
        history: history.iter().flat_map(|(user, assistant)| [
            ChatMessage::user(*user), ChatMessage::assistant(*assistant),
        ]).collect(),
        prompt_id: Some("turn".into()), permission_mode: None, agy_mode: Default::default(),
    }
}

fn reply(result: Option<Result<PromptExecutionOutput, PromptError>>) -> String {
    result.expect("warm turn").expect("reply").reply
}

#[test]
fn agy_warm_process_is_reused_with_only_the_new_message() {
    let rig = Rig::new("reuse", &[Fake::Works]);
    assert_eq!(reply(rig.turn(&request("first question", &[]))), "reply 1");
    assert_eq!(reply(rig.turn(&request("second", &[("first question", "reply 1")]))), "reply 2");
    let launches = rig.launches();
    assert_eq!(launches.len(), 1);
    assert!(launches[0].ends_with(&["--input-format".into(), "stream-json".into()]));
    assert!(!launches[0].iter().any(|arg| arg.starts_with("--print")));
    let prompts = rig.log.lock().unwrap().prompts.clone();
    assert!(prompts[1].contains("second") && !prompts[1].contains("first question"));
    rig.sessions().shutdown();
    assert_eq!(rig.live.load(Ordering::SeqCst), 0);
}

#[test]
fn agy_history_rewrite_or_changed_launch_starts_fresh() {
    let rig = Rig::new("rewrite", &[Fake::Works]);
    reply(rig.turn(&request("first", &[])));
    reply(rig.turn(&request("next", &[("first", "edited reply")])));
    assert_eq!(rig.launches().len(), 2);
    let mut other = request("later", &[("first", "edited reply"), ("next", "reply 1")]);
    other.project = Some("another".into());
    reply(rig.turn(&other));
    assert_eq!(rig.launches().len(), 3);
    assert!(!rig.launches().iter().flatten().any(|arg| arg == "--conversation"));
}

#[test]
fn agy_conversation_is_resumed_once_its_process_is_gone() {
    let rig = Rig::new("resume", &[Fake::Works]);
    reply(rig.turn(&request("first question", &[])));
    rig.drop_processes();
    assert_eq!(rig.live.load(Ordering::SeqCst), 0);
    reply(rig.turn(&request("second", &[("first question", "reply 1")])));
    let resumed = &rig.launches()[1];
    let at = resumed.iter().position(|arg| arg == "--conversation").unwrap();
    assert_eq!(resumed[at + 1], ID);
    assert!(resumed.last().unwrap().starts_with("--print="));
    assert!(!resumed.last().unwrap().contains("first question"));
}

#[test]
fn agy_cold_launch_records_a_conversation_to_resume() {
    let rig = Rig::new("cold", &[Fake::Refuses, Fake::Works]);
    let first = request("first", &[]);
    assert!(rig.turn(&first).is_none());
    let output = format!("{}\n", json!({"event":"init","conversation_id":ID}));
    rig.plan("thread", &first, "first", &[], |plan, _| {
        plan.unwrap().remember_cold(&first, &output, "cold reply");
    });
    reply(rig.turn(&request("second", &[("first", "cold reply")])));
    assert!(rig.launches()[1].iter().any(|arg| arg == ID));
}

#[test]
fn agy_failed_resume_falls_back_to_a_fresh_turn() {
    for (label, fake) in [("gone", Fake::Refuses), ("other", Fake::OtherId)] {
        let rig = Rig::new(label, if matches!(fake, Fake::Refuses) {
            &[Fake::Works, Fake::Refuses]
        } else {
            &[Fake::Works, Fake::OtherId]
        });
        reply(rig.turn(&request("first", &[])));
        rig.drop_processes();
        let second = request("second", &[("first", "reply 1")]);
        assert!(rig.turn(&second).is_none(), "{label}");
        assert!(rig.sessions().take("thread").is_none(), "{label}: a bad id is forgotten");
    }
}

#[test]
fn agy_failed_warm_start_falls_back_and_pauses_warm_starts() {
    let rig = Rig::new("cooldown", &[Fake::Refuses]);
    assert!(rig.turn(&request("first", &[])).is_none());
    assert!(rig.turn(&request("first", &[])).is_none());
    assert_eq!(rig.launches().len(), 1);
    assert_eq!(rig.live.load(Ordering::SeqCst), 0);
}

#[test]
fn agy_turn_that_started_work_is_not_repeated() {
    let rig = Rig::new("breaks", &[Fake::Breaks]);
    rig.open_trace();
    assert!(matches!(rig.turn(&request("first", &[])), Some(Err(_))));
    assert!(rig.sessions().take("thread").is_none());
    assert!(rig.traces.replay_blocked("turn"));
}

#[test]
fn agy_output_cap_after_work_started_blocks_replay() {
    let mut rig = Rig::new("cap", &[Fake::Works]);
    rig.runner.max_output_bytes = 1;
    rig.open_trace();
    let result = rig.turn(&request("first", &[]));
    assert!(matches!(&result, Some(Err(PromptError::Backend(code))) if code == "cli_output_too_large"));
    assert!(rig.traces.replay_blocked("turn"));
}

#[test]
fn agy_failed_result_settles_on_a_reused_process() {
    let rig = Rig::new("reused-fails", &[Fake::Fails { after: 1, status: "FAILED", message: "" }]);
    reply(rig.turn(&request("first", &[])));
    let result = rig.turn(&request("second", &[("first", "reply 1")]));
    assert!(matches!(result, Some(Err(PromptError::Backend(_)))));
    assert!(rig.traces.replay_blocked("turn"));
    assert_eq!(rig.launches().len(), 1);
    rig.wait_for_live(0);
}

#[test]
fn agy_final_results_settle_on_the_first_turn() {
    const DENIED: &[Fake] = &[Fake::Fails { after: 0, status: "NEEDS_PERMISSION", message: "" }];
    const TIMEOUT: &[Fake] = &[Fake::Fails { after: 0, status: "PRINT_TIMEOUT", message: "" }];
    const CANCELLED: &[Fake] = &[Fake::Fails { after: 0, status: "CANCELLED", message: "" }];
    for (label, fakes, code) in [
        ("denied", DENIED, AGY_NEEDS_PERMISSION),
        ("timeout", TIMEOUT, "agy_status_print_timeout"),
        ("cancelled", CANCELLED, "agy_status_cancelled"),
    ] {
        let rig = Rig::new(label, fakes);
        rig.open_trace();
        match rig.turn(&request("first", &[])) {
            Some(Err(PromptError::Backend(got))) => assert_eq!(got, code),
            other => panic!("{label}: {:?}", other.map(|r| r.map(|out| out.reply))),
        }
        assert!(rig.traces.replay_blocked("turn"), "{label}");
        assert_eq!(rig.handoffs.load(Ordering::SeqCst), 1, "{label}");
    }
}

/// Auto moves to the next provider only while the trace is safe to replay.
#[test]
fn agy_account_refusal_blocks_auto_only_after_work_started() {
    const QUOTA: &str = "quota exceeded";
    const OUTAGE: &str = "HTTP 503";
    for (label, fakes, reused, quota, safe) in [
        ("quota", &[Fake::Fails { after: 0, status: "ERROR", message: QUOTA }] as &[Fake], false, true, true),
        ("outage", &[Fake::Fails { after: 0, status: "ERROR", message: OUTAGE }], false, false, true),
        ("quota-reused", &[Fake::Fails { after: 1, status: "ERROR", message: QUOTA }], true, true, true),
        ("outage-reused", &[Fake::Fails { after: 1, status: "ERROR", message: OUTAGE }], true, false, true),
        ("quota-working", &[Fake::Exhausts], false, true, false),
    ] {
        let mut rig = Rig::new(label, fakes);
        let first = request("first", &[]);
        let second = request("second", &[("first", "reply 1")]);
        if reused {
            reply(rig.turn(&first));
            rig.traces = PromptTraceStore::new();
        }
        rig.open_trace();
        rig.traces.defer_terminal("turn", true);
        let handoffs = rig.handoffs.load(Ordering::SeqCst);
        match rig.turn(if reused { &second } else { &first }) {
            Some(Err(PromptError::QuotaExhausted(_))) => assert!(quota, "{label}"),
            Some(Err(PromptError::ProviderOutage(_))) => assert!(!quota, "{label}"),
            other => panic!("{label}: {:?}", other.map(|r| r.map(|out| out.reply))),
        }
        assert_eq!(rig.traces.replay_safe("turn"), safe, "{label}");
        assert_eq!(rig.handoffs.load(Ordering::SeqCst), handoffs + 1, "{label}");
        assert_eq!(rig.launches().len(), 1, "{label}");
    }
}

#[test]
fn agy_unstarted_turn_leaves_the_launch_to_the_cold_path() {
    for (label, fakes) in [
        ("silent", &[Fake::Refuses] as &[Fake]),
        ("failed", &[Fake::Fails { after: 0, status: "FAILED", message: "" }]),
    ] {
        let rig = Rig::new(label, fakes);
        rig.open_trace();
        assert!(rig.turn(&request("first", &[])).is_none(), "{label}");
        assert_eq!(rig.traces.cli_starts("turn"), 0, "{label}");
        assert_eq!(rig.handoffs.load(Ordering::SeqCst), 0, "{label}");
        assert!(!rig.traces.replay_blocked("turn"), "{label}");
    }
}

#[test]
fn agy_process_is_kept_when_later_turns_omit_the_conversation_id() {
    let rig = Rig::new("omits", &[Fake::OmitsId]);
    reply(rig.turn(&request("first", &[])));
    reply(rig.turn(&request("second", &[("first", "reply 1")])));
    let third = request("third", &[("first", "reply 1"), ("second", "reply 2")]);
    assert_eq!(reply(rig.turn(&third)), "reply 3");
    assert_eq!(rig.launches().len(), 1);
}

#[test]
fn agy_history_must_match_the_recorded_message_exactly() {
    for (label, sent, launches) in [("same", " fix the bug\n", 1), ("part", "fix", 2), ("added", "notes", 2)] {
        let rig = Rig::new(label, &[Fake::Works]);
        let first = request("notes for the model\n\nfix the bug", &[]);
        reply(rig.plan("thread", &first, "fix the bug", &[], |plan, turn| plan?.run(turn, &mut || {})));
        reply(rig.turn(&request("next", &[(sent, "reply 1")])));
        assert_eq!(rig.launches().len(), launches, "{label}");
    }
}

#[test]
fn agy_warm_launch_repeats_only_known_environment() {
    let rig = Rig::new("env", &[Fake::Works]);
    let first = request("first", &[]);
    let mode = [("FW_PERMISSION_MODE", "plan")];
    reply(rig.plan("thread", &first, "first", &mode, |plan, turn| plan?.run(turn, &mut || {})));
    assert_eq!(rig.log.lock().unwrap().modes, [Some(OsString::from("plan"))]);
    let other = [mode[0], ("OTHER", "1")];
    assert!(rig.plan("thread", &first, "first", &other, |plan, _| plan.is_none()));
}

#[test]
fn agy_estop_stops_processes_and_refuses_new_ones() {
    let rig = Rig::new("estop", &[Fake::Works]);
    let events = crate::sse::EventBus::new();
    rig.sessions().stop_on_estop(&events);
    let first = request("first", &[]);
    reply(rig.turn(&first));
    crate::estop::poll(&rig.root, &events);
    assert_eq!(rig.live.load(Ordering::SeqCst), 1);
    crate::estop::engage(&rig.root, None, chrono::Utc::now()).unwrap();
    crate::estop::poll(&rig.root, &events);
    assert!(rig.sessions().take("thread").is_none());
    rig.wait_for_live(0);
    assert!(rig.turn(&first).is_none());
    assert_eq!(rig.launches().len(), 1);
    crate::estop::clear(&rig.root).unwrap();
    // A turn that is running when the stop arrives finishes, but its process is not kept.
    let second = rig.plan("thread", &first, "first", &[], |plan, turn| {
        plan?.run(turn, &mut || crate::estop::engage(&rig.root, None, chrono::Utc::now()).unwrap())
    });
    reply(second);
    assert!(rig.sessions().take("thread").is_none());
    rig.wait_for_live(0);
    crate::estop::clear(&rig.root).unwrap();
}

#[test]
fn agy_warm_sessions_need_the_toggle_and_an_interactive_thread() {
    let rig = Rig::new("eligible", &[Fake::Works]);
    reply(rig.turn(&request("first", &[])));
    let mut detached = request("first", &[]);
    detached.prompt_id = None;
    assert!(rig.turn(&detached).is_none());
    rig.toggle(false);
    assert!(rig.turn(&request("second", &[("first", "reply 1")])).is_none());
    assert_eq!(rig.live.load(Ordering::SeqCst), 0, "turning it off stops the process");
    assert_eq!(rig.launches().len(), 1);
}

#[test]
fn agy_idle_processes_are_bounded_and_shutdown_is_final() {
    let rig = Rig::new("bounded", &[Fake::Works]);
    for thread in ["a", "b", "c"] {
        reply(rig.turn_on(thread, &request("first", &[])));
    }
    rig.wait_for_live(MAX_IDLE_PROCESSES);
    let resumable = rig.sessions().take("a").unwrap();
    assert!(resumable.warm.is_none());
    rig.sessions().shutdown();
    assert_eq!(rig.live.load(Ordering::SeqCst), 0);
    assert!(rig.turn(&request("first", &[])).is_none());
    rig.sessions().put(resumable, false);
    assert!(rig.sessions().take("a").is_none());
}

#[test]
fn warm_input_refuses_a_second_queued_turn() {
    let (input, prompts) = mpsc::sync_channel(1);
    let (_out, lines) = mpsc::sync_channel(1);
    let proc = Proc::new(input, lines, Arc::default(), Box::new(()));
    assert!(proc.send("first"));
    assert!(!proc.send("second"));
    assert!(prompts.recv().unwrap().contains("first"));
    assert!(proc.send("retry"));
}

#[test]
fn agy_session_totals_become_turn_usage() {
    let (input, _prompts) = mpsc::sync_channel(1);
    let (_out, lines) = mpsc::sync_channel(1);
    let mut proc = Proc::new(input, lines, Arc::default(), Box::new(()));
    let (mut first, mut second) = (result(1, "a"), result(2, "b"));
    proc.usage_for_turn(&mut first);
    proc.usage_for_turn(&mut second);
    for event in [first, second] {
        assert_eq!(event["result"]["usage"]["input_tokens"], 10);
        assert_eq!(event["result"]["duration_seconds"], 1.5);
    }
}

#[test]
fn agy_conversation_ids_cannot_be_flags() {
    assert!(valid_id("0b6f-41.a_b"));
    for id in ["", "--mode", "a b", "a\nb"] {
        assert!(!valid_id(id), "{id:?}");
    }
}

/// `findstr` and `cat` echo their input, like a CLI that answers and waits for more.
#[test]
fn agy_real_process_exits_when_it_is_retired() {
    #[cfg(windows)]
    let mut cmd = Command::new("findstr");
    #[cfg(windows)]
    cmd.arg("^");
    #[cfg(unix)]
    let mut cmd = Command::new("cat");
    let mut proc = process::spawn(&mut cmd).unwrap();
    assert!(proc.usable());
    assert!(proc.send("hello"));
    proc.close_input();
    let process::Read::Line(line) = proc.next(Duration::from_secs(20)) else { panic!("no echo") };
    assert_eq!(serde_json::from_slice::<Value>(&line).unwrap()["message"]["content"], "hello");
    assert!(matches!(proc.next(Duration::from_secs(20)), process::Read::Closed));
    process::retire(vec![proc]);
}
