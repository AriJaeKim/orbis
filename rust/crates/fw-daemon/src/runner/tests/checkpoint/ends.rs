//! How a chain ends: what stays on disk, what the records name and which reason is given.
use super::*;
use crate::http::delegate_guards::{LaunchGateDenial, admit_delegate_launch};
use crate::resource_telemetry::ResourceTelemetry;
use crate::threads::DelegateRun;

/// The stopped run still names a checkpoint, in the API and to the parent, that loads.
fn assert_resumable(f: &Fixture, id: &str, reason: &str) -> PathBuf {
    let run = f.settled(id);
    assert_eq!(run.state, DelegateState::Blocked, "{:?}", run.summary);
    let view = run.checkpoint.unwrap();
    assert_eq!(view.terminal_reason.as_deref(), Some(reason));
    let path = PathBuf::from(view.latest_checkpoint_path.unwrap());
    let loaded = ChildCheckpoint::load(path.parent().unwrap(), id).unwrap();
    assert_eq!(Some(loaded.sequence), view.checkpoint_sequence);
    let page = f.svc.wake_inbox().poll(Some("parent"), 0, 100);
    let told = page.events.iter().find(|e| e.payload["run_id"] == id);
    assert_eq!(
        told.unwrap().payload["checkpoint"]["latest_checkpoint_path"].as_str(),
        path.to_str()
    );
    path
}

fn names_no_file(run: &DelegateRun, id: &str) {
    let text = serde_json::to_string(run).unwrap();
    assert!(!text.contains(&format!("{id}.json")), "{text}");
    assert!(!text.contains("child-checkpoints"), "{text}");
    assert_eq!(run.checkpoint.as_ref().unwrap().latest_checkpoint_path, None);
}

