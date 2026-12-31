use super::*;
use crate::threads::structured_output::{StructuredStatus, StructuredView};
use serde_json::json;

const BAD: &str = "The count is three.";
const GOOD: &str = "```json\n{\"count\": 3}\n```";

fn request(id: &str) -> StartDelegateRequest {
    StartDelegateRequest {
        output_schema: Some(json!({
            "type": "object",
            "properties": {"count": {"type": "integer"}},
            "required": ["count"],
        })),
        prompt: "ORIGINAL TASK".into(),
        ..delegate_request(id, "parent")
    }
}

fn view(svc: &SessionService, id: &str) -> StructuredView {
    svc.structured_output(&svc.get_delegate(id).unwrap()).unwrap()
}

fn run(label: &str, steps: &[Step]) -> (SessionService, Arc<ScriptRunner>, PathBuf) {
    let (svc, runner, root) = service(label, ScriptRunner::new(steps));
    svc.create_delegate(request("child"), Utc::now()).unwrap();
    (svc, runner, root)
}

#[test]
fn a_matching_reply_is_accepted_without_a_repair() {
    let (svc, runner, _) = run("structured-valid", &[Step::Reply(GOOD)]);
    let done = ended(&svc, "child");
    assert_eq!(done.state, DelegateState::Completed);
    assert_eq!(done.summary.as_deref(), Some(GOOD));
    let view = view(&svc, "child");
    assert_eq!((view.status, view.schema_valid, view.attempts), (StructuredStatus::Valid, Some(true), Some(1)));
    assert_eq!(view.value, Some(json!({"count": 3})));
    let runs = runner.requests();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].prompt.contains("ORIGINAL TASK") && runs[0].prompt.contains("\"count\""));
}

#[test]
fn one_read_only_repair_is_charged_before_it_starts() {
    let (svc, runner, root) = service(
        "structured-repair",
        ScriptRunner::new(&[Step::Reply(BAD), Step::Reply(GOOD)]),
    );
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    *runner.on_start.lock().unwrap() = Some(Box::new(move |_| {
        let store = ThreadStore::open(&root).unwrap();
        let view = store.structured_view("child", DelegateState::Working).unwrap();
        log.lock().unwrap().push((view.status, view.attempts));
    }));
    runner.limit.store(1, Ordering::SeqCst);
    svc.create_delegate(request("child"), Utc::now()).unwrap();

    let done = ended(&svc, "child");
    assert_eq!(done.state, DelegateState::Completed);
    assert_eq!(done.summary.as_deref(), Some("{\"count\":3}"));
    let repaired = view(&svc, "child");
    assert_eq!((repaired.status, repaired.attempts), (StructuredStatus::Valid, Some(2)));
    assert!(repaired.errors.is_empty());
    assert_eq!(
        *seen.lock().unwrap(),
        [(StructuredStatus::Pending, Some(1)), (StructuredStatus::Correcting, Some(2))]
    );
    let runs = runner.requests();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].permission_mode, PermissionMode::ReadOnly);
    assert_ne!(runs[1].run_id, "child");
    assert!(runs[1].prompt.contains(BAD) && !runs[1].prompt.contains("ORIGINAL TASK"));
    assert_told_once(&svc, DelegateState::Completed);
    wait_for("the slot is free", || runner.live.load(Ordering::SeqCst) == 0);
}

#[test]
fn a_failed_repair_delivers_the_original_reply() {
    for (label, second) in [
        ("structured-invalid", Step::Reply("{\"count\": \"many\"}")),
        ("structured-repair-fails", Step::Failure),
    ] {
        let (svc, runner, _) = run(label, &[Step::Reply(BAD), second]);
        let done = ended(&svc, "child");
        assert_eq!(done.state, DelegateState::Completed, "{label}");
        assert_eq!(done.summary.as_deref(), Some(BAD), "{label}");
        let view = view(&svc, "child");
        assert_eq!((view.schema_valid, view.attempts), (Some(false), Some(2)), "{label}");
        assert!(!view.errors.is_empty() && view.value.is_none(), "{label}");
        assert!(!view.errors.concat().contains("many"), "{label}");
        assert_eq!(runner.requests().len(), 2, "{label}");
        assert_told_once(&svc, DelegateState::Completed);
    }
}

