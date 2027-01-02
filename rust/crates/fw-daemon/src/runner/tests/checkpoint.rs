//! A child that stops at its context checkpoint is replaced by a fresh one.
use super::*;
use crate::runner::{CommandPlan, RunHandle};
use crate::threads::MAX_SUMMARY_BYTES;
use fw_core::child_checkpoint::{
    CHECKPOINT_DIR_ENV, CHECKPOINT_SEQUENCE_ENV, CHECKPOINT_TOKENS_ENV, CheckpointDraft,
    ChildCheckpoint, MAX_CHILD_CHECKPOINT_RELAUNCHES,
};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

mod cancel;
mod ends;
mod preempt;

const THRESHOLD: u64 = 100_000;

struct CheckpointRunner {
    inner: StubAgentRunner,
    tokens: Option<u64>,
    full: AtomicBool,
    panic_on_reserve: AtomicBool,
    panic_on_start: AtomicBool,
    fail_cancel: AtomicBool,
    disabled: AtomicBool,
}

impl AgentRunner for CheckpointRunner {
    fn supports_program(&self, _: &str) -> bool {
        true
    }
    fn child_checkpoint_tokens(&self) -> Option<u64> {
        self.tokens.filter(|_| !self.disabled.load(Ordering::SeqCst))
    }
    fn active_delegate_count(&self) -> Option<usize> {
        self.inner.active_delegate_count()
    }
    fn reserve_capacity(&self) -> Result<RunnerPermit, RunnerError> {
        if self.full.load(Ordering::SeqCst) {
            return Err(RunnerError::AtCapacity { limit: 1 });
        }
        assert!(!self.panic_on_reserve.load(Ordering::SeqCst), "reserve panic for the test");
        Ok(RunnerPermit::unlimited())
    }
    fn start(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
    ) -> Result<RunHandle, RunnerError> {
        assert!(!self.panic_on_start.load(Ordering::SeqCst), "start panic for the test");
        self.inner.start(request, plan, sink)
    }
    fn cancel(&self, run_id: &str) -> Result<CancelOutcome, RunnerError> {
        if self.fail_cancel.load(Ordering::SeqCst) {
            return Err(RunnerError::ExecutionFailed("no signal".into()));
        }
        self.inner.cancel(run_id)
    }
}

struct Fixture {
    root: PathBuf,
    runner: Arc<CheckpointRunner>,
    svc: Arc<SessionService>,
}

fn write_meter_status(root: &Path, codex_pct: f64, claude_pct: f64, pacing: serde_json::Value) {
    let now = Utc::now().to_rfc3339();
    let status = serde_json::json!({
        "provider_pacing_modes": pacing,
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "as_of": now,
                "five_hour": {"pct": claude_pct},
                "seven_day": {"pct": claude_pct}
            },
            "codex": {
                "ok": true,
                "stale": false,
                "as_of": now,
                "five_hour": {"pct": codex_pct, "window_min": 300},
                "weekly": {"pct": codex_pct, "window_min": 10080}
            }
        }
    });
    fs::write(root.join("status.json"), serde_json::to_vec(&status).unwrap()).unwrap();
}

fn fixture(label: &str, tokens: Option<u64>) -> Fixture {
    let root = temp_root(label);
    write_meter_status(&root, 20.0, 20.0, serde_json::json!({}));
    let runner = Arc::new(CheckpointRunner {
        inner: StubAgentRunner::new(),
        tokens,
        full: AtomicBool::new(false),
        panic_on_reserve: AtomicBool::new(false),
        panic_on_start: AtomicBool::new(false),
        fail_cancel: AtomicBool::new(false),
        disabled: AtomicBool::new(false),
    });
    let svc = SessionService::new(ThreadStore::open(&root).unwrap(), runner.clone()).into_shared();
    parent_thread(&svc, "parent");
    Fixture { root, runner, svc }
}

