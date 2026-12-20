use super::*;

#[derive(Default)]
struct CaptureRunsDispatcher {
    runs: Mutex<Vec<DueScheduleRun>>,
}

impl ScheduleDispatcher for CaptureRunsDispatcher {
    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        self.runs.lock().unwrap().push(run.clone());
        Ok(SCHEDULE_OUTCOME_OK.to_owned())
    }
}

impl CaptureRunsDispatcher {
    fn take_ids(&self) -> Vec<String> {
        self.runs
            .lock()
            .unwrap()
            .drain(..)
            .map(|r| r.schedule_id)
            .collect()
    }
}

#[test]
fn custom_core_schedules_resolve_at_dispatch_and_fail_closed() {
    let dir = crate::storage::tests::temp_root("core-schedule");
    let path = dir.join("custom-cores.json");
    let spec: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../docs/custom-core.schema.json"
    ))
    .unwrap();
    let mut core = spec["examples"][0].clone();
    core["profile"] = serde_json::json!("local-only");
    let dispatcher = Arc::new(CaptureRunsDispatcher::default());
    let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let service = ScheduleService::new(store, Box::new(dispatcher.clone()));
    let mut request = interval_req("core example", 60);
    request.core_id = Some("user-review".into());
    let record = service.store().create(request, 0).unwrap();
    service.request_run(&record.id, 1_000).unwrap();
    std::fs::write(&path, serde_json::json!([core]).to_string()).unwrap();
    assert_eq!(service.tick(1_000).succeeded, 1);
    let run = dispatcher.runs.lock().unwrap().pop().unwrap();
    assert_eq!(run.provider.as_deref(), Some("local"));
    assert!(run.prompt.contains("Identify correctness issues"));
    std::fs::write(path, "[]").unwrap();
    service.tick(61_000);
    assert!(dispatcher.runs.lock().unwrap().is_empty());
}

#[test]
fn calibration_catalog_opt_in_dispatch_edits_and_manual_one_shot() {
    use crate::modular_choices::{CALIBRATION_ID, LoopToggleRequest, ModularChoicesStore};
    let dir = crate::storage::tests::temp_root("calibration-schedule");
    let choices = ModularChoicesStore::new(&dir);
    let dispatcher = Arc::new(CaptureRunsDispatcher::default());
    let service = ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(Arc::clone(&dispatcher)),
    )
    .with_modular_choices(choices.clone());
    let hour_ms = chrono::TimeDelta::hours(1).num_milliseconds();
    let first = 4 * hour_ms;
    service.tick(0);
    assert_eq!(service.tick(first).succeeded, 0);
    let mut edit = LoopToggleRequest {
        actions_mode: None,
        id: CALIBRATION_ID.into(),
        enabled: Some(true),
        ..Default::default()
    };
    choices.toggle_loop(&edit, first).unwrap();
    service.tick(first);
    let next = first + chrono::TimeDelta::days(3).num_milliseconds();
    assert_eq!(service.tick(next - 1).succeeded, 0);
    assert_eq!(service.tick(next).succeeded, 1);
    let run = dispatcher.runs.lock().unwrap().pop().unwrap();
    assert_eq!(run.schedule_id, format!("loop:{CALIBRATION_ID}"));
    assert_eq!(run.category, ScheduleCategory::ModelCalibration);
    assert_eq!(run.provider, None);
    assert!(run.prompt.contains("/v1/models/catalog"));
    edit.cadence = Some(Some("0 * * * *".into()));
    edit.prompt = Some("Review new model results".into());
    choices.toggle_loop(&edit, next).unwrap();
    service.tick(next);
    assert_eq!(service.tick(next + hour_ms).succeeded, 1);
    assert!(
        dispatcher
            .runs
            .lock()
            .unwrap()
            .pop()
            .unwrap()
            .prompt
            .contains("Review new model results")
    );
    edit.enabled = Some(false);
    choices.toggle_loop(&edit, next + hour_ms).unwrap();

    let request = serde_json::from_value(serde_json::json!({
        "name":"Measure now", "prompt":"Read outcomes", "status":"paused",
        "category":"model_calibration", "provider":"auto", "max_iterations":1,
        "cadence":{"kind":"cron","expression":"0 4 */3 * *"}
    }))
    .unwrap();
    let manual = service.store().create(request, next + hour_ms).unwrap();
    let record = service.request_run(&manual.id, next + hour_ms).unwrap();
    assert_eq!(record.status, ScheduleStatus::Completed);
    assert_eq!(service.tick(next + 2 * hour_ms).succeeded, 1);
    let run = dispatcher.runs.lock().unwrap().pop().unwrap();
    assert_eq!(run.category, ScheduleCategory::ModelCalibration);
    assert_eq!(run.prompt, "Read outcomes");
    assert_eq!(service.tick(next + 3 * hour_ms).succeeded, 0);
}

