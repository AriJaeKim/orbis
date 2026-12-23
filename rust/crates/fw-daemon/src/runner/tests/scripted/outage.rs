use super::*;
use crate::provider_outage::{Owner, ProviderOutages, View};
use crate::runner::cancel_watch::CancelWatch;
use crate::runner::outage_sink::{OutageSink, Replay};

/// Four hundred times faster than the wall clock, so a 30 second wait takes 75 ms.
fn fast_clock() -> i64 {
    static START: OnceLock<(i64, Instant)> = OnceLock::new();
    let (at, started) = START.get_or_init(|| (Utc::now().timestamp_millis(), Instant::now()));
    at + i64::try_from(started.elapsed().as_millis()).unwrap() * 400
}

fn with_outages(label: &str, runner: ScriptRunner, fast: bool) -> (SessionService, Arc<ScriptRunner>, PathBuf) {
    let (mut svc, runner, root) = service(label, runner);
    let (mut outages, held) = ProviderOutages::open(&root, Utc::now().timestamp_millis());
    assert!(held.is_empty());
    if fast {
        outages.clock = fast_clock;
    }
    svc.outages = Some(Arc::new(outages));
    (svc, runner, root)
}

fn start(svc: &SessionService) {
    svc.create_delegate(delegate_request("child", "parent"), Utc::now()).unwrap();
}

fn view(svc: &SessionService) -> Option<View> {
    let outages = svc.outages.as_ref().unwrap();
    outages.view(Owner::Delegate("child"), outages.now())
}

#[test]
fn a_run_that_hit_an_outage_is_started_again_and_reports_once() {
    let steps = [Step::Outage, Step::Outage, Step::Reply("done")];
    let (svc, runner, _) = with_outages("outage-recovers", ScriptRunner::new(&steps), true);
    start(&svc);
    let done = ended(&svc, "child");
    assert_eq!((done.state, done.summary.as_deref()), (DelegateState::Completed, Some("done")));
    let runs = runner.requests();
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].run_id, "child");
    assert!(runs[1].run_id != "child" && runs[1].run_id != runs[2].run_id);
    assert!(runs.iter().all(|run| run.prompt == runs[0].prompt));
    assert_told_once(&svc, DelegateState::Completed);
    assert_eq!(view(&svc), None);
    wait_for("the slot is free", || runner.live.load(Ordering::SeqCst) == 0);
}

#[test]
fn an_outage_that_lasts_ends_the_run_with_its_own_failure() {
    let (svc, runner, _) = with_outages("outage-lasts", ScriptRunner::new(&[Step::Outage; 9]), true);
    start(&svc);
    let done = ended(&svc, "child");
    assert_eq!((done.state, done.summary.as_deref()), (DelegateState::Failed, Some("provider was down")));
    assert!((2..=8).contains(&runner.requests().len()), "{} runs", runner.requests().len());
    assert_eq!(view(&svc).unwrap().state, "parked");
    assert_told_once(&svc, DelegateState::Failed);
}

#[test]
fn a_waiting_run_shows_its_budget_and_can_be_cancelled() {
    let (svc, runner, _) = with_outages("outage-cancel-wait", ScriptRunner::new(&[Step::Outage]), false);
    start(&svc);
    wait_for("the run waits", || view(&svc).is_some());
    let waiting = view(&svc).unwrap();
    assert_eq!((waiting.state, waiting.attempts_used, waiting.parked), ("waiting", Some(1), Some(false)));
    assert!(waiting.next_attempt_at_ms.unwrap() > Utc::now().timestamp_millis());
    assert!(!svc.get_delegate("child").unwrap().state.is_terminal());

    let done = svc.cancel_delegate("child", Some("enough".into()), Utc::now()).unwrap();
    assert_eq!((done.state, done.summary.as_deref()), (DelegateState::Cancelled, Some("enough")));
    assert_told_once(&svc, DelegateState::Cancelled);
    assert_eq!(runner.requests().len(), 1);
    wait_for("the budget is gone", || view(&svc).is_none());
}

#[test]
fn a_waiting_run_holds_a_drain_and_a_committed_restart_ends_it() {
    let (svc, runner, _) = with_outages("outage-restart", ScriptRunner::new(&[Step::Outage]), false);
    start(&svc);
    wait_for("the run waits", || view(&svc).is_some() && runner.live.load(Ordering::SeqCst) == 0);
    assert_eq!(svc.drain_delegate_count(), Some(1));
    svc.admission.interrupt();
    let done = ended(&svc, "child");
    assert_eq!((done.state, done.summary.as_deref()), (DelegateState::Failed, Some("provider was down")));
    assert_told_once(&svc, DelegateState::Failed);
    assert_eq!(runner.requests().len(), 1);
    wait_for("the drain is idle", || svc.drain_delegate_count() == Some(0));
}

