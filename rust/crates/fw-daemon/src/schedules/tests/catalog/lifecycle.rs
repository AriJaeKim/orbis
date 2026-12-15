use super::*;
use crate::modular_choices::{
    CALIBRATION_GUARDRAIL, CALIBRATION_ID, LOOP_CATALOG, LoopCategory, LoopToggleRequest,
    ModularChoicesStore, POLYMATH_GUARDRAIL, POLYMATH_ID, WORKTREE_CLEANUP_ID, WORKTREE_GUARDRAIL,
};
use crate::oss_harvest::{OSS_HARVEST_GUARDRAIL, OSS_HARVEST_ID, OSS_HARVEST_MAX_DISPATCH_BYTES};

const CURATED_COUNT: usize = 16;
const START: i64 = OUTCOME_TEST_START_MS;
const DUE: i64 = START + OUTCOME_TEST_INTERVAL_MS;
const NEXT: i64 = DUE + OUTCOME_TEST_INTERVAL_MS;

fn check_guardrails(id: &str, run: &DueScheduleRun) {
    assert!(run.prompt.contains(BUILTIN_LOOP_PROMPT_GUARDRAIL));
    assert_eq!(run.execution_mode, ExecutionMode::Direct);
    match id {
        OSS_HARVEST_ID => {
            assert!(run.prompt.contains(OSS_HARVEST_GUARDRAIL));
            assert!(run.prompt.len() <= OSS_HARVEST_MAX_DISPATCH_BYTES);
        }
        POLYMATH_ID => {
            assert!(run.prompt.contains(POLYMATH_GUARDRAIL));
            assert!(run.prompt.contains("- music | Music | music:"));
            assert!(run.prompt.len() <= crate::packs::POLYMATH_MAX_PROMPT_BYTES);
        }
        WORKTREE_CLEANUP_ID => assert!(run.prompt.contains(WORKTREE_GUARDRAIL)),
        CALIBRATION_ID => {
            assert_eq!(run.category, ScheduleCategory::ModelCalibration);
            assert!(run.prompt.contains(CALIBRATION_GUARDRAIL));
        }
        _ => {}
    }
}

#[test]
fn every_template_round_trips_edits_dispatch_disable_reset_and_one_shot() {
    assert_eq!(LOOP_CATALOG.len(), CURATED_COUNT);
    let dir = crate::storage::tests::temp_root("catalog-lifecycle");
    let choices = ModularChoicesStore::new(&dir);
    let capture = Arc::new(CaptureRunsDispatcher::default());
    let take = || {
        let mut runs = capture.runs.lock().unwrap();
        assert_eq!(runs.len(), 1);
        runs.pop().unwrap()
    };
    for spec in LOOP_CATALOG {
        let id = spec.id;
        let original = choices
            .resolved_catalog(None)
            .unwrap()
            .loops
            .into_iter()
            .find(|item| item.id == id)
            .unwrap();
        assert!(!original.opted_in && !original.effective_active);
        assert!(!original.prompt.is_empty());
        assert_ne!(original.prompt, original.description);
        assert_eq!(original.prompt, spec.default_prompt);
        let edit = LoopToggleRequest {
            id: id.into(),
            name: Some(format!("My {}", spec.name)),
            prompt: Some(format!("Check local evidence for {id}")),
            provider: Some(Some("claude".into())),
            enabled: Some(true),
            cadence: Some(Some(format!("{OUTCOME_TEST_INTERVAL_SECS}s"))),
            compute: None,
            actions_mode: Some(ActionsMode::Review),
            category: Some(match spec.category {
                LoopCategory::Improvement => LoopCategory::Autopilot,
                LoopCategory::Autopilot => LoopCategory::Improvement,
            }),
        };
        let (edited, _) = choices.toggle_loop(&edit, START).unwrap();
        assert!(edited.opted_in && edited.has_override);
        assert_eq!(edited.default_prompt, original.prompt);
        let reopened = ModularChoicesStore::new(&dir);
        assert!(
            reopened
                .resolved_catalog(None)
                .unwrap()
                .loops
                .contains(&edited)
        );
        let service = ScheduleService::new(ScheduleStore::in_memory(), Box::new(capture.clone()))
            .with_modular_choices(reopened);
        assert_eq!(service.tick(START).succeeded, 0);
        assert_eq!(service.tick(DUE).succeeded, 1, "{id}");
        let scheduled = take();
        assert_eq!(scheduled.schedule_id, format!("loop:{id}"));
        assert_eq!(scheduled.name, edited.name);
        assert!(scheduled.prompt.contains(edit.prompt.as_deref().unwrap()));
        assert_eq!(scheduled.provider.as_deref(), Some("claude"));
        assert_eq!(scheduled.routing.actions_mode, ActionsMode::Review);
        check_guardrails(id, &scheduled);

        let token = service.run_catalog_loop_now(id, DUE).unwrap();
        assert_ne!(token, scheduled.occurrence_id);
        assert_eq!(service.tick(DUE).succeeded, 1);
        let manual = take();
        assert_eq!(manual.occurrence_id, token);
        assert_eq!(manual.prompt, scheduled.prompt);
        assert_eq!(manual.provider, scheduled.provider);
        assert_eq!(manual.routing, scheduled.routing);
        assert_eq!(manual.category, scheduled.category);

        let disable = LoopToggleRequest {
            id: id.into(),
            enabled: Some(false),
            ..Default::default()
        };
        choices.toggle_loop(&disable, DUE).unwrap();
        assert_eq!(service.tick(NEXT).succeeded, 0);
        let fresh = ModularChoicesStore::new(&dir);
        let disabled = fresh
            .resolved_catalog(None)
            .unwrap()
            .loops
            .into_iter()
            .find(|item| item.id == id)
            .unwrap();
        assert!(!disabled.enabled && !disabled.opted_in);
        assert_eq!(disabled.prompt, edited.prompt);
        let (reset, _) = fresh.reset_loop(id, NEXT).unwrap();
        assert_eq!(reset, original);
        assert!(
            !choices
                .load_loops_config()
                .unwrap()
                .overrides
                .contains_key(id)
        );
        service.run_catalog_loop_now(id, NEXT).unwrap();
        assert_eq!(service.tick(NEXT).succeeded, 1);
        let default_run = take();
        assert!(default_run.prompt.contains(spec.default_prompt), "{id}");
        assert_eq!(default_run.provider, None);
        check_guardrails(id, &default_run);
        assert!(service.store().list().unwrap().is_empty());
        assert_eq!(service.tick(NEXT + OUTCOME_TEST_INTERVAL_MS).succeeded, 0);
        assert!(choices.load_loops_config().unwrap().overrides.is_empty());
    }
}