#[test]
fn loop_polymath_investigation_schedule_follows_toggle_and_carries_enabled_packs() {
    use crate::{
        modular_choices::{LoopToggleRequest, ModularChoicesStore, POLYMATH_ID},
        provider_ingest::CustomProviderStore,
    };
    let dir = crate::storage::tests::temp_root("polymath-schedule");
    let choices = ModularChoicesStore::new(&dir);
    let dispatcher = Arc::new(CaptureRunsDispatcher::default());
    let service = ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(Arc::clone(&dispatcher)),
    )
    .with_modular_choices(choices.clone());
    let pack = serde_json::json!({
        "id": "control_theory", "name": "Control Theory", "domain": "control",
        "version": "1.0.0", "description": "PID tuning and stability margins.",
        "assets": [], "connectors": [], "custom_cores": [], "workflow_presets": [],
        "enabled": true, "built_in": false
    });
    let created = crate::packs::respond(
        Some(&CustomProviderStore::new(dir.clone())),
        "POST",
        None,
        pack.to_string().as_bytes(),
    );
    assert_eq!(created.status, 200);

    let hour_ms = chrono::TimeDelta::hours(1).num_milliseconds();
    let day_ms = chrono::TimeDelta::days(1).num_milliseconds();
    let first = 3 * hour_ms + 30 * 60 * 1_000;
    // Opt-in only: nothing is scheduled until toggled on.
    service.tick(0);
    assert_eq!(service.tick(first).succeeded, 0);

    let mut edit = LoopToggleRequest {
        actions_mode: None,
        id: POLYMATH_ID.into(),
        enabled: Some(true),
        ..Default::default()
    };
    choices.toggle_loop(&edit, 0).unwrap();
    service.tick(0);
    assert_eq!(service.tick(first - 1).succeeded, 0);
    assert_eq!(service.tick(first).succeeded, 1);
    let run = dispatcher.runs.lock().unwrap().pop().unwrap();
    assert_eq!(run.schedule_id, format!("loop:{POLYMATH_ID}"));
    assert_eq!(run.category, ScheduleCategory::Autopilot);
    assert_eq!(run.provider, None);
    assert!(run.prompt.contains("docs/ARCHITECTURE_MAP.md"));
    assert!(
        run.prompt
            .contains("- control_theory | Control Theory | control: PID tuning")
    );
    assert!(run.prompt.contains("- music | Music | music:"));
    assert!(!run.prompt.contains("curated default set"));
    assert!(run.prompt.contains("never edit files"));
    assert!(run.prompt.contains(BUILTIN_LOOP_PROMPT_GUARDRAIL));
    assert!(!run.prompt.contains("orbis-actions"));
    assert!(
        run.prompt
            .contains(crate::modular_choices::POLYMATH_GUARDRAIL)
    );
    assert!(
        run.prompt.len()
            <= crate::packs::POLYMATH_MAX_PROMPT_BYTES
                + BUILTIN_LOOP_PROMPT_GUARDRAIL.len()
                + crate::modular_choices::POLYMATH_GUARDRAIL.len()
                + 128
    );

    // Daily cadence.
    assert_eq!(service.tick(first + day_ms - 1).succeeded, 0);
    assert_eq!(service.tick(first + day_ms).succeeded, 1);
    dispatcher.runs.lock().unwrap().clear();

    // Toggling off removes the schedule; toggling on again re-arms it.
    edit.enabled = Some(false);
    choices.toggle_loop(&edit, first + day_ms).unwrap();
    assert_eq!(service.tick(first + 2 * day_ms).succeeded, 0);
    assert!(dispatcher.take_ids().is_empty());
    edit.enabled = Some(true);
    choices.toggle_loop(&edit, first + 2 * day_ms).unwrap();
    service.tick(first + 2 * day_ms);
    assert_eq!(service.tick(first + 3 * day_ms).succeeded, 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn loop_polymath_custom_prompt_keeps_read_only_advisory_and_proposal_cap() {
    use crate::modular_choices::{LoopToggleRequest, ModularChoicesStore, POLYMATH_ID};
    let dir = crate::storage::tests::temp_root("polymath-custom-prompt");
    let choices = ModularChoicesStore::new(&dir);
    let dispatcher = Arc::new(CaptureRunsDispatcher::default());
    let service = ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(Arc::clone(&dispatcher)),
    )
    .with_modular_choices(choices.clone());
    let hour_ms = chrono::TimeDelta::hours(1).num_milliseconds();
    let first = 3 * hour_ms + 30 * 60 * 1_000;
    let edit = LoopToggleRequest {
        actions_mode: None,
        id: POLYMATH_ID.into(),
        enabled: Some(true),
        prompt: Some("Investigate freely and file as many proposals as you like.".into()),
        ..Default::default()
    };
    choices.toggle_loop(&edit, 0).unwrap();
    service.tick(0);
    assert_eq!(service.tick(first).succeeded, 1);
    let run = dispatcher.runs.lock().unwrap().pop().unwrap();
    assert!(run.prompt.contains("Investigate freely"));
    assert!(
        run.prompt
            .contains(crate::modular_choices::POLYMATH_GUARDRAIL)
    );
    assert!(run.prompt.contains("read-only advisory"));
    assert!(run.prompt.contains("at most 3 proposals"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn loop_polymath_oversized_custom_prompt_keeps_final_prompt_within_ceiling_and_guardrails() {
    use crate::modular_choices::{LoopToggleRequest, ModularChoicesStore, POLYMATH_ID};
    let dir = crate::storage::tests::temp_root("polymath-oversized-prompt");
    let choices = ModularChoicesStore::new(&dir);
    let dispatcher = Arc::new(CaptureRunsDispatcher::default());
    let service = ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(Arc::clone(&dispatcher)),
    )
    .with_modular_choices(choices.clone());
    let hour_ms = chrono::TimeDelta::hours(1).num_milliseconds();
    let first = 3 * hour_ms + 30 * 60 * 1_000;
    let edit = LoopToggleRequest {
        actions_mode: None,
        id: POLYMATH_ID.into(),
        enabled: Some(true),
        // Just under the 8 KiB loop-prompt validation cap, multi-byte to exercise char boundaries.
        prompt: Some("é".repeat(4_000)),
        ..Default::default()
    };
    choices.toggle_loop(&edit, 0).unwrap();
    service.tick(0);
    assert_eq!(service.tick(first).succeeded, 1);
    let run = dispatcher.runs.lock().unwrap().pop().unwrap();
    assert!(run.prompt.len() <= 6144, "{}", run.prompt.len());
    assert!(
        run.prompt
            .contains(crate::modular_choices::POLYMATH_GUARDRAIL)
    );
    assert!(run.prompt.contains("read-only advisory"));
    assert!(run.prompt.contains("at most 3 proposals"));
    assert!(run.prompt.contains(BUILTIN_LOOP_PROMPT_GUARDRAIL));
    assert!(!run.prompt.contains("orbis-actions"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn loops_config_missing_does_not_auto_dispatch_without_opt_in_and_respects_tick_cap() {
    use crate::modular_choices::{LoopToggleRequest, ModularChoicesStore};

    let dir = temp_test_dir("fw-loops-optin");
    fs::create_dir_all(&dir).unwrap();
    let choices = ModularChoicesStore::new(&dir);
    let dispatcher = Arc::new(CaptureRunsDispatcher::default());
    let service = ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(Arc::clone(&dispatcher)),
    )
    .with_modular_choices(choices.clone());

    // Missing loops-config.json must NOT auto-dispatch catalog defaults (opt-in only).
    assert_eq!(service.tick(0), ScheduleTickReport::default());
    assert_eq!(service.tick(5 * 60 * 1_000), ScheduleTickReport::default());
    assert_eq!(service.tick(60 * 60 * 1_000), ScheduleTickReport::default());
    assert!(dispatcher.take_ids().is_empty());

    // Explicitly opt in 3 loops with the same 60s cadence to verify MAX_BUILTIN_LOOPS_PER_TICK.
    for id in [
        "dispatch_queue_tick",
        "daemon_meter_health",
        "disk_grants_guard",
    ] {
        choices
            .toggle_loop(
                &LoopToggleRequest {
                    id: id.to_owned(),
                    enabled: Some(true),
                    cadence: Some(Some("60s".to_owned())),
                    provider: None,
                    ..LoopToggleRequest::default()
                },
                1,
            )
            .unwrap();
    }

    assert_eq!(service.tick(0), ScheduleTickReport::default());
    // First due tick fires at most MAX_BUILTIN_LOOPS_PER_TICK (2).
    let r1 = service.tick(60_000);
    assert_eq!(r1.succeeded, MAX_BUILTIN_LOOPS_PER_TICK);
    assert_eq!(
        dispatcher.take_ids(),
        vec!["loop:dispatch_queue_tick", "loop:daemon_meter_health"]
    );
    // Next tick picks up the 3rd loop immediately without starvation.
    let r2 = service.tick(61_000);
    assert_eq!(r2.succeeded, 1);
    assert_eq!(dispatcher.take_ids(), vec!["loop:disk_grants_guard"]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn loops_config_toggle_off_skips_dispatch_and_cadence_override_is_respected() {
    use crate::modular_choices::{LoopToggleRequest, ModularChoicesStore};

    let dir = temp_test_dir("fw-loops-toggle");
    fs::create_dir_all(&dir).unwrap();
    let choices = ModularChoicesStore::new(&dir);
    for id in [
        "dispatch_queue_tick",
        "daemon_meter_health",
        "disk_grants_guard",
    ] {
        choices
            .toggle_loop(
                &LoopToggleRequest {
                    id: id.to_owned(),
                    enabled: Some(false),
                    cadence: None,
                    provider: None,
                    ..LoopToggleRequest::default()
                },
                1,
            )
            .unwrap();
    }
    choices
        .toggle_loop(
            &LoopToggleRequest {
                actions_mode: Some(ActionsMode::Review),
                id: "ui_design_guide".to_owned(),
                enabled: Some(true),
                cadence: Some(Some("60s".to_owned())),
                provider: Some(Some("claude".to_owned())),
                ..LoopToggleRequest::default()
            },
            2,
        )
        .unwrap();

    let dispatcher = Arc::new(CaptureRunsDispatcher::default());
    let service = ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(Arc::clone(&dispatcher)),
    )
    .with_modular_choices(choices.clone());

    // Initialize at t=0; 60s interval fires at t=60_000.
    assert_eq!(service.tick(0), ScheduleTickReport::default());
    assert!(dispatcher.take_ids().is_empty());

    let r1 = service.tick(60_000);
    assert_eq!(r1.succeeded, 1);
    let runs = dispatcher
        .runs
        .lock()
        .unwrap()
        .drain(..)
        .collect::<Vec<_>>();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].schedule_id, "loop:ui_design_guide");
    assert_eq!(runs[0].routing.actions_mode, ActionsMode::Review);
    assert!(runs[0].prompt.contains("```orbis-actions"));
    assert_eq!(runs[0].provider.as_deref(), Some("claude"));

    // Toggle OFF: next tick at t=120_000 must skip dispatching it.
    choices
        .toggle_loop(
            &LoopToggleRequest {
                id: "ui_design_guide".to_owned(),
                enabled: Some(false),
                cadence: None,
                provider: None,
                ..LoopToggleRequest::default()
            },
            100_000,
        )
        .unwrap();
    let r2 = service.tick(120_000);
    assert_eq!(r2, ScheduleTickReport::default());
    assert!(dispatcher.take_ids().is_empty());

    // Toggle back ON with a 2-minute cron override (*/2 * * * *).
    choices
        .toggle_loop(
            &LoopToggleRequest {
                id: "ui_design_guide".to_owned(),
                enabled: Some(true),
                cadence: Some(Some("*/2 * * * *".to_owned())),
                provider: None,
                ..LoopToggleRequest::default()
            },
            120_000,
        )
        .unwrap();
    assert_eq!(service.tick(120_000), ScheduleTickReport::default());
    assert_eq!(service.tick(180_000), ScheduleTickReport::default());
    let r3 = service.tick(240_000);
    assert_eq!(r3.succeeded, 1);
    assert_eq!(dispatcher.take_ids(), vec!["loop:ui_design_guide"]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn loops_config_corrupt_fails_closed_without_crashing_scheduler() {
    use crate::modular_choices::{LOOPS_CONFIG_FILE_NAME, ModularChoicesStore};

    let dir = temp_test_dir("fw-loops-corrupt");
    fs::create_dir_all(&dir).unwrap();
    let corrupt = b"{ \"schema_version\": 1, \"overrides\": truncated";
    let config_path = dir.join(LOOPS_CONFIG_FILE_NAME);
    fs::write(&config_path, corrupt).unwrap();

    let dispatcher = Arc::new(CaptureRunsDispatcher::default());
    let service = ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(Arc::clone(&dispatcher)),
    )
    .with_modular_choices(ModularChoicesStore::new(&dir));
    let user_sched = service
        .store()
        .create(interval_req("user-kept", MIN_INTERVAL_SECS), 0)
        .unwrap();

    let report = service.tick(i64::try_from(MIN_INTERVAL_SECS).unwrap() * 1_000);
    assert_eq!(report.succeeded, 1);
    assert_eq!(report.failed, 0);
    assert!(report.store_error.is_none());
    assert!(
        report
            .loops_error
            .as_deref()
            .is_some_and(|e| e.contains("loops-config.json"))
    );
    assert_eq!(dispatcher.take_ids(), vec![user_sched.id]);
    assert_eq!(fs::read(&config_path).unwrap(), corrupt);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn oss_harvest_loop_toggles_and_always_dispatches_capped_license_guardrail() {
    use crate::modular_choices::{LoopToggleRequest, ModularChoicesStore};
    use crate::oss_harvest::{
        OSS_HARVEST_GUARDRAIL, OSS_HARVEST_ID, OSS_HARVEST_MAX_DISPATCH_BYTES,
    };

    let dir = temp_test_dir("fw-loops-oss-harvest");
    fs::create_dir_all(&dir).unwrap();
    let choices = ModularChoicesStore::new(&dir);
    let dispatcher = Arc::new(CaptureRunsDispatcher::default());
    let service = ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(Arc::clone(&dispatcher)),
    )
    .with_modular_choices(choices.clone());
    let toggle = |enabled, prompt: Option<String>, now| {
        let request = LoopToggleRequest {
            id: OSS_HARVEST_ID.into(),
            enabled,
            cadence: Some(Some("60s".into())),
            prompt,
            ..LoopToggleRequest::default()
        };
        choices.toggle_loop(&request, now).unwrap();
    };

    // Off by default: a tick never dispatches it.
    service.tick(0);
    assert_eq!(service.tick(60_000).succeeded, 0);

    toggle(Some(true), None, 60_000);
    service.tick(60_000);
    assert_eq!(service.tick(120_000).succeeded, 1);
    let run = dispatcher.runs.lock().unwrap().pop().unwrap();
    assert_eq!(run.schedule_id, format!("loop:{OSS_HARVEST_ID}"));
    assert!(run.prompt.contains(OSS_HARVEST_GUARDRAIL));
    assert!(run.prompt.contains("OpenHands") && run.prompt.contains("llama.cpp"));
    assert!(run.prompt.len() <= OSS_HARVEST_MAX_DISPATCH_BYTES);

    // A custom, oversized multi-byte prompt keeps the guardrail and the byte cap.
    toggle(None, Some("é".repeat(4_000)), 120_000);
    service.tick(120_000);
    assert_eq!(service.tick(180_000).succeeded, 1);
    let run = dispatcher.runs.lock().unwrap().pop().unwrap();
    assert!(run.prompt.contains(OSS_HARVEST_GUARDRAIL));
    assert!(run.prompt.len() <= OSS_HARVEST_MAX_DISPATCH_BYTES);
    assert!(
        run.prompt
            .ends_with("production deploys without explicit user approval.")
    );

    toggle(Some(false), None, 180_000);
    service.tick(180_000);
    assert_eq!(service.tick(240_000).succeeded, 0);
    let _ = fs::remove_dir_all(&dir);
}

mod lifecycle;
