use super::*;
use crate::{storage::tests::TempDir, threads::NewThread};
use std::sync::Arc;

#[test]
fn native_lead_uses_project_policy_and_the_existing_transcript() {
    let temp = TempDir::new("native-lead-admission");
    let store = ThreadStore::open(temp.path()).unwrap();
    let chat = store
        .create_thread_with_user_message(
            NewThread {
                id: Some("chat".into()),
                title: "Original".into(),
                provider: "codex".into(),
                model: "gpt-6.3-astra".into(),
                project_id: None,
            },
            "original history",
            false,
            Utc::now(),
        )
        .unwrap();
    let config = WebHostConfig::new().with_prompt_threads(Arc::new(Mutex::new(store)));
    let run = |project: Value| {
        std::fs::write(
            temp.path().join("projects.json"),
            json!([project]).to_string(),
        )
        .unwrap();
        let mut req: PromptRequest = serde_json::from_value(json!({
            "prompt":"next", "record_in_thread":true, "thread_id":"chat",
            "project":"untrusted", "provider":"claude", "model":"wrong-model",
            "resolved_model":"stale", "effort":"max"
        }))
        .unwrap();
        let admitted = admit_thread(
            &mut req,
            Some("chat"),
            &Snapshot {
                status: &json!({}).into(),
                providers: &json!({}),
            },
            PromptServices {
                config: Some(&config),
                auto_policy: None,
                provider_eval: None,
                now: Utc::now(),
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(admitted.recording.unwrap().1, "chat");
        assert_eq!(req.history, Some(recent_thread_history(&chat)));
        assert_eq!(req.resolved_model, None);
        (req, admitted.assignment)
    };
    let (target, ids) = run(json!({
        "id":"demo", "orchestrator_thread_id":"chat",
        "target":{"provider":"agy","model":"gemini-4-neon","effort":"high"}
    }));
    assert_eq!(target.project.as_deref(), Some("demo"));
    assert_eq!(target.provider.as_deref(), Some("gemini"));
    assert_eq!(target.model.as_deref(), Some("gemini-4-neon"));
    assert_eq!(target.effort.as_deref(), Some("high"));
    assert_eq!(ids, Some(vec!["gemini".into()]));

    let (permitted, ids) = run(json!({
        "id":"demo", "mainThreadId":"chat", "providers":["gemini","codex"]
    }));
    assert_eq!(permitted.project.as_deref(), Some("demo"));
    assert_eq!(permitted.provider, Some(chat.provider.clone()));
    assert_eq!(permitted.model, Some(chat.model.clone()));
    assert_eq!(ids, Some(vec!["gemini".into(), "codex".into()]));

    let (released, ids) = run(json!({"id":"demo","orchestrator_thread_id":null}));
    assert_eq!(released.project, None);
    assert_eq!(released.provider, Some(chat.provider));
    assert_eq!(released.model, Some(chat.model));
    assert_eq!(ids, None);
}

#[test]
fn schedule_console_inherited_route_honors_toggle_hold_burn_and_corrupt_toggles() {
    let temp = TempDir::new("sched-console-inherit-toggles");
    let store = ThreadStore::open(temp.path()).unwrap();
    store
        .create_thread_with_user_message(
            NewThread {
                id: Some("chat".into()),
                title: "Console chat".into(),
                provider: "codex".into(),
                model: "gpt-6.3-astra".into(),
                project_id: None,
            },
            "prior message",
            false,
            Utc::now(),
        )
        .unwrap();
    let toggles = ToggleStore::new(temp.path());
    let shared_store = Arc::new(Mutex::new(store));

    let admit = |status: &Value, schedule_auto: bool| {
        let mut config = WebHostConfig::new()
            .with_prompt_threads(shared_store.clone())
            .for_schedule();
        config.task_routing_toggles = Some(toggles.clone());
        config.schedule_auto = schedule_auto;
        let mut req: PromptRequest = serde_json::from_value(json!({
            "prompt": "scheduled console check",
            "record_in_thread": true,
            "thread_id": "chat"
        }))
        .unwrap();
        let res = admit_thread(
            &mut req,
            Some("chat"),
            &Snapshot {
                status: &status.clone().into(),
                providers: &json!({"codex": {"enabled": true}}),
            },
            PromptServices {
                config: Some(&config),
                auto_policy: None,
                provider_eval: None,
                now: Utc::now(),
            },
            None,
            None,
        );
        res.map(|_| req)
    };

    // 1. Toggle `hold` blocks an inherited non-feed thread route even when snapshot status is clean.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "provider_pacing": { "codex": { "mode": "hold" } }
            }))
            .unwrap(),
            1,
        )
        .unwrap();
    let Err(err) = admit(&json!({}), false) else {
        panic!("toggle hold must reject");
    };
    assert_eq!(err.status, 503);
    assert_eq!(
        serde_json::from_slice::<Value>(&err.body).unwrap()["error"]["code"],
        "scheduled_thread_provider_unavailable"
    );
    let reselected = admit(&json!({}), true).expect("schedule_auto should reselect under hold");
    assert_eq!(reselected.provider.as_deref(), Some("auto"));
    assert_eq!(reselected.model, None);

    // 2. Toggle `burn` overrides a stale snapshot hold so the inherited route is admitted.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "provider_pacing": { "codex": { "mode": "burn" } }
            }))
            .unwrap(),
            2,
        )
        .unwrap();
    let stale_hold = json!({
        "provider_pacing_modes": { "codex": "hold" }
    });
    let burned = admit(&stale_hold, false).expect("burn override must admit inherited route");
    assert_eq!(burned.provider.as_deref(), Some("codex"));
    assert_eq!(burned.model.as_deref(), Some("gpt-6.3-astra"));

    // 3. Corrupt toggles fail closed on inherited scheduled Console routes.
    std::fs::write(temp.path().join(crate::toggles::TOGGLES_FILE_NAME), "{").unwrap();
    let Err(corrupt_err) = admit(&json!({}), false) else {
        panic!("corrupt toggles must fail closed");
    };
    assert_eq!(corrupt_err.status, 503);
    assert_eq!(
        serde_json::from_slice::<Value>(&corrupt_err.body).unwrap()["error"]["code"],
        "scheduled_thread_provider_unavailable"
    );
    let corrupt_auto = admit(&json!({}), true).expect("schedule_auto reselects on corrupt toggles");
    assert_eq!(corrupt_auto.provider.as_deref(), Some("auto"));
    assert_eq!(corrupt_auto.model, None);

    // 4. Corrupt toggles also fail closed on the pinned scheduled Console branch (prompt_thread_admission).
    let now = Utc::now();
    let as_of = now.to_rfc3339();
    let reset = (now + chrono::Duration::hours(4)).to_rfc3339();
    let live_status = json!({
        "ok": true,
        "stale": false,
        "snapshot_at": as_of,
        "ram_used_pct": 40.0,
        "meters": {
            "codex": {
                "ok": true,
                "as_of": as_of,
                "five_hour": { "pct": 10.0, "resets_at": reset },
                "weekly": { "pct": 20.0, "window_min": 10080, "resets_at": reset }
            }
        }
    });
    let live_providers = json!({
        "codex": { "enabled": true, "available": true, "installed": true, "authenticated": true }
    });
    let mut pinned_cfg = WebHostConfig::new()
        .with_prompt_threads(shared_store.clone())
        .for_schedule();
    pinned_cfg.task_routing_toggles = Some(toggles.clone());
    let mut pinned_req: PromptRequest = serde_json::from_value(json!({
        "prompt": "scheduled pinned console check",
        "record_in_thread": true,
        "thread_id": "chat",
        "provider": "codex"
    }))
    .unwrap();
    let Err(pinned_corrupt_err) = admit_thread(
        &mut pinned_req,
        Some("chat"),
        &Snapshot {
            status: &live_status.clone().into(),
            providers: &live_providers,
        },
        PromptServices {
            config: Some(&pinned_cfg),
            auto_policy: None,
            provider_eval: None,
            now,
        },
        None,
        None,
    ) else {
        panic!("pinned scheduled Console route must fail closed on corrupt toggles");
    };
    assert_eq!(pinned_corrupt_err.status, 503);
    assert_eq!(
        serde_json::from_slice::<Value>(&pinned_corrupt_err.body).unwrap()["error"]["code"],
        "scheduled_thread_provider_unavailable"
    );

    // Orchestrator pinned turn stays exempt when toggles.json is corrupt.
    pinned_cfg.schedule_orchestrator = true;
    let mut orch_req: PromptRequest = serde_json::from_value(json!({
        "prompt": "scheduled orchestrator pinned check",
        "record_in_thread": true,
        "thread_id": "chat",
        "provider": "codex"
    }))
    .unwrap();
    admit_thread(
        &mut orch_req,
        Some("chat"),
        &Snapshot {
            status: &live_status.into(),
            providers: &live_providers,
        },
        PromptServices {
            config: Some(&pinned_cfg),
            auto_policy: None,
            provider_eval: None,
            now,
        },
        None,
        None,
    )
    .expect("orchestrator pinned scheduled Console route remains exempt on corrupt toggles");
}