#[test]
fn catalog_retry_needs_fresh_explicit_enrollment_even_for_default_on() {
    const ID: &str = "dispatch_queue_tick";
    let dir = crate::storage::tests::temp_root("catalog-retry");
    let choices = ModularChoicesStore::new(&dir);
    let capture = Arc::new(CaptureRunsDispatcher::default());
    let service = ScheduleService::new(ScheduleStore::in_memory(), Box::new(capture.clone()))
        .with_modular_choices(choices.clone());
    let toggle = |enabled| {
        choices
            .toggle_loop(
                &LoopToggleRequest {
                    id: ID.into(),
                    enabled: Some(enabled),
                    ..Default::default()
                },
                START,
            )
            .unwrap();
    };
    for revoke in ["disabled", "reset", "enrolled", "corrupt"] {
        toggle(true);
        service.run_catalog_loop_now(ID, START).unwrap();
        assert_eq!(service.tick(START).succeeded, 1);
        let run = capture.runs.lock().unwrap().pop().unwrap();
        assert!(service.schedule_transient_retry(&run, "cli_failed: exit 101", START));
        match revoke {
            "disabled" => toggle(false),
            "reset" => {
                choices.reset_loop(ID, START).unwrap();
            }
            "corrupt" => fs::write(choices.loops_config_path(), b"{").unwrap(),
            _ => {}
        }
        let result = service.tick(START + TRANSIENT_RETRY_BACKOFF_MS);
        assert_eq!(
            result.succeeded,
            usize::from(revoke == "enrolled"),
            "{revoke}"
        );
        assert_eq!(result.loops_error.is_some(), revoke == "corrupt");
        assert_eq!(service.pending_runs(), 0);
        assert!(service.lock_retries().attempted.is_empty());
        capture.take_ids();
    }
}

#[test]
fn custom_loop_categories_survive_native_create_patch_and_reopen() {
    let dir = crate::storage::tests::temp_root("custom-loop-origin");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&path).unwrap();
    let request = |category: &str| {
        serde_json::from_value::<CreateScheduleRequest>(serde_json::json!({
            "name": "My loop", "prompt": "Inspect local results", "category": category,
            "cadence": {"kind":"interval", "interval_secs":MIN_INTERVAL_SECS}
        }))
    };
    assert!(request("custom_loop_unknown").is_err());
    let id = store
        .create(request("custom_loop_improvement").unwrap(), START)
        .unwrap()
        .id;
    assert_eq!(
        store.get(&id).unwrap().unwrap().category,
        ScheduleCategory::CustomLoopImprovement
    );
    let patch =
        serde_json::from_value(serde_json::json!({"category":"custom_loop_autopilot"})).unwrap();
    store.update(&id, patch, DUE).unwrap();
    drop(store);
    let restored = ScheduleStore::open(path)
        .unwrap()
        .list()
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(restored.id, id);
    assert_eq!(restored.category, ScheduleCategory::CustomLoopAutopilot);
    assert_eq!(
        serde_json::to_value(restored.to_compact()).unwrap()["category"],
        "custom_loop_autopilot"
    );
}

