use chrono::{DateTime, Utc};
use fw_daemon::{
    runner::{
        AgentRunner, CancelOutcome, MAX_PROMPT_BYTES, RecordingSink, RunnerError, ServiceError,
        SessionService, StartDelegateRequest, StubAgentRunner, StubBehavior,
    },
    threads::{DelegateState, MAX_SUMMARY_BYTES, NewThread, ThreadStore},
};
use std::{fs, path::PathBuf, sync::Arc};

const PARENT: &str = "parent";
const RUN: &str = "delegate";
const SECRET: &str = "synthetic-private-prompt";

struct TestState(PathBuf);

impl TestState {
    fn new() -> Self {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).unwrap();
        let root = std::env::temp_dir().join(format!("fw-runner-adversarial-{}", hex::encode(id)));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for TestState {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn session(state: &TestState, stub: &Arc<StubAgentRunner>, now: DateTime<Utc>) -> SessionService {
    let service = SessionService::new(ThreadStore::open(&state.0).unwrap(), stub.clone());
    service
        .create_thread(
            NewThread {
                id: Some(PARENT.into()),
                title: "Parent".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    service
}

fn request() -> StartDelegateRequest {
    StartDelegateRequest {
        id: Some(RUN.into()),
        parent_thread_id: PARENT.into(),
        provider: "codex".into(),
        model: "gpt-5.3-codex".into(),
        prompt: SECRET.into(),
        worktree: None,
        permission_mode: None,
        parent_permission_ceiling: None,
        output_schema: None,
    }
}

#[test]
fn malformed_requests_never_reach_the_runner() {
    let root = TestState::new();
    let stub = Arc::new(StubAgentRunner::new());
    let now = Utc::now();
    let service = session(&root, &stub, now);
    let cases = [
        (
            "empty id",
            StartDelegateRequest {
                id: Some(String::new()),
                ..request()
            },
        ),
        (
            "slash traversal",
            StartDelegateRequest {
                id: Some("../escape".into()),
                ..request()
            },
        ),
        (
            "backslash traversal",
            StartDelegateRequest {
                id: Some(r"..\escape".into()),
                ..request()
            },
        ),
        (
            "unknown provider",
            StartDelegateRequest {
                provider: "synthetic-private-provider".into(),
                ..request()
            },
        ),
        (
            "unsupported provider",
            StartDelegateRequest {
                provider: "powershell".into(),
                ..request()
            },
        ),
        (
            "oversized UTF-8 prompt",
            StartDelegateRequest {
                prompt: format!("{}x", "é".repeat(MAX_PROMPT_BYTES / 2)),
                ..request()
            },
        ),
        (
            "NUL in prompt",
            StartDelegateRequest {
                prompt: format!("{SECRET}\0suffix"),
                ..request()
            },
        ),
        (
            "NUL in model argument",
            StartDelegateRequest {
                model: "model\0extra".into(),
                ..request()
            },
        ),
        (
            "NUL in worktree",
            StartDelegateRequest {
                worktree: Some("path\0suffix".into()),
                ..request()
            },
        ),
        (
            "model flag injection",
            StartDelegateRequest {
                model: "--json".into(),
                ..request()
            },
        ),
    ];

    for (case, input) in cases {
        let error = service.create_delegate(input, now).unwrap_err();
        assert!(
            matches!(error, ServiceError::InvalidInput(_)),
            "{case}: {error}"
        );
        let display = error.to_string();
        assert!(!display.contains(SECRET), "{case}");
        assert!(!display.contains("synthetic-private-provider"), "{case}");
        assert!(stub.recorded_runs().is_empty(), "{case}");
        assert!(service.wakeup_events().is_empty(), "{case}");
        assert!(
            matches!(service.get_delegate(RUN), Err(ServiceError::NotFound(_))),
            "{case}"
        );
    }
}

#[test]
fn missing_run_status_and_cancel_have_no_side_effects() {
    let root = TestState::new();
    let stub = Arc::new(StubAgentRunner::new());
    let now = Utc::now();
    let service = session(&root, &stub, now);

    assert!(matches!(
        service.get_delegate(RUN),
        Err(ServiceError::NotFound(_))
    ));
    assert!(matches!(
        service.cancel_delegate(RUN, None, now),
        Err(ServiceError::NotFound(_))
    ));
    assert_eq!(stub.cancel(RUN).unwrap(), CancelOutcome::NotFound);
    assert!(stub.recorded_runs().is_empty());
    assert!(service.wakeup_events().is_empty());
}

#[test]
fn repeated_cancel_and_late_finish_emit_one_event() {
    let root = TestState::new();
    let stub = Arc::new(StubAgentRunner::new());
    let now = Utc::now();
    let service = session(&root, &stub, now);
    let subscriber = Arc::new(RecordingSink::new());
    service.subscribe(subscriber.clone());

    let (working, _) = service.create_delegate(request(), now).unwrap();
    assert_eq!(working.state, DelegateState::Working);

    let cancelled = service
        .cancel_delegate(RUN, Some("first reason".into()), now)
        .unwrap();
    let repeated = service
        .cancel_delegate(RUN, Some("replacement".into()), now)
        .unwrap();
    assert_eq!(cancelled.state, DelegateState::Cancelled);
    assert_eq!(cancelled.summary.as_deref(), Some("first reason"));
    assert_eq!(repeated.summary, cancelled.summary);
    assert_eq!(
        stub.cancel(RUN).unwrap(),
        CancelOutcome::AlreadyTerminal(DelegateState::Cancelled)
    );
    assert_eq!(
        stub.finish_success(RUN, "late result"),
        Err(RunnerError::AlreadyTerminal(DelegateState::Cancelled))
    );

    let events = subscriber.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].run_id, RUN);
    assert_eq!(events[0].parent_thread_id, PARENT);
    assert_eq!(events[0].state, DelegateState::Cancelled);
    assert_eq!(events[0].summary, cancelled.summary);
    assert_eq!(service.wakeups_for_thread(PARENT), events);
    assert_eq!(
        service.get_delegate(RUN).unwrap().summary,
        cancelled.summary
    );
}

#[test]
fn maximum_size_prompt_stays_in_stdin_and_immediate_completion_emits_once() {
    let root = TestState::new();
    let stub = Arc::new(StubAgentRunner::with_behavior(
        StubBehavior::CompleteImmediately {
            summary: "offline completion".into(),
        },
    ));
    let now = Utc::now();
    let service = session(&root, &stub, now);
    let mut input = request();
    let prefix = "--flag \"quoted\" & $(literal)\n";
    input.prompt = format!("{prefix}{}", "x".repeat(MAX_PROMPT_BYTES - prefix.len()));
    let prompt = input.prompt.clone();
    let (run, plan) = service.create_delegate(input, now).unwrap();
    let command = plan.to_std_command();

    assert_eq!(command.get_program(), "codex");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        [
            "-c",
            "approval_policy=\"never\"",
            "exec",
            "--json",
            "--model",
            "gpt-5.3-codex",
            "--sandbox",
            "read-only",
            "--skip-git-repo-check",
            "-"
        ]
    );
    assert!(
        command
            .get_envs()
            .all(|(_, value)| value.is_none_or(|v| !v.to_string_lossy().contains(prefix)))
    );
    let packet = plan.stdin_prompt.as_deref().unwrap();
    assert!(packet.starts_with("Worker only."));
    assert_eq!(packet.matches(&prompt).count(), 1);
    assert!(packet.split_once(&prompt).unwrap().1.starts_with("\nReturn a receipt"));
    assert_eq!(stub.recorded_plans(), vec![plan]);
    assert_eq!(run.state, DelegateState::Completed);
    assert!(matches!(
        service.cancel_delegate(RUN, None, now),
        Err(ServiceError::Conflict(_))
    ));
    let events = service.wakeups_for_thread(PARENT);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state, DelegateState::Completed);
    assert_eq!(events[0].summary.as_deref(), Some("offline completion"));
}

#[test]
fn oversized_unicode_start_error_returns_structured_failure_and_persists_terminal_state() {
    let root = TestState::new();
    let prefix = "runner execution failed: ";
    let message = format!("{}é tail", "x".repeat(MAX_SUMMARY_BYTES - prefix.len() - 1));
    let stub = Arc::new(StubAgentRunner::with_behavior(StubBehavior::FailStart {
        message: message.clone(),
    }));
    let now = Utc::now();
    let service = session(&root, &stub, now);

    let error = service.create_delegate(request(), now).unwrap_err();
    assert!(
        matches!(&error, ServiceError::Runner(RunnerError::ExecutionFailed(actual)) if actual == &message)
    );
    assert!(!error.to_string().contains(SECRET));
    assert!(stub.recorded_runs().is_empty());

    let run = service.get_delegate(RUN).unwrap();
    assert_eq!(run.state, DelegateState::Failed);
    let summary = run.summary.as_deref().unwrap();
    assert_eq!(summary.len(), MAX_SUMMARY_BYTES - 1);
    assert!(error.to_string().contains(summary));
    let events = service.wakeups_for_thread(PARENT);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state, DelegateState::Failed);
    assert_eq!(events[0].summary, run.summary);
}
