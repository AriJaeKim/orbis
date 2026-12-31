use super::*;
use crate::{
    runner::StubAgentRunner,
    schedules::{DueScheduleRun, ExecutionMode, ScheduleCategory, ScheduleDispatcher, ScheduleRouting},
    threads::ThreadStore,
    web_host_routes::{PromptExecutorScheduleDispatcher, WebHostConfig, tests::StubPromptExecutor},
};
use fw_core::policy_eval::compute::ComputeContext;

/// The model a Console schedule pinned to Claude launches with, at `pct` Claude use and with
/// the ladder on. `None` leaves the choice to the CLI.
fn console_model(pct: f64, compute: Option<ComputeContext>) -> Option<String> {
    let dir = crate::storage::tests::TempDir::new("sched-console-ladder");
    let no_policy = dir.path().join("no-policy.json");
    let toggles = ToggleStore::new(dir.path());
    let patch = json!({"providers": {"claude": {"step_down_enabled": true}}});
    toggles.apply_patch(&serde_json::from_value(patch).unwrap(), 1).unwrap();
    let store = ThreadStore::open(dir.path()).unwrap();
    let feed = store.ensure_project_thread("ladder", Some("Ladder")).unwrap();
    let mut svc = SessionService::new(store, Arc::new(StubAgentRunner::default()));
    svc.managed_policy_path = no_policy.clone();
    let svc = Arc::new(svc);
    let exec = Arc::new(StubPromptExecutor::new("done"));
    let mut web = WebHostConfig::new()
        .with_managed_policy_path(no_policy)
        .with_prompt_threads(svc.thread_store())
        .with_prompt_executor(exec.clone())
        .for_schedule();
    web.task_routing_toggles = Some(toggles.clone());
    let now = Utc::now();
    let reset = (now + chrono::Duration::hours(4)).to_rfc3339();
    let status = json!({
        "ok": true, "stale": false, "snapshot_at": now.to_rfc3339(), "ram_used_pct": 40.0,
        "provider_pacing_modes": {"claude": "normal"},
        "meters": {"claude": {
            "ok": true, "as_of": now.to_rfc3339(),
            "five_hour": {"pct": pct, "resets_at": reset},
            "weekly": {"pct": pct, "window_min": 10080, "resets_at": reset}
        }}
    });
    let providers = json!({
        "claude": {"enabled": true, "available": true, "installed": true, "authenticated": true}
    });
    let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
        .with_schedule_test_memory()
        .with_toggle_store(toggles.clone())
        .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), providers.clone()))));
    let _ = dispatcher.routes.set(ScheduleRoutes {
        balancer: None,
        telemetry: None,
        sessions: Arc::clone(&svc),
        web,
        policy: Some(AutoPolicyStore::new(dir.path())),
        live: None,
        eval: None,
        toggles: Some(toggles),
        slots: Arc::new(AtomicUsize::new(0)),
        completions: Arc::new(Completions::default()),
    });
    dispatcher
        .dispatch(&DueScheduleRun {
            schedule_id: "sched-ladder".into(),
            name: "Ladder".into(),
            occurrence_id: "occ-ladder-1".into(),
            run_number: 1,
            scheduled_for_ms: now.timestamp_millis(),
            prompt: "Rename a field".into(),
            provider: Some("claude".into()),
            model: None,
            reasoning_effort: None,
            category: ScheduleCategory::Custom,
            execution_mode: ExecutionMode::Console,
            target_thread_id: Some(feed.id),
            legacy_target: false,
            use_schedule_provider: true,
            compute,
            core_id: None,
            routing: ScheduleRouting::default(),
        })
        .unwrap();
    let mut calls = exec.recorded.lock().unwrap();
    assert_eq!(calls.len(), 1);
    calls.pop().unwrap().model
}

/// Admission runs twice on this path. The second one must see the schedule's risk too.
#[test]
fn step_down_keeps_the_model_of_a_risky_console_pin() {
    let light = Some("claude-haiku-5-5".to_owned());
    let steady = console_model(50.0, None);
    assert_ne!(steady, light);
    // Ordinary work does move to the lighter model in this band.
    assert_eq!(console_model(83.0, None), light);
    assert_eq!(console_model(83.0, Some(ComputeContext::default())), light);
    let high_risk = ComputeContext { high_risk: true, ..Default::default() };
    assert_eq!(console_model(83.0, Some(high_risk)), steady);
    let blind_review = ComputeContext {
        blind_review: true,
        author_provider: Some(crate::dispatch_eval::ProviderKind::Codex),
        ..Default::default()
    };
    assert_eq!(console_model(83.0, Some(blind_review)), steady);
}