impl Fixture {
    fn start(&self, id: &str) {
        self.svc
            .create_delegate(
                StartDelegateRequest {
                    prompt: "Port the parser. Only touch src/parser.".into(),
                    worktree: Some("C:/wt/task".into()),
                    ..delegate_request(id, "parent")
                },
                Utc::now(),
            )
            .unwrap();
    }

    fn plan(&self, id: &str) -> CommandPlan {
        let runs = self.runner.inner.recorded_runs();
        runs.into_iter().find(|r| r.run_id == id).unwrap().plan
    }

    /// Does what the hook does in a real child: writes to the exported directory.
    fn checkpoint(&self, id: &str, sequence: u32) -> PathBuf {
        let env = self.plan(id).env;
        let draft = CheckpointDraft {
            goal: "Port the parser".into(),
            progress: format!("Finished stage {sequence}"),
            remaining: vec!["Port the error type".into()],
            files: vec!["src/parser.rs".into()],
            branch: Some("feat/parser".into()),
        };
        ChildCheckpoint::from_draft(
            id,
            sequence,
            104_233,
            THRESHOLD,
            Utc::now().to_rfc3339(),
            &draft,
            None,
        )
        .write(Path::new(&env[CHECKPOINT_DIR_ENV]))
        .unwrap()
    }

    /// Ends `id` with `CONTINUE` and waits until the parent was told.
    fn hand_over(&self, id: &str) -> crate::threads::DelegateRun {
        self.runner
            .inner
            .finish_success(id, "CONTINUE: tests are green so far")
            .unwrap();
        self.settled(id)
    }

    fn settled(&self, id: &str) -> crate::threads::DelegateRun {
        let deadline = Instant::now() + Duration::from_secs(20);
        let store = ThreadStore::open(&self.root).unwrap();
        while store.delivery_pending(id).unwrap() {
            assert!(Instant::now() < deadline, "{id} was never delivered");
            std::thread::sleep(Duration::from_millis(10));
        }
        store.get_delegate(id).unwrap()
    }

    fn started(&self) -> usize {
        self.runner.inner.recorded_runs().len()
    }
}

fn successor(run: &crate::threads::DelegateRun) -> String {
    run.checkpoint
        .as_ref()
        .unwrap()
        .relaunched_as
        .clone()
        .unwrap()
}