#[test]
fn a_chain_that_stops_early_keeps_the_checkpoint_it_points_to() {
    let f = fixture("ckpt-keep-cap", Some(THRESHOLD));
    f.start("first");
    let mut id = "first".to_owned();
    for sequence in 1..=MAX_CHILD_CHECKPOINT_RELAUNCHES {
        f.checkpoint(&id, sequence);
        id = successor(&f.hand_over(&id));
    }
    f.checkpoint(&id, MAX_CHILD_CHECKPOINT_RELAUNCHES + 1);
    f.hand_over(&id);
    assert_resumable(&f, &id, "checkpoint_relaunch_cap_reached");
    let _ = fs::remove_dir_all(f.root);

    let f = fixture("ckpt-keep-quota", Some(THRESHOLD));
    f.start("held");
    f.checkpoint("held", 1);
    fs::remove_file(f.root.join("status.json")).unwrap();
    f.hand_over("held");
    assert_resumable(&f, "held", "relaunch_quota_held");
    let _ = fs::remove_dir_all(f.root);

    // The daemon goes away while the handover waits for a slot.
    let f = fixture("ckpt-keep-interrupted", Some(THRESHOLD));
    f.start("cut");
    f.checkpoint("cut", 1);
    f.runner.full.store(true, Ordering::SeqCst);
    f.runner.inner.finish_success("cut", "CONTINUE").unwrap();
    let Fixture { root, runner, svc } = f;
    drop(svc);
    let svc = SessionService::new(ThreadStore::open(&root).unwrap(), runner.clone()).into_shared();
    let f = Fixture { root, runner, svc };
    f.settled("cut");
    f.svc.recover_completions().unwrap();
    let run = f.svc.get_delegate("cut").unwrap();
    let view = run.checkpoint.unwrap();
    assert_eq!(view.terminal_reason.as_deref(), Some("checkpoint_relaunch_interrupted"));
    let path = PathBuf::from(view.latest_checkpoint_path.unwrap());
    ChildCheckpoint::load(path.parent().unwrap(), "cut").unwrap();
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn nothing_names_the_checkpoint_of_a_finished_handover() {
    let f = fixture("ckpt-no-dangling", Some(THRESHOLD));
    f.start("first");
    let path = f.checkpoint("first", 1);
    let outcome = ChildCheckpoint::load(path.parent().unwrap(), "first").unwrap().outcome(&path);
    let report = format!(
        "CONTINUE\n{}\nTests are green, see {}",
        serde_json::to_string(&outcome).unwrap(),
        path.display()
    );
    f.runner.inner.finish_success("first", &report).unwrap();
    let first = f.settled("first");
    assert_eq!(first.state, DelegateState::Continued);
    assert!(!path.exists());
    names_no_file(&f.svc.get_delegate("first").unwrap(), "first");
    assert!(first.summary.as_deref().unwrap().contains("Tests are green"));
    let next = successor(&first);
    names_no_file(&f.svc.get_delegate(&next).unwrap(), "first");

    let page = f.svc.wake_inbox().poll(Some("parent"), 0, 10);
    let heard = [
        serde_json::to_string(&page.events[0].payload).unwrap(),
        delegate_messages(&f.svc, "parent")[0].content.clone(),
        f.plan(&next).stdin_prompt.unwrap(),
    ];
    for text in heard {
        assert!(!text.contains("first.json"), "{text}");
        assert!(!text.contains("child-checkpoints"), "{text}");
    }

    // A child that finishes its task leaves no checkpoint behind either.
    let path = f.checkpoint(&next, 2);
    f.runner.inner.finish_success(&next, "All done").unwrap();
    assert_eq!(f.settled(&next).checkpoint.unwrap().latest_checkpoint_path, None);
    assert!(!path.exists());
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn only_the_newest_stopped_chains_keep_a_checkpoint() {
    let f = fixture("ckpt-retention", Some(THRESHOLD));
    let ids = ["a1", "a2", "a3", "a4", "a5"];
    for id in ids {
        f.start(id);
        f.checkpoint(id, 1);
        let survivors = fw_meters::Survivors::Some(1);
        f.runner.inner.finish_success_with_survivors(id, "CONTINUE", survivors).unwrap();
        assert_resumable(&f, id, "survivors_present");
        std::thread::sleep(Duration::from_millis(20));
    }
    for (index, id) in ids.into_iter().enumerate() {
        let view = f.svc.get_delegate(id).unwrap().checkpoint.unwrap();
        assert_eq!(view.terminal_reason.as_deref(), Some("survivors_present"));
        let file = f.root.join(format!("child-checkpoints/{id}.json"));
        assert_eq!(file.exists(), index >= 2, "{id}");
        assert_eq!(view.latest_checkpoint_path.is_some(), index >= 2, "{id}");
    }
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn a_panicking_relaunch_ends_the_handover() {
    // Before the fresh run exists, the finished one is blocked.
    let f = fixture("ckpt-panic", Some(THRESHOLD));
    f.start("first");
    f.checkpoint("first", 1);
    f.runner.panic_on_reserve.store(true, Ordering::SeqCst);
    let first = f.hand_over("first");
    assert!(first.summary.unwrap().contains("panicked"));
    assert_resumable(&f, "first", "checkpoint_relaunch_failed");
    assert_eq!(f.svc.tracked_launches(), 0);
    f.runner.panic_on_reserve.store(false, Ordering::SeqCst);
    f.svc.recover_completions().unwrap();
    assert_eq!(delegate_messages(&f.svc, "parent").len(), 1);

    // Once it exists, it fails for itself.
    f.start("second");
    f.checkpoint("second", 1);
    f.runner.panic_on_start.store(true, Ordering::SeqCst);
    let second = f.hand_over("second");
    assert_eq!(second.state, DelegateState::Continued);
    let next = f.settled(&successor(&second));
    assert_eq!(next.state, DelegateState::Failed);
    assert_eq!(f.svc.tracked_launches(), 0);
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn a_missing_parent_ceiling_is_a_refusal_not_an_interruption() {
    let f = fixture("ckpt-no-ceiling", Some(THRESHOLD));
    f.start("first");
    f.checkpoint("first", 1);
    fs::remove_file(f.root.join("sessions/permission-ceilings/parent.json")).unwrap();
    let first = f.hand_over("first");
    assert!(first.summary.unwrap().contains("parent_ceiling_uninitialized"));
    assert_resumable(&f, "first", "checkpoint_relaunch_failed");
    assert_eq!(f.started(), 1);
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn a_saturated_host_holds_a_relaunch_like_any_other_launch() {
    use crate::execution_journal::{Admission, Ticket, worker};
    let f = fixture("ckpt-telemetry", Some(THRESHOLD));
    let now = Utc::now();
    let toggles = crate::toggles::ToggleStore::new(&f.root);
    let patch = serde_json::from_value(serde_json::json!({
        "provider_pacing": {"codex": {"mode": "never_hold_auto"}},
        "engine_settings": {
            "disk_free_gb": 50, "tailscale_enabled": false, "tailscale_hosts": "",
            "phone_https_bridge": false, "parallel_streams": null,
            "slot_refill": {"enabled": false, "min_active_streams": 1, "max_ram_pct": 90},
            "limits": {"max_concurrent_agents": 4, "max_open_prs": null, "max_backlog_items": null}
        }
    }));
    toggles.apply_patch(&patch.unwrap(), now.timestamp_millis()).unwrap();
    let status = serde_json::json!({"meters": {"codex": {
        "as_of": now.to_rfc3339(), "ok": true, "stale": false,
        "five_hour": {"pct": 15.0, "window_min": 300},
        "weekly": {"pct": 20.0, "window_min": 10_080,
            "resets_at": (now + chrono::Duration::days(1)).to_rfc3339()}
    }}});
    fs::write(f.root.join("status.json"), status.to_string()).unwrap();
    // One other worker is active, so a host that may only run one stream has no room.
    let Admission::New(ticket) =
        Ticket::begin_submitted(&f.root, worker::SCOPE, "busy", &"request", "run-1", None).unwrap()
    else {
        panic!("expected a new ticket");
    };
    let assignment = worker::Assignment {
        provider: crate::dispatch_eval::ProviderKind::Codex,
        model: "gpt-5.3-codex".into(),
        task_kind: crate::dispatch_eval::TaskKind::Implementation,
        worktree: false,
        probe: false,
        worker_id: None,
        outcome: None,
        projected: false,
    };
    assert!(ticket.assign(assignment).unwrap());

    let telemetry = Arc::new(ResourceTelemetry::with_host_sample_for_test(40.0, 10.0));
    let providers = serde_json::Value::Null;
    f.svc.set_relaunch_context(providers.clone(), None, Some(telemetry.clone()));
    f.start("calm");
    f.checkpoint("calm", 1);
    let calm = f.hand_over("calm");
    assert_eq!(calm.state, DelegateState::Continued, "{:?}", calm.summary);

    telemetry.set_host_sample_for_test(86.0, 10.0);
    let live = crate::runtime::load_live_status(&f.root).unwrap();
    let denial = admit_delegate_launch(
        Some(&toggles), &f.svc, None, Some(&telemetry), &live, &providers, "codex", "codex",
        false, true, Utc::now(),
    );
    assert!(matches!(denial, Err(LaunchGateDenial::EngineLimitReached)));
    let next = successor(&calm);
    f.checkpoint(&next, 2);
    f.hand_over(&next);
    assert_resumable(&f, &next, "checkpoint_relaunch_at_capacity");
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn a_host_guard_holds_a_relaunch() {
    let f = fixture("ckpt-host-guard", Some(THRESHOLD));
    let now = Utc::now();
    let patch = serde_json::from_value(serde_json::json!({"engine_settings": {
        "disk_free_gb": 50, "tailscale_enabled": false, "tailscale_hosts": "",
        "phone_https_bridge": false, "parallel_streams": null, "limits": {},
        "slot_refill": {"enabled": false, "min_active_streams": 1,
            "host_guards": [{"host": "local", "max_cpu_pct": 70}]}
    }}));
    crate::toggles::ToggleStore::new(&f.root)
        .apply_patch(&patch.unwrap(), now.timestamp_millis())
        .unwrap();
    let status = serde_json::json!({"meters": {"codex": {
        "as_of": now.to_rfc3339(), "ok": true, "stale": false,
        "five_hour": {"pct": 15.0, "window_min": 300},
        "weekly": {"pct": 20.0, "window_min": 10_080,
            "resets_at": (now + chrono::Duration::days(1)).to_rfc3339()}
    }}});
    fs::write(f.root.join("status.json"), status.to_string()).unwrap();
    let telemetry = Arc::new(ResourceTelemetry::with_host_sample_for_test(20.0, 69.0));
    f.svc.set_relaunch_context(serde_json::Value::Null, None, Some(telemetry.clone()));
    f.start("open");
    f.checkpoint("open", 1);
    let open = f.hand_over("open");
    assert_eq!(open.state, DelegateState::Continued, "{:?}", open.summary);

    telemetry.set_host_sample_for_test(20.0, 70.0);
    let next = successor(&open);
    f.checkpoint(&next, 2);
    let held = f.hand_over(&next);
    assert!(held.summary.unwrap().contains("cpu_guard"));
    assert_resumable(&f, &next, "checkpoint_relaunch_at_capacity");
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn a_fresh_child_launched_after_checkpoints_are_turned_off_finishes_normally() {
    let f = fixture("ckpt-turned-off", Some(THRESHOLD));
    f.start("first");
    f.checkpoint("first", 1);
    let runner = f.runner.clone();
    // Runs during the handover, before the fresh child is launched.
    f.svc
        .before_handover_write(move || runner.disabled.store(true, Ordering::SeqCst));
    let next = successor(&f.hand_over("first"));
    let deadline = Instant::now() + Duration::from_secs(20);
    while f.started() < 2 {
        assert!(Instant::now() < deadline, "no fresh child");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!f.plan(&next).env.contains_key(CHECKPOINT_DIR_ENV));
    f.runner.inner.finish_success(&next, "CONTINUE: finished").unwrap();
    assert_eq!(f.settled(&next).state, DelegateState::Completed);
    assert_eq!(f.svc.tracked_launches(), 0);
    let _ = fs::remove_dir_all(f.root);
}