#[test]
fn a_cancel_reaches_the_run_that_was_started_again() {
    let steps = [Step::Outage, Step::Hang];
    let (svc, runner, _) = with_outages("outage-cancel-run", ScriptRunner::new(&steps), true);
    start(&svc);
    wait_for("the second run", || runner.requests().len() == 2);
    svc.cancel_delegate("child", None, Utc::now()).unwrap();
    let second = runner.requests()[1].run_id.clone();
    wait_for("the second run stopped", || runner.cancelled.lock().unwrap().contains(&second));
    assert_told_once(&svc, DelegateState::Cancelled);
}

#[test]
fn a_run_waits_for_a_free_slot_and_stops_when_policy_changes() {
    let steps = [Step::Outage, Step::Reply("done")];
    let (svc, runner, _) = with_outages("outage-slot", ScriptRunner::new(&steps), true);
    start(&svc);
    runner.limit.store(0, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(runner.requests().len(), 1);
    runner.limit.store(1, Ordering::SeqCst);
    assert_eq!(ended(&svc, "child").state, DelegateState::Completed);

    let (svc, runner, root) = with_outages("outage-policy", ScriptRunner::new(&[Step::Outage]), true);
    *runner.on_start.lock().unwrap() = Some(Box::new(move |_| {
        let policy = r#"{"schema_version":1,"organization":"Org","limits":{"denied_providers":["codex"]}}"#;
        fs::write(root.join("policy.json"), policy).unwrap();
    }));
    start(&svc);
    assert_eq!(ended(&svc, "child").state, DelegateState::Failed);
    assert_eq!(runner.requests().len(), 1);
}

#[test]
fn a_change_after_the_last_check_still_stops_the_next_run() {
    let (svc, runner, root) = with_outages("outage-guard", ScriptRunner::new(&[Step::Outage]), true);
    deny_second_run(&runner, &root);
    start(&svc);
    let done = ended(&svc, "child");
    assert_eq!((done.state, done.summary.as_deref()), (DelegateState::Failed, Some("provider was down")));
    assert_eq!(runner.requests().len(), 1);
    wait_for("the slot is free", || runner.live.load(Ordering::SeqCst) == 0);
}

#[test]
fn a_slot_is_passed_on_before_the_ending_unless_there_was_an_outage() {
    #[derive(Default)]
    struct Slots(Mutex<Vec<RunnerPermit>>);
    impl CompletionSink for Slots {
        fn emit(&self, _: CompletionEvent) {}
        fn keep_slot(&self, permit: RunnerPermit) {
            self.0.lock().unwrap().push(permit);
        }
    }
    let (svc, runner, _) = with_outages("outage-keep-slot", ScriptRunner::new(&[]), true);
    let request = sample_request(AgentProvider::Codex, "test");
    let plan = crate::runner::build_command_plan(&request).unwrap();
    let inner = Arc::new(Slots::default());
    let sink = OutageSink::new(
        inner.clone(),
        CancelWatch::new(svc.thread_store(), Arc::default(), svc.admission.clone()),
        svc.outages.clone().unwrap(),
        Replay { runner: runner.clone(), request, plan, may_run: Arc::new(|_| true) },
    );
    sink.keep_slot(runner.reserve_capacity().unwrap());
    assert_eq!(inner.0.lock().unwrap().len(), 1);
    sink.provider_outage(None);
    sink.keep_slot(runner.reserve_capacity().unwrap());
    assert_eq!(inner.0.lock().unwrap().len(), 1);
    assert_eq!(runner.live.load(Ordering::SeqCst), 1, "a waiting run frees its slot");
}

#[test]
fn other_failures_and_a_disabled_setting_never_start_a_second_run() {
    let (svc, runner, _) = with_outages("outage-other", ScriptRunner::new(&[Step::Failure]), true);
    start(&svc);
    assert_eq!(ended(&svc, "child").state, DelegateState::Failed);
    assert_eq!((runner.requests().len(), view(&svc)), (1, None));

    let (svc, runner, _) = service("outage-off", ScriptRunner::new(&[Step::Outage]));
    start(&svc);
    assert_eq!(ended(&svc, "child").state, DelegateState::Failed);
    assert_eq!(runner.requests().len(), 1);
}

#[test]
fn an_outage_and_a_repair_share_one_delegate() {
    let steps = [Step::Outage, Step::Reply("three"), Step::Reply("{\"count\": 3}")];
    let (svc, runner, _) = with_outages("outage-structured", ScriptRunner::new(&steps), true);
    // One slot serves every run, so a waiting run must not hold it.
    runner.limit.store(1, Ordering::SeqCst);
    let input = StartDelegateRequest {
        output_schema: Some(serde_json::json!({"type": "object", "required": ["count"]})),
        ..delegate_request("child", "parent")
    };
    svc.create_delegate(input, Utc::now()).unwrap();
    let done = ended(&svc, "child");
    assert_eq!(done.state, DelegateState::Completed);
    let view = svc.structured_output(&done).unwrap();
    assert_eq!((view.schema_valid, view.attempts), (Some(true), Some(2)));
    assert_eq!(runner.requests().len(), 3);
    assert_told_once(&svc, DelegateState::Completed);
    wait_for("the slot is free", || runner.live.load(Ordering::SeqCst) == 0);
}