#[test]
fn catalog_requests_share_caps_and_wait_for_memory_and_quota() {
    use crate::schedules::quota::{MILLIS_PER_SECOND, MIN_QUOTA_RECOVERY_DELAY_SECS};
    const RESET: i64 = START + OUTCOME_TEST_INTERVAL_MS;
    const RECOVER: i64 = RESET + MIN_QUOTA_RECOVERY_DELAY_SECS * MILLIS_PER_SECOND;
    const ID: &str = "ui_design_guide";
    struct Held;
    impl ScheduleDispatcher for Held {
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            assert_eq!(run.provider.as_deref(), Some("claude"));
            Ok("ok".into())
        }
        fn quota_windows(&self, _: i64) -> ScheduleQuotaWindows {
            ScheduleQuotaWindows {
                reset_by_provider_ms: BTreeMap::from([("claude".into(), RESET)]),
                ..Default::default()
            }
        }
    }

    let choices = ModularChoicesStore::new(crate::storage::tests::temp_root("catalog-limits"));
    choices
        .toggle_loop(
            &LoopToggleRequest {
                id: ID.into(),
                provider: Some(Some("claude".into())),
                cadence: Some(Some(format!("{OUTCOME_TEST_INTERVAL_SECS}s"))),
                ..Default::default()
            },
            START,
        )
        .unwrap();
    let ram = Arc::new(Mutex::new(MAX_MAX_RAM_PERCENT));
    let probe = ram.clone();
    let service = ScheduleService::new(ScheduleStore::in_memory(), Box::new(Held))
        .with_modular_choices(choices)
        .with_resource_limits(ScheduleResourceLimits::daemon_default())
        .with_ram_probe(Arc::new(move || Some(*probe.lock().unwrap())));
    let first = service.run_catalog_loop_now(ID, START).unwrap();
    let second = service.run_catalog_loop_now(ID, START).unwrap();
    assert_ne!(first, second);
    assert_eq!(service.tick(START).deferred_ram, 2);
    *ram.lock().unwrap() = MIN_MAX_RAM_PERCENT;
    assert_eq!(service.tick(START).succeeded, 0);
    assert_eq!(service.tick(RESET).succeeded, 0);
    assert_eq!(service.pending_runs(), 2);
    assert_eq!(
        service.tick(RECOVER).succeeded,
        DEFAULT_MAX_DISPATCHES_PER_TICK
    );
    assert_eq!(service.pending_runs(), 1);
    assert_eq!(service.tick(RECOVER).succeeded, 1);
    assert_eq!(service.pending_runs(), 0);
}

#[test]
fn one_shots_do_not_advance_cadence_or_exceed_the_combined_catalog_budget() {
    let choices = ModularChoicesStore::new(crate::storage::tests::temp_root("catalog-budget"));
    let dispatcher = Arc::new(CaptureRunsDispatcher::default());
    let service = ScheduleService::new(ScheduleStore::in_memory(), Box::new(dispatcher.clone()))
        .with_modular_choices(choices.clone());
    let id = "rag_quality";
    choices
        .toggle_loop(
            &LoopToggleRequest {
                id: id.into(),
                enabled: Some(true),
                cadence: Some(Some(format!("{OUTCOME_TEST_INTERVAL_SECS}s"))),
                ..Default::default()
            },
            START,
        )
        .unwrap();
    service.tick(START);
    for _ in 0..MAX_BUILTIN_LOOPS_PER_TICK {
        service.run_catalog_loop_now(id, DUE).unwrap();
    }
    assert_eq!(service.tick(DUE).succeeded, MAX_BUILTIN_LOOPS_PER_TICK);
    assert_eq!(service.tick(DUE).succeeded, 1);
    assert_eq!(service.tick(DUE).succeeded, 0);
    assert_eq!(service.tick(NEXT).succeeded, 1);
    let runs = dispatcher.runs.lock().unwrap();
    let tokens: std::collections::BTreeSet<_> = runs.iter().map(|run| &run.occurrence_id).collect();
    assert_eq!(tokens.len(), runs.len());
}
