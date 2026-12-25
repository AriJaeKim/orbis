use super::*;

const GAP: Duration = Duration::from_millis(400);

fn staggered(label: &str, steps: &[Step], stagger_ms: u64) -> (SessionService, Arc<ScriptRunner>, PathBuf) {
    let mut runner = ScriptRunner::new(steps);
    runner.stagger_ms = stagger_ms;
    service(label, runner)
}

fn start(svc: &SessionService, id: &str, model: &str) -> DelegateState {
    let input = StartDelegateRequest { model: model.into(), ..delegate_request(id, "parent") };
    svc.create_delegate(input, Utc::now()).unwrap().0.state
}

#[test]
fn launches_on_one_route_are_spaced_and_other_routes_are_not() {
    let gap = u64::try_from(GAP.as_millis()).unwrap();
    let (svc, runner, _) = staggered("prefix-gap", &[Step::Reply("ok"); 4], gap);
    let called = Instant::now();
    assert_ne!(start(&svc, "a", "gpt-5.3-codex"), DelegateState::Starting);
    assert_eq!(start(&svc, "b", "gpt-5.3-codex"), DelegateState::Starting);
    assert_eq!(start(&svc, "c", "gpt-5.3-codex"), DelegateState::Starting);
    assert_ne!(start(&svc, "other", "gpt-6-sol"), DelegateState::Starting);
    assert!(called.elapsed() < GAP * 2, "the caller never waits for the gate");
    for id in ["a", "b", "c", "other"] {
        assert_eq!(ended(&svc, id).state, DelegateState::Completed, "{id}");
    }
    let at = |id| runner.started_at(id).unwrap();
    // The gate counts from the claim, which is slightly before the recorded launch.
    let slack = Duration::from_millis(100);
    assert!(at("b") - at("a") >= GAP - slack);
    assert!(at("c") - at("a") >= GAP * 2 - slack);
    assert!(at("other") < at("c"));
}

#[test]
fn the_gate_is_off_by_default_and_the_saved_setting_wins() {
    let (svc, _, _) = staggered("prefix-off", &[Step::Reply("ok"); 2], 0);
    for id in ["a", "b"] {
        // A short run may already have completed.
        assert_ne!(start(&svc, id, "gpt-5.3-codex"), DelegateState::Starting);
    }

    let (svc, _, root) = staggered("prefix-saved", &[Step::Reply("ok"); 2], 30_000);
    let state_dir = ThreadStore::open(&root).unwrap().state_dir().to_path_buf();
    let toggles = crate::toggles::ToggleStore::new(&state_dir);
    let patch: crate::toggles::TogglePatch = serde_json::from_value(serde_json::json!({"engine_settings": {
        "disk_free_gb": null, "tailscale_enabled": false, "tailscale_hosts": "",
        "phone_https_bridge": false, "parallel_streams": null,
        "slot_refill": {"enabled": false, "min_active_streams": 4},
        "limits": {"max_concurrent_agents": null, "max_open_prs": null, "max_backlog_items": null},
        "prefix_stagger_ms": 0,
    }})).unwrap();
    toggles.apply_patch(&patch, 0).unwrap();
    for id in ["a", "b"] {
        // A short run may already have completed.
        assert_ne!(start(&svc, id, "gpt-5.3-codex"), DelegateState::Starting);
    }
}

#[test]
fn a_hand_edited_setting_can_not_exceed_the_limit() {
    let limit = Duration::from_millis(crate::runner::MAX_PREFIX_STAGGER_MS);
    let (svc, runner, root) = staggered("prefix-limit", &[], 3_600_000);
    assert_eq!(svc.prefix_stagger(runner.as_ref()), limit);
    let state_dir = ThreadStore::open(&root).unwrap().state_dir().to_path_buf();
    let toggles = crate::toggles::ToggleStore::new(&state_dir);
    let patch: crate::toggles::TogglePatch = serde_json::from_value(serde_json::json!({"engine_settings": {
        "disk_free_gb": null, "tailscale_enabled": false, "tailscale_hosts": "",
        "phone_https_bridge": false, "parallel_streams": null,
        "slot_refill": {"enabled": false, "min_active_streams": 4},
        "limits": {"max_concurrent_agents": null, "max_open_prs": null, "max_backlog_items": null},
        "prefix_stagger_ms": 5_000,
    }})).unwrap();
    toggles.apply_patch(&patch, 0).unwrap();
    assert_eq!(svc.prefix_stagger(runner.as_ref()), Duration::from_secs(5));
    let path = state_dir.join("toggles.json");
    let text = fs::read_to_string(&path).unwrap();
    let edited = text.replace("\"prefix_stagger_ms\": 5000", "\"prefix_stagger_ms\": 3600000");
    assert_ne!(edited, text);
    fs::write(&path, edited).unwrap();
    assert_eq!(svc.prefix_stagger(runner.as_ref()), limit);
}

#[test]
fn a_waiting_launch_can_be_cancelled_and_frees_its_slot() {
    let (svc, runner, _) = staggered("prefix-cancel", &[Step::Reply("ok"); 2], 30_000);
    start(&svc, "a", "gpt-5.3-codex");
    assert_eq!(ended(&svc, "a").state, DelegateState::Completed);
    assert_eq!(start(&svc, "b", "gpt-5.3-codex"), DelegateState::Starting);
    assert_eq!(runner.live.load(Ordering::SeqCst), 1, "a waiting launch keeps its slot");
    let done = svc.cancel_delegate("b", Some("enough".into()), Utc::now()).unwrap();
    assert_eq!((done.state, done.summary.as_deref()), (DelegateState::Cancelled, Some("enough")));
    wait_for("the slot is free", || runner.live.load(Ordering::SeqCst) == 0);
    assert!(runner.started_at("b").is_none());
    assert_eq!(svc.wakeup_events().iter().filter(|event| event.run_id == "b").count(), 1);
}
