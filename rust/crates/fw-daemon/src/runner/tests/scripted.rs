//! A runner that ends each run from its own thread, as a real child process does.
use super::*;
use std::collections::{BTreeSet, VecDeque};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

mod outage;
mod prefix;
mod structured;

/// How the next run ends.
#[derive(Clone, Copy)]
enum Step {
    Reply(&'static str),
    /// The provider was down before the run did anything.
    Outage,
    Failure,
    /// Runs until it is cancelled.
    Hang,
}

type OnStart = Box<dyn Fn(&RunRequest) + Send + Sync>;

struct ScriptRunner {
    steps: Mutex<VecDeque<Step>>,
    runs: Mutex<Vec<(RunRequest, Instant)>>,
    cancelled: Arc<Mutex<BTreeSet<String>>>,
    live: Arc<AtomicUsize>,
    limit: AtomicUsize,
    stagger_ms: u64,
    /// Runs between the service's own checks and the launch guard.
    before_guard: Mutex<Option<OnStart>>,
    on_start: Mutex<Option<OnStart>>,
}

impl ScriptRunner {
    fn new(steps: &[Step]) -> Self {
        Self {
            steps: Mutex::new(steps.iter().copied().collect()),
            runs: Mutex::default(),
            cancelled: Arc::default(),
            live: Arc::default(),
            limit: AtomicUsize::new(usize::MAX),
            stagger_ms: 0,
            before_guard: Mutex::default(),
            on_start: Mutex::default(),
        }
    }

    fn requests(&self) -> Vec<RunRequest> {
        self.runs.lock().unwrap().iter().map(|(request, _)| request.clone()).collect()
    }

    fn started_at(&self, id: &str) -> Option<Instant> {
        self.runs.lock().unwrap().iter().find(|(request, _)| request.run_id == id).map(|(_, at)| *at)
    }
}

impl AgentRunner for ScriptRunner {
    fn prefix_stagger_ms(&self) -> u64 {
        self.stagger_ms
    }

    fn active_delegate_count(&self) -> Option<usize> {
        Some(self.live.load(Ordering::SeqCst))
    }

    fn reserve_capacity(&self) -> Result<RunnerPermit, RunnerError> {
        let limit = self.limit.load(Ordering::SeqCst);
        if self.live.load(Ordering::SeqCst) >= limit {
            return Err(RunnerError::AtCapacity { limit });
        }
        self.live.fetch_add(1, Ordering::SeqCst);
        let live = Arc::clone(&self.live);
        Ok(RunnerPermit::for_owner(1, move || {
            live.fetch_sub(1, Ordering::SeqCst);
        }))
    }

    fn start(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
    ) -> Result<RunHandle, RunnerError> {
        self.start_reserved(request, plan, sink, self.reserve_capacity()?)
    }

    fn start_reserved(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
        permit: RunnerPermit,
    ) -> Result<RunHandle, RunnerError> {
        if let Some(before_guard) = &*self.before_guard.lock().unwrap() {
            before_guard(request);
        }
        let live = sink.launch_guard(request)
            .map_err(|err| RunnerError::ExecutionFailed(err.to_string()))?
            .and_then(|guard| guard.live);
        if let Some(on_start) = &*self.on_start.lock().unwrap() {
            on_start(request);
        }
        self.runs.lock().unwrap().push((request.clone(), Instant::now()));
        let step = self.steps.lock().unwrap().pop_front().expect("an unexpected run");
        let run_id = request.run_id.clone();
        let (request, cancelled) = (request.clone(), Arc::clone(&self.cancelled));
        std::thread::spawn(move || {
            let _live = live;
            std::thread::sleep(Duration::from_millis(5));
            let (state, text) = match step {
                Step::Reply(text) => (DelegateState::Completed, text),
                Step::Failure => (DelegateState::Failed, "exited with code 1"),
                Step::Outage => {
                    sink.provider_outage(None);
                    (DelegateState::Failed, "provider was down")
                }
                Step::Hang => {
                    while !cancelled.lock().unwrap().contains(&request.run_id) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    (DelegateState::Cancelled, "stopped")
                }
            };
            if sink.wants_full_reply() {
                sink.keep_slot(permit);
            } else {
                drop(permit);
            }
            let reply = state.has_reply().then_some(text);
            sink.emit_with_reply(
                CompletionEvent {
                    run_id: request.run_id.clone(),
                    parent_thread_id: request.parent_thread_id.clone(),
                    provider: request.provider.as_str().into(),
                    model: request.model.clone(),
                    state,
                    summary: Some(text.into()),
                    emitted_at: Utc::now().to_rfc3339(),
                    survivors: None,
                },
                reply,
            );
        });
        Ok(RunHandle { run_id, state: DelegateState::Working, plan: plan.clone(), summary: None })
    }

    fn cancel(&self, run_id: &str) -> Result<CancelOutcome, RunnerError> {
        if self.started_at(run_id).is_none() {
            return Ok(CancelOutcome::NotFound);
        }
        self.cancelled.lock().unwrap().insert(run_id.to_owned());
        Ok(CancelOutcome::Cancelled)
    }
}

/// The service with a parent thread, its runner and its state directory.
fn service(label: &str, runner: ScriptRunner) -> (SessionService, Arc<ScriptRunner>, PathBuf) {
    let root = temp_root(label);
    let runner = Arc::new(runner);
    let mut svc = SessionService::new(ThreadStore::open(&root).unwrap(), runner.clone());
    svc.managed_policy_path = root.join("policy.json");
    parent_thread(&svc, "parent");
    (svc, runner, root)
}

/// Refuses the delegate's provider from the first run that is not the delegate's own.
fn deny_second_run(runner: &ScriptRunner, root: &std::path::Path) {
    let path = root.join("policy.json");
    *runner.before_guard.lock().unwrap() = Some(Box::new(move |request| {
        if request.run_id != "child" {
            let policy = r#"{"schema_version":1,"organization":"Org","limits":{"denied_providers":["codex"]}}"#;
            fs::write(&path, policy).unwrap();
        }
    }));
}

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The run once its parent was told how it ended.
fn ended(svc: &SessionService, id: &str) -> crate::threads::DelegateRun {
    wait_for("the parent was told", || svc.wakeup_events().iter().any(|event| event.run_id == id));
    svc.get_delegate(id).unwrap()
}

/// The parent sees one ending. A second one would arrive shortly after the first.
fn assert_told_once(svc: &SessionService, state: DelegateState) {
    std::thread::sleep(Duration::from_millis(150));
    let events = svc.wakeup_events();
    assert_eq!(events.iter().map(|event| event.state).collect::<Vec<_>>(), [state]);
}