#[test]
fn a_cancel_during_the_repair_stops_it_and_is_the_only_ending() {
    let (svc, runner, _) = run("structured-cancel", &[Step::Reply(BAD), Step::Hang]);
    wait_for("the repair started", || runner.requests().len() == 2);
    let done = svc.cancel_delegate("child", Some("enough".into()), Utc::now()).unwrap();
    assert_eq!(done.state, DelegateState::Cancelled);
    assert_eq!(done.summary.as_deref(), Some("enough"));
    let repair = runner.requests()[1].run_id.clone();
    wait_for("the repair stopped", || runner.cancelled.lock().unwrap().contains(&repair));
    assert_told_once(&svc, DelegateState::Cancelled);
    assert_eq!(view(&svc, "child").status, StructuredStatus::NotValidated);
}

#[test]
fn no_repair_runs_after_a_failure_or_once_policy_forbids_it() {
    let (svc, runner, _) = run("structured-failed", &[Step::Failure]);
    assert_eq!(ended(&svc, "child").state, DelegateState::Failed);
    assert_eq!(view(&svc, "child").status, StructuredStatus::NotValidated);
    assert_eq!(runner.requests().len(), 1);

    let (svc, runner, root) = service("structured-policy", ScriptRunner::new(&[Step::Reply(BAD)]));
    *runner.on_start.lock().unwrap() = Some(Box::new(move |_| {
        let policy = r#"{"schema_version":1,"organization":"Org","limits":{"denied_providers":["codex"]}}"#;
        fs::write(root.join("policy.json"), policy).unwrap();
    }));
    svc.create_delegate(request("child"), Utc::now()).unwrap();
    assert_eq!(ended(&svc, "child").summary.as_deref(), Some(BAD));
    let view = view(&svc, "child");
    assert_eq!((view.schema_valid, view.attempts), (Some(false), Some(1)));
}

#[test]
fn a_change_after_the_last_check_still_stops_the_repair() {
    let (svc, runner, root) = service("structured-guard", ScriptRunner::new(&[Step::Reply(BAD)]));
    deny_second_run(&runner, &root);
    svc.create_delegate(request("child"), Utc::now()).unwrap();
    assert_eq!(ended(&svc, "child").summary.as_deref(), Some(BAD));
    assert_eq!(view(&svc, "child").schema_valid, Some(false));
    assert_eq!(runner.requests().len(), 1);
}

#[test]
fn a_request_without_a_schema_writes_nothing_and_keeps_its_prompt() {
    let (svc, runner, root) = service("structured-none", ScriptRunner::new(&[Step::Reply(BAD)]));
    svc.create_delegate(delegate_request("child", "parent"), Utc::now()).unwrap();
    let done = ended(&svc, "child");
    assert_eq!(done.summary.as_deref(), Some(BAD));
    assert_eq!(svc.structured_output(&done), None);
    assert_eq!(runner.requests()[0].prompt, "Do the work");
    let path = ThreadStore::open(&root).unwrap().delegate_live_path("child").unwrap();
    assert!(!path.with_extension("structured").exists());
}

#[test]
fn an_unsupported_schema_is_refused_before_anything_is_stored() {
    let (svc, runner, _) = service("structured-refused", ScriptRunner::new(&[]));
    let input = StartDelegateRequest {
        output_schema: Some(json!({"type": "string", "pattern": "^a"})),
        ..delegate_request("child", "parent")
    };
    assert!(svc.create_delegate(input, Utc::now()).is_err());
    assert!(svc.get_delegate("child").is_err());
    assert!(runner.requests().is_empty());
}