#[test]
fn native_lead_held_prompt_recovery_retains_lead_assignment() {
    let temp = TempDir::new("native-lead-held-recovery");
    let store = ThreadStore::open(temp.path()).unwrap();
    let chat = store
        .create_thread_with_user_message(
            NewThread {
                id: Some("chat".into()),
                title: "Project Lead".into(),
                provider: "codex".into(),
                model: "gpt-6.3-astra".into(),
                project_id: Some("demo".into()),
            },
            "interrupted turn",
            false,
            Utc::now(),
        )
        .unwrap();
    std::fs::write(
        temp.path().join("projects.json"),
        json!([{
            "id": "demo",
            "orchestrator_thread_id": "chat",
            "target": { "provider": "agy", "model": "gemini-4-neon", "effort": "high" }
        }])
        .to_string(),
    )
    .unwrap();
    let held = HeldPrompt {
        candidate: crate::usage_limit_recovery::LimitRecoveryCandidate {
            id: "chat".into(),
            status: "failed".into(),
            last_error_class: Some("usage_limit".into()),
            usage_limit_reset_at_ms: None,
            latest_run_id: chat.messages.last().map(|m| m.id.clone()),
            latest_run_completed_at_ms: None,
            updated_at_ms: 0,
            archived: false,
            settled_override: None,
            has_pending_runtime_request: false,
            limit_recovery: None,
            snoozed_until_ms: None,
        },
        provider: chat.provider.clone(),
        model: chat.model.clone(),
        project: Some("demo".into()),
        effort: Some("medium".into()),
        delegate_mode: None,
        max_agents: None,
        agy_mode: HeadlessMode::resolve(None, false, None),
        permission_mode: None,
        outage_scope: None,
        in_flight_gen: None,
    };
    let shared_store = Arc::new(Mutex::new(store));
    let config = WebHostConfig::new().with_prompt_threads(shared_store.clone());

    for record_in_thread in [true, false] {
        let mut req: PromptRequest = serde_json::from_value(json!({
            "prompt": crate::usage_limit_recovery::RESUME_TEXT,
            "record_in_thread": record_in_thread,
            "thread_id": "chat",
            "effort": "medium"
        }))
        .unwrap();
        let admitted = admit_thread(
            &mut req,
            Some("chat"),
            &Snapshot {
                status: &json!({}).into(),
                providers: &json!({}),
            },
            PromptServices {
                config: Some(&config),
                auto_policy: None,
                provider_eval: None,
                now: Utc::now(),
            },
            Some(&held),
            None,
        )
        .unwrap();
        assert_eq!(
            admitted.assignment,
            Some(vec!["gemini".into()]),
            "record_in_thread={record_in_thread}"
        );
        assert!(
            !admitted.route_overridden,
            "recovery must keep interactive=false for apply_project_target"
        );
        assert_eq!(admitted.saved_effort, None);
    }

    // Scheduled turns on the same lead thread still use assignment(row), not lead_assignment(row).
    let sched_config = WebHostConfig::new()
        .with_prompt_threads(shared_store)
        .for_schedule();
    let mut sched_req: PromptRequest = serde_json::from_value(json!({
        "prompt": "scheduled check",
        "record_in_thread": true,
        "thread_id": "chat",
        "provider": "auto"
    }))
    .unwrap();
    let sched_admitted = admit_thread(
        &mut sched_req,
        Some("chat"),
        &Snapshot {
            status: &json!({}).into(),
            providers: &json!({}),
        },
        PromptServices {
            config: Some(&sched_config),
            auto_policy: None,
            provider_eval: None,
            now: Utc::now(),
        },
        None,
        None,
    )
    .unwrap();
    assert_eq!(sched_admitted.assignment, Some(vec![]));
}