#[test]
fn a_checkpointed_child_is_replaced_with_its_task_scope_and_checkpoint() {
    let f = fixture("ckpt-relaunch", Some(THRESHOLD));
    f.start("first");
    let env = f.plan("first").env;
    assert_eq!(env[CHECKPOINT_TOKENS_ENV], "100000");
    assert_eq!(env[CHECKPOINT_SEQUENCE_ENV], "0");
    f.checkpoint("first", 1);

    let first = f.hand_over("first");
    assert_eq!(first.state, DelegateState::Continued);
    let view = first.checkpoint.clone().unwrap();
    assert_eq!(view.relaunch_count, 0);
    assert_eq!(view.latest_checkpoint_path, None, "its file is gone");
    assert_eq!(
        (view.checkpoint_sequence, view.checkpoint_tokens),
        (Some(1), Some(104_233))
    );
    assert_eq!(view.terminal_reason, None);

    let next = successor(&first);
    let second = f.svc.get_delegate(&next).unwrap();
    assert_eq!(second.state, DelegateState::Working);
    assert_eq!(second.worktree, first.worktree);
    assert_eq!(
        (&second.provider, &second.model),
        (&first.provider, &first.model)
    );
    assert_eq!(second.capability_grant, first.capability_grant);
    assert_eq!(second.delegation_depth, first.delegation_depth);
    assert_eq!(second.root_task_id.as_deref(), Some("first"));
    let view = second.checkpoint.unwrap();
    assert_eq!(view.relaunch_count, 1);
    assert_eq!(view.continued_from.as_deref(), Some("first"));
    assert_eq!(view.relaunched_as, None);

    let plan = f.plan(&next);
    assert_eq!(plan.env[CHECKPOINT_SEQUENCE_ENV], "1");
    let prompt = plan.stdin_prompt.unwrap();
    for part in [
        "Port the parser. Only touch src/parser.",
        "Finished stage 1",
        "- Port the error type",
        "- src/parser.rs",
        "Branch: feat/parser",
        "tests are green so far",
    ] {
        assert!(prompt.contains(part), "missing {part:?} in {prompt}");
    }

    // The parent hears about the handover once, with the structured state.
    let messages = delegate_messages(&f.svc, "parent");
    assert_eq!(messages.len(), 1);
    assert!(
        messages[0].content.contains(&next),
        "{}",
        messages[0].content
    );
    let page = f.svc.wake_inbox().poll(Some("parent"), 0, 10);
    assert_eq!(page.events.len(), 1);
    let payload = &page.events[0].payload;
    assert_eq!(payload["state"], "continued");
    assert_eq!(payload["succeeded"], false);
    assert_eq!(payload["checkpoint"]["relaunched_as"], next);
    assert_eq!(payload["checkpoint"]["checkpoint_sequence"], 1);

    // The fresh child finishes like any other.
    f.runner.inner.finish_success(&next, "All done").unwrap();
    assert_eq!(f.settled(&next).state, DelegateState::Completed);
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn the_chain_stops_at_the_relaunch_cap() {
    let f = fixture("ckpt-cap", Some(THRESHOLD));
    f.start("first");
    let mut id = "first".to_owned();
    for sequence in 1..=MAX_CHILD_CHECKPOINT_RELAUNCHES {
        f.checkpoint(&id, sequence);
        let run = f.hand_over(&id);
        assert_eq!(run.state, DelegateState::Continued);
        id = successor(&run);
        assert_eq!(
            f.svc.get_delegate(&id).unwrap().root_task_id.as_deref(),
            Some("first")
        );
    }
    let prompt = f.plan(&id).stdin_prompt.unwrap();
    for sequence in 1..=MAX_CHILD_CHECKPOINT_RELAUNCHES {
        assert!(prompt.contains(&format!("Finished stage {sequence}")));
    }
    assert_eq!(prompt.matches("Only touch src/parser.").count(), 1);

    f.checkpoint(&id, MAX_CHILD_CHECKPOINT_RELAUNCHES + 1);
    let last = f.hand_over(&id);
    assert_eq!(last.state, DelegateState::Blocked);
    let view = last.checkpoint.unwrap();
    assert_eq!(
        view.terminal_reason.as_deref(),
        Some("checkpoint_relaunch_cap_reached")
    );
    assert_eq!(view.relaunch_count, MAX_CHILD_CHECKPOINT_RELAUNCHES);
    assert_eq!(
        view.checkpoint_sequence,
        Some(MAX_CHILD_CHECKPOINT_RELAUNCHES + 1)
    );
    assert_eq!(f.started(), MAX_CHILD_CHECKPOINT_RELAUNCHES as usize + 1);
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn an_unusable_checkpoint_fails_the_child_with_its_reason() {
    let f = fixture("ckpt-invalid", Some(THRESHOLD));
    for (id, reason) in [
        ("missing", "checkpoint_missing"),
        ("corrupt", "checkpoint_corrupt"),
        ("oversized", "checkpoint_corrupt"),
        ("borrowed", "checkpoint_corrupt"),
    ] {
        f.start(id);
        let started = f.started();
        match id {
            "missing" => {}
            "corrupt" => {
                let path = f.checkpoint(id, 1);
                let text = fs::read_to_string(&path).unwrap();
                fs::write(&path, text.replace("Finished stage 1", "Finished stage 9")).unwrap();
            }
            "oversized" => fs::write(f.checkpoint(id, 1), vec![b' '; 64 * 1024]).unwrap(),
            _ => {
                f.start("other");
                let other = f.checkpoint("other", 1);
                fs::copy(&other, other.with_file_name("borrowed.json")).unwrap();
            }
        }
        let started = started.max(f.started());
        let run = f.hand_over(id);
        assert_eq!(run.state, DelegateState::Failed, "{id}");
        let summary = run.summary.unwrap();
        assert!(
            summary.starts_with(reason) && summary.contains("tests are green"),
            "{summary}"
        );
        let view = run.checkpoint.unwrap();
        assert_eq!(view.terminal_reason.as_deref(), Some(reason));
        assert_eq!(view.relaunched_as, None);
        assert_eq!(f.started(), started, "{id} must not start a fresh child");
    }
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn a_fresh_child_waits_for_a_slot_and_gives_up_when_none_frees() {
    let f = fixture("ckpt-capacity", Some(THRESHOLD));
    f.start("first");
    f.start("second");
    f.runner.full.store(true, Ordering::SeqCst);
    f.checkpoint("first", 1);
    f.runner.inner.finish_success("first", "CONTINUE").unwrap();
    // The parent is not told to wait for a run that does not exist yet.
    let store = ThreadStore::open(&f.root).unwrap();
    assert!(store.delivery_pending("first").unwrap());
    f.svc.recover_completions().unwrap();
    assert!(delegate_messages(&f.svc, "parent").is_empty());
    f.runner.full.store(false, Ordering::SeqCst);
    assert_eq!(f.settled("first").state, DelegateState::Continued);
    assert_eq!(f.started(), 3);

    f.runner.full.store(true, Ordering::SeqCst);
    f.checkpoint("second", 1);
    let blocked = f.hand_over("second");
    assert_eq!(blocked.state, DelegateState::Blocked);
    let view = blocked.checkpoint.unwrap();
    assert_eq!(
        view.terminal_reason.as_deref(),
        Some("checkpoint_relaunch_at_capacity")
    );
    assert_eq!(view.relaunched_as, None);
    assert!(blocked.summary.unwrap().contains("tests are green"));
    assert_eq!(f.started(), 3);
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn a_shortened_report_still_names_processes_that_outlived_the_child() {
    let f = fixture("ckpt-survivors", Some(THRESHOLD));
    f.start("first");
    f.checkpoint("first", 1);
    let note = "; cleanup: 1 process still running";
    let report = format!(
        "CONTINUE: {}{note}",
        "x".repeat(MAX_SUMMARY_BYTES - "CONTINUE: ".len() - note.len())
    );
    f.runner.inner.finish_success("first", &report).unwrap();
    let first = f.settled("first");
    assert_eq!(first.state, DelegateState::Continued);
    let summary = first.summary.unwrap();
    assert!(summary.len() <= MAX_SUMMARY_BYTES);
    assert!(summary.ends_with(note), "{summary}");
}

#[test]
fn a_refused_relaunch_blocks_and_a_failed_start_reports_itself() {
    let f = fixture("ckpt-refused", Some(THRESHOLD));
    // The task alone fits. With the checkpoint it no longer does.
    f.svc
        .create_delegate(
            StartDelegateRequest {
                prompt: "x".repeat(MAX_PROMPT_BYTES),
                ..delegate_request("huge", "parent")
            },
            Utc::now(),
        )
        .unwrap();
    f.checkpoint("huge", 1);
    let huge = f.hand_over("huge");
    assert_eq!(huge.state, DelegateState::Blocked);
    assert_eq!(
        huge.checkpoint.unwrap().terminal_reason.as_deref(),
        Some("checkpoint_relaunch_failed")
    );

    f.start("first");
    f.checkpoint("first", 1);
    f.runner.inner.set_behavior(StubBehavior::FailStart {
        message: "no binary".into(),
    });
    let first = f.hand_over("first");
    assert_eq!(first.state, DelegateState::Continued);
    let next = f.settled(&successor(&first));
    assert_eq!(next.state, DelegateState::Failed);
    assert!(next.summary.unwrap().contains("no binary"));
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn runs_outside_the_checkpoint_contract_keep_a_continue_reply_as_is() {
    let off = fixture("ckpt-off", None);
    off.start("plain");
    assert!(!off.plan("plain").env.contains_key(CHECKPOINT_DIR_ENV));
    assert_eq!(off.hand_over("plain").state, DelegateState::Completed);
    let _ = fs::remove_dir_all(&off.root);

    let f = fixture("ckpt-ineligible", Some(THRESHOLD));
    parent_thread(&f.svc, "peer_abc");
    for (id, parent, provider, model) in [
        ("sched-1", "parent", "codex", "gpt-5.3-codex"),
        ("remote", "peer_abc", "codex", "gpt-5.3-codex"),
        ("agy", "parent", "agy", "gemini-3-pro"),
    ] {
        let request = StartDelegateRequest {
            provider: provider.into(),
            model: model.into(),
            ..delegate_request(id, parent)
        };
        f.svc.create_delegate(request, Utc::now()).unwrap();
        assert!(!f.plan(id).env.contains_key(CHECKPOINT_DIR_ENV), "{id}");
        let run = f.hand_over(id);
        assert_eq!(run.state, DelegateState::Completed, "{id}");
        assert_eq!(run.checkpoint, None);
    }

    // A tracked child that crossed the threshold but finished its task just finishes.
    f.start("done");
    f.checkpoint("done", 1);
    f.runner
        .inner
        .finish_success("done", "Finished. CONTINUE is not needed.")
        .unwrap();
    assert_eq!(f.settled("done").state, DelegateState::Completed);
    assert_eq!(f.started(), 4);
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn a_requested_cancel_wins_over_the_relaunch() {
    let f = fixture("ckpt-cancel", Some(THRESHOLD));
    f.start("first");
    f.checkpoint("first", 1);
    ThreadStore::open(&f.root)
        .unwrap()
        .request_delegate_cancel("first", "operator stop", Utc::now())
        .unwrap();
    let run = f.hand_over("first");
    assert_eq!(run.state, DelegateState::Cancelled);
    assert_eq!(run.summary.as_deref(), Some("operator stop"));
    assert_eq!(f.started(), 1);
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn a_restart_ends_a_handover_that_never_started_but_not_one_a_peer_still_owns() {
    let f = fixture("ckpt-restart", Some(THRESHOLD));
    f.start("first");
    let store = ThreadStore::open(&f.root).unwrap();
    let view = fw_contract::work::DelegateCheckpoint {
        relaunched_as: Some("never-started".into()),
        checkpoint_sequence: Some(1),
        ..Default::default()
    };
    store
        .transition_with_checkpoint(
            "first",
            DelegateState::Continued,
            Some("CONTINUE: handed over\n\nhalf done".into()),
            Some(view),
            Utc::now(),
        )
        .unwrap();
    let owner = crate::storage::lock(&store.delegate_live_path("first").unwrap())
        .unwrap()
        .unwrap();
    let restarted = SessionService::without_runner(store.clone());
    assert!(store.delivery_pending("first").unwrap());
    assert_eq!(
        store.get_delegate("first").unwrap().state,
        DelegateState::Continued
    );

    drop(owner);
    restarted.recover_completions().unwrap();
    let run = f.settled("first");
    assert_eq!(run.state, DelegateState::Blocked);
    assert!(run.summary.unwrap().ends_with("half done"));
    let view = run.checkpoint.unwrap();
    assert_eq!(view.relaunched_as, None);
    assert_eq!(
        view.terminal_reason.as_deref(),
        Some("checkpoint_relaunch_interrupted")
    );
    let _ = fs::remove_dir_all(f.root);
}

/// The daemon's exported settings, the real hook and the relaunch agree with each other.
#[test]
fn the_installed_hook_writes_the_checkpoint_the_daemon_relaunches_from() {
    let f = fixture("ckpt-hook", Some(THRESHOLD));
    f.start("first");
    let work = f.root.canonicalize().unwrap();
    fs::write(
        work.join("hooks-config.json"),
        r#"{"enabled": true, "modules": {"child_checkpoint": {"enabled": true}}}"#,
    )
    .unwrap();
    let fire = |tokens: u64| {
        let transcript = work.join("session.jsonl");
        let rows = [
            serde_json::json!({"type": "user", "sessionId": "s1",
                "message": {"role": "user", "content": "Port the parser"}}),
            serde_json::json!({"type": "assistant", "sessionId": "s1", "message": {
                "role": "assistant", "id": "m1", "model": "claude-test",
                "content": [{"type": "text", "text": "The lexer is ported"}],
                "usage": {"input_tokens": 5, "cache_creation_input_tokens": 0,
                    "cache_read_input_tokens": tokens - 5, "output_tokens": 10}}}),
        ];
        fs::write(&transcript, rows.map(|row| format!("{row}\n")).concat()).unwrap();
        let event = serde_json::json!({"hook_event_name": "PostToolUse", "session_id": "s1",
            "cwd": work, "transcript_path": transcript});
        let env = f.plan("first").env;
        fw_hooks::child_checkpoint::run_io(
            event.to_string().as_bytes(),
            None,
            Some(&work),
            &|key| env.get(key).cloned(),
        )
    };
    assert_eq!(
        fire(fw_core::child_checkpoint::YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS - 1),
        serde_json::json!({})
    );
    assert!(!f.root.join("child-checkpoints/first.json").exists());
    // Above cadence but below threshold: silently writes proactive PreemptYield (seq 1)
    // without telling the child to stop, and must NOT suppress the real threshold stop.
    assert_eq!(fire(THRESHOLD - 1), serde_json::json!({}));
    let proactive = ChildCheckpoint::load(&f.root.join("child-checkpoints"), "first").unwrap();
    assert_eq!(
        proactive.reason,
        fw_core::child_checkpoint::CheckpointReason::PreemptYield
    );
    assert_eq!(proactive.sequence, 1);
    let told = fire(THRESHOLD);
    let told = told["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(told.contains("CONTINUE"), "{told}");

    let first = f.hand_over("first");
    assert_eq!(first.state, DelegateState::Continued, "{:?}", first.summary);
    let view = first.checkpoint.as_ref().unwrap();
    assert_eq!(
        (view.checkpoint_sequence, view.checkpoint_tokens),
        (Some(2), Some(THRESHOLD))
    );
    let prompt = f.plan(&successor(&first)).stdin_prompt.unwrap();
    assert!(prompt.contains("The lexer is ported"), "{prompt}");
    // Superseded checkpoint and session pin files are pruned after handover finishes.
    assert!(!f.root.join("child-checkpoints/first.json").exists());
    assert!(!f.root.join("child-checkpoints/first.session").exists());
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn relaunch_enforces_quota_hold_hard_cap_and_unreadable_meter() {
    // 1. Provider hold in toggles.json blocks with relaunch_quota_held.
    let f = fixture("ckpt-quota-hold", Some(THRESHOLD));
    f.start("held");
    f.checkpoint("held", 1);
    let toggles = crate::toggles::ToggleStore::new(&f.root);
    let patch: crate::toggles::TogglePatch = serde_json::from_value(serde_json::json!({
        "provider_pacing": {"codex": {"mode": "hold"}}
    }))
    .unwrap();
    toggles
        .apply_patch(&patch, Utc::now().timestamp_millis())
        .unwrap();
    let held = f.hand_over("held");
    assert_eq!(held.state, DelegateState::Blocked);
    assert_eq!(held.checkpoint.unwrap().terminal_reason.as_deref(), Some("relaunch_quota_held"));
    assert_eq!(f.started(), 1);
    let _ = fs::remove_dir_all(f.root);

    // 2. Hard cap (>= 85%) in status.json blocks with relaunch_quota_held.
    let f = fixture("ckpt-quota-cap", Some(THRESHOLD));
    write_meter_status(&f.root, 86.0, 20.0, serde_json::json!({}));
    f.start("capped");
    f.checkpoint("capped", 1);
    let capped = f.hand_over("capped");
    assert_eq!(capped.state, DelegateState::Blocked);
    assert_eq!(capped.checkpoint.unwrap().terminal_reason.as_deref(), Some("relaunch_quota_held"));
    assert_eq!(f.started(), 1);
    let _ = fs::remove_dir_all(f.root);

    // 3. Unreadable / missing status.json meter fails closed with relaunch_quota_held.
    let f = fixture("ckpt-quota-unknown", Some(THRESHOLD));
    fs::remove_file(f.root.join("status.json")).unwrap();
    f.start("unknown");
    f.checkpoint("unknown", 1);
    let unknown = f.hand_over("unknown");
    assert_eq!(unknown.state, DelegateState::Blocked);
    assert_eq!(
        unknown.checkpoint.unwrap().terminal_reason.as_deref(),
        Some("relaunch_quota_held")
    );
    assert_eq!(f.started(), 1);
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn cancel_during_handover_wait_and_after_successor_creation_both_succeed() {
    // 1. Cancel `first` while it is Continued and waiting for a slot.
    let f = fixture("ckpt-cancel-wait", Some(THRESHOLD));
    f.start("first");
    f.runner.full.store(true, Ordering::SeqCst);
    f.checkpoint("first", 1);
    f.runner.inner.finish_success("first", "CONTINUE: half done").unwrap();
    assert_eq!(f.svc.get_delegate("first").unwrap().state, DelegateState::Continued);
    let next_id = successor(&f.svc.get_delegate("first").unwrap());
    // Cancelling by `next_id` before `next` exists cancels the pending handover (never 404).
    f.svc.cancel_delegate(&next_id, Some("stop handover".into()), Utc::now()).unwrap();
    let cancelled = f.settled("first");
    assert_eq!(cancelled.state, DelegateState::Cancelled);
    assert_eq!(cancelled.summary.as_deref(), Some("stop handover"));
    assert!(f.svc.get_delegate(&next_id).is_err());
    assert_eq!(f.started(), 1);
    let _ = fs::remove_dir_all(f.root);

    // 2. Cancel `first` after `next` already started forwards to `next`.
    let f = fixture("ckpt-cancel-fwd", Some(THRESHOLD));
    f.start("first");
    f.checkpoint("first", 1);
    let first = f.hand_over("first");
    let next_id = successor(&first);
    assert_eq!(f.svc.get_delegate(&next_id).unwrap().state, DelegateState::Working);
    let cancelled_next = f.svc.cancel_delegate("first", Some("stop chain".into()), Utc::now()).unwrap();
    assert_eq!(cancelled_next.id, next_id);
    assert_eq!(cancelled_next.state, DelegateState::Cancelled);
    assert_eq!(f.settled(&next_id).state, DelegateState::Cancelled);
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn handover_lock_prevents_split_brain_recovery_and_survivors_block_relaunch() {
    // 1. Dedicated handover lock keeps recovery from blocking an active handover.
    let f = fixture("ckpt-handover-lock", Some(THRESHOLD));
    f.start("first");
    let store = ThreadStore::open(&f.root).unwrap();
    let view = fw_contract::work::DelegateCheckpoint {
        relaunched_as: Some("pending-next".into()),
        checkpoint_sequence: Some(1),
        ..Default::default()
    };
    store
        .transition_with_checkpoint(
            "first",
            DelegateState::Continued,
            Some("CONTINUE: handed over\n\npart 1".into()),
            Some(view),
            Utc::now(),
        )
        .unwrap();
    let handover_lock = crate::storage::lock(&store.delegate_handover_path("first").unwrap())
        .unwrap()
        .unwrap();
    let restarted = SessionService::without_runner(store.clone());
    assert_eq!(store.get_delegate("first").unwrap().state, DelegateState::Continued);
    drop(handover_lock);
    restarted.recover_completions().unwrap();
    assert_eq!(f.settled("first").state, DelegateState::Blocked);
    let _ = fs::remove_dir_all(f.root);

    // 2. Structured Survivors::Some / Unknown block relaunch with `survivors_present` and keep note.
    let f = fixture("ckpt-live-survivors", Some(THRESHOLD));
    for (id, survivors, expected_note) in [
        ("alive", fw_meters::Survivors::Some(2), "; cleanup: 2 processes still running after kill"),
        ("unknown", fw_meters::Survivors::Unknown, "; cleanup: process exit could not be verified"),
    ] {
        f.start(id);
        f.checkpoint(id, 1);
        let summary = crate::subprocess_runner::with_survivor_note("CONTINUE: done part 1", survivors);
        f.runner.inner.finish_success_with_survivors(id, summary, survivors).unwrap();
        let run = f.settled(id);
        assert_eq!(run.state, DelegateState::Blocked, "{id}");
        assert_eq!(
            run.checkpoint.unwrap().terminal_reason.as_deref(),
            Some("survivors_present")
        );
        assert!(run.summary.unwrap().ends_with(expected_note), "{id}");
    }
    assert_eq!(f.started(), 2, "must not launch successor while survivors exist");
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn multi_hop_permissions_are_monotonically_non_escalating_and_refuse_sets_reason() {
    let f = fixture("ckpt-perm-mono", Some(THRESHOLD));
    // Raise parent ceiling to Auto for hop 1.
    f.svc.patch_thread("parent", crate::threads::ThreadPatch {
        permission_ceiling: Some("auto".into()), ..Default::default()
    }).unwrap();
    f.svc.create_delegate(
        StartDelegateRequest {
            permission_mode: Some(PermissionMode::Auto),
            ..delegate_request("hop1", "parent")
        },
        Utc::now(),
    ).unwrap();
    assert_eq!(f.plan("hop1").env["FW_PERMISSION_MODE"], "auto");

    // Lower parent ceiling to Supervised before hop 2 -> hop 2 is clamped to Supervised.
    f.svc.patch_thread("parent", crate::threads::ThreadPatch {
        permission_ceiling: Some("supervised".into()), ..Default::default()
    }).unwrap();
    f.checkpoint("hop1", 1);
    let hop1 = f.hand_over("hop1");
    let hop2_id = successor(&hop1);
    assert_eq!(f.plan(&hop2_id).env["FW_PERMISSION_MODE"], "supervised");

    // Raise parent ceiling back to Auto before hop 3 -> hop 3 must NOT re-escalate.
    f.svc.patch_thread("parent", crate::threads::ThreadPatch {
        permission_ceiling: Some("auto".into()), ..Default::default()
    }).unwrap();
    f.checkpoint(&hop2_id, 2);
    let hop2 = f.hand_over(&hop2_id);
    let hop3_id = successor(&hop2);
    assert_eq!(f.plan(&hop3_id).env["FW_PERMISSION_MODE"], "supervised");

    // Holding handover lock causes refuse() to persist terminal_reason = checkpoint_relaunch_failed.
    f.start("locked-refuse");
    f.checkpoint("locked-refuse", 1);
    let store = ThreadStore::open(&f.root).unwrap();
    let _held = crate::storage::lock(&store.delegate_handover_path("locked-refuse").unwrap())
        .unwrap()
        .unwrap();
    let refused = f.hand_over("locked-refuse");
    assert_eq!(refused.state, DelegateState::Blocked);
    assert_eq!(
        refused.checkpoint.unwrap().terminal_reason.as_deref(),
        Some("checkpoint_relaunch_failed")
    );
    let _ = fs::remove_dir_all(f.root);
}
