use super::*;

#[test]
fn schedule_failure_keeps_only_allowlisted_backend_diagnostics() {
    let response = |detail| json_response(502, &json!({"error": {
        "code": "prompt_backend_error", "reason": "cli_failed", "detail": detail,
        "message": "SENSITIVE_PROVIDER_STDERR"
    }}));
    assert_eq!(
        failure(response("authentication")),
        "schedule dispatch HTTP 502: prompt_backend_error (cli_failed) (authentication)"
    );
    assert_eq!(
        failure(response("SENSITIVE_PROVIDER_STDERR")),
        "schedule dispatch HTTP 502: prompt_backend_error (cli_failed)"
    );
}

#[test]
fn schedule_delegate_routes_captured_reply_beyond_event_summary() {
    use crate::threads::DelegateState::*;
    let subscriptions = Completions::default();
    let full = "測試\n".repeat(6_000);
    let event = CompletionEvent {
        run_id: "sched-demo".into(),
        parent_thread_id: "main-console".into(),
        provider: "codex".into(),
        model: "stub".into(),
        state: crate::threads::DelegateState::Completed,
        summary: Some("short".into()),
        emitted_at: Utc::now().to_rfc3339(),
    };
    for state in [Completed, NoChange, Blocked] {
        let (tx, rx) = mpsc::channel();
        subscriptions.0.lock().unwrap().insert(event.run_id.clone(), tx);
        let reply = format!("{}: {full}", state.as_str().to_uppercase());
        subscriptions.emit_with_reply(CompletionEvent { state, ..event.clone() }, Some(&reply));
        let delivered = rx.try_recv().unwrap();
        assert_eq!(delivered.state, state);
        assert_eq!(delegate_outcome(delivered), Ok(reply));
    }
    for (state, reason) in [(Failed, "short"), (Cancelled, "delegate_cancelled")] {
        let failed = CompletionEvent { state, ..event.clone() };
        assert_eq!(delegate_outcome(failed), Err(reason.into()));
    }
    assert_eq!(event.summary.as_deref(), Some("short"));
    assert!(subscriptions.0.lock().unwrap().is_empty());
}

#[test]
fn edit_only_run_now_executes_when_wired_and_fails_closed_when_record_only() {
    use crate::schedules::{ScheduleDispatcher, SchedulerWorker};
    use std::sync::Mutex as StdMutex;
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct Capture(StdMutex<Vec<String>>);
    impl ScheduleDispatcher for Capture {
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            self.0.lock().unwrap().push(run.schedule_id.clone());
            Ok("manual-ok".into())
        }
    }

    let dir = crate::storage::tests::temp_root("sched-editonly-http");
    let now = Utc::now();
    // Primary holds schedules.worker.lock concurrently, as PROD does alongside DEV.
    let primary = ScheduleAccess::open(&dir);
    let _ = primary.service().unwrap().tick(now.timestamp_millis());

    let capture = Arc::new(Capture::default());
    let wired = ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&capture)))
        .into_edit_only();
    let manual_svc = wired.manual_run_service().expect("wired edit-only service");
    let mut worker = SchedulerWorker::spawn_manual(Arc::clone(manual_svc)).unwrap();

    let send = |access: &ScheduleAccess, method: &str, path: &str, body: &[u8]| {
        const TOKEN: &str = "edit-only-test-token-0123456789abcdef";
        let token = BearerToken::new(TOKEN).unwrap();
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        let mut bytes = raw.into_bytes();
        bytes.extend_from_slice(body);
        let status_json = json!({});
        let providers_json = json!({});
        route_full(
            &bytes,
            &Snapshot {
                status: &status_json,
                providers: &providers_json,
            },
            RouteServices {
                schedules: Some(access),
                ..RouteServices::default()
            },
            Some(&token),
            &T3QuotaConfig::default(),
            now,
        )
    };

    // Seed an overdue cadence schedule directly to prove background ticks stay disabled.
    let overdue_id = manual_svc
        .store()
        .create(
            serde_json::from_value(json!({
                "name": "overdue-cron",
                "prompt": "background",
                "cadence": {"kind": "interval", "interval_secs": 60}
            }))
            .unwrap(),
            now.timestamp_millis() - 120_000,
        )
        .unwrap()
        .id;

    let created = send(
        &wired,
        "POST",
        "/v1/schedules",
        br#"{"name":"manual-job","prompt":"run now","cadence":{"kind":"interval","interval_secs":3600}}"#,
    );
    assert_eq!(created.status, 201);
    let created_json: Value = serde_json::from_slice(&created.body).unwrap();
    let id = created_json["schedule"]["id"].as_str().unwrap().to_owned();

    // Wired EditOnly accepts explicit POST /v1/schedules/:id/run and executes it.
    let run_path = format!("/v1/schedules/{id}/run");
    let ran = send(&wired, "POST", &run_path, b"");
    assert_eq!(ran.status, 202);
    let ran_json: Value = serde_json::from_slice(&ran.body).unwrap();
    assert_eq!(ran_json["queued"], true);
    assert_eq!(ran_json["run_status"], "queued");
    assert!(ran_json["occurrence_id"].as_str().is_some());

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if manual_svc
            .store()
            .get(&id)
            .unwrap()
            .unwrap()
            .last_outcome
            .as_deref()
            == Some("manual-ok")
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let finished = manual_svc.store().get(&id).unwrap().unwrap();
    assert_eq!(finished.last_outcome.as_deref(), Some("manual-ok"));
    assert_eq!(finished.run_count, 1);
    assert_eq!(*capture.0.lock().unwrap(), vec![id.clone()]);
    assert_eq!(
        manual_svc.store().get(&overdue_id).unwrap().unwrap().run_count,
        0,
        "overdue cadence schedule must not fire in EditOnly mode"
    );

    let listed = send(&wired, "GET", "/v1/schedules", b"");
    assert_eq!(listed.status, 200);
    let listed_json: Value = serde_json::from_slice(&listed.body).unwrap();
    assert_eq!(listed_json["scheduler"]["mode"], "edit_only");
    assert_eq!(listed_json["scheduler"]["executes"], false);
    assert!(listed_json["scheduler"]["last_tick"].is_null());

    worker.shutdown();

    // Record-only EditOnly (no prompt executor wired) still fails closed with 503.
    let record_only = ScheduleAccess::edit_only(&dir);
    let refused = send(&record_only, "POST", &run_path, b"");
    assert_eq!(refused.status, 503);
    let refused_json: Value = serde_json::from_slice(&refused.body).unwrap();
    assert_eq!(refused_json["error"]["code"], "endpoint_unavailable");
    assert_eq!(
        manual_svc.store().get(&id).unwrap().unwrap().run_count,
        1,
        "refused 503 must not increment run_count"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn schedule_ml_auto_fallback_guard_checks_exclusion_codes_and_blind_review() {
    let ml_excluded = br#"{"error":{"code":"ml_provider_excluded"}}"#;
    let claude_ml = br#"{"error":{"code":"claude_ml_context_excluded"}}"#;
    let unrelated = br#"{"error":{"code":"thread_prompt_already_running"}}"#;
    let malformed = b"{not-json";

    assert!(should_fallback_ml_auto(false, true, false, 409, ml_excluded));
    assert!(should_fallback_ml_auto(false, true, false, 409, claude_ml));
    assert!(!should_fallback_ml_auto(false, true, true, 409, ml_excluded));
    assert!(!should_fallback_ml_auto(false, true, true, 409, claude_ml));
    assert!(!should_fallback_ml_auto(true, true, false, 409, ml_excluded));
    assert!(!should_fallback_ml_auto(false, false, false, 409, ml_excluded));
    assert!(!should_fallback_ml_auto(false, true, false, 409, unrelated));
    assert!(!should_fallback_ml_auto(false, true, false, 409, malformed));
    assert!(!should_fallback_ml_auto(false, true, false, 503, ml_excluded));
}

#[test]
fn pinned_console_model_only_forwards_compatible_promoted_models() {
    let ml = "Tune Qwen RAG embeddings";
    let plain = "Summarize recent UI fixes";
    // Codex pinned schedule must never inherit a Claude global default model.
    assert_eq!(
        pinned_console_model("codex", ml, None, Some("claude-sonnet-5-5")),
        None
    );
    // Non-ML pinned schedule with blank model never overrides its provider default.
    assert_eq!(
        pinned_console_model("codex", plain, None, Some(crate::dispatch_eval::ASTRA_MODEL)),
        None
    );
    assert_eq!(
        pinned_console_model("agy", plain, None, Some("gemini-4-neon")),
        None
    );
    // Compatible ML-promoted model for Codex overrides None or non-ML explicit model.
    assert_eq!(
        pinned_console_model("codex", ml, None, Some(crate::dispatch_eval::ASTRA_MODEL)),
        Some(crate::dispatch_eval::ASTRA_MODEL)
    );
    assert_eq!(
        pinned_console_model(
            "codex",
            ml,
            Some("gpt-6.2-sol"),
            Some(crate::dispatch_eval::ASTRA_MODEL)
        ),
        Some(crate::dispatch_eval::ASTRA_MODEL)
    );
    // Non-promoted req.model preserves schedule's explicit run.model.
    assert_eq!(
        pinned_console_model("codex", ml, Some("gpt-6.2-sol"), Some("claude-sonnet-5-5")),
        Some("gpt-6.2-sol")
    );
    // Antigravity promoted ML model is forwarded for agy, but never for claude or codex.
    assert_eq!(
        pinned_console_model("agy", ml, None, Some("gemini-4-neon")),
        Some("gemini-4-neon")
    );
    assert_eq!(
        pinned_console_model("codex", ml, None, Some("gemini-4-neon")),
        None
    );
    assert_eq!(
        pinned_console_model("claude", ml, None, Some(crate::dispatch_eval::ASTRA_MODEL)),
        None
    );
}

#[test]
fn schedule_quota_auto_fallback_guard_checks_status_code_cli_exit_and_blind_review() {
    let quota_exhausted = br#"{"error":{"code":"quota_exhausted"}}"#;
    let post_launch_cli_exit = br#"{"error":{"code":"quota_exhausted","provider":"codex","exit_code":1,"failure_category":"quota_exhausted","diagnostic":"usage limit"}}"#;
    let unrelated = br#"{"error":{"code":"endpoint_unavailable"}}"#;
    let malformed = b"{not-json";

    assert!(should_fallback_quota_auto(false, false, true, false, 503, quota_exhausted));
    assert!(!should_fallback_quota_auto(false, false, true, false, 503, post_launch_cli_exit));
    assert!(!should_fallback_quota_auto(false, true, true, false, 503, quota_exhausted));
    assert!(!should_fallback_quota_auto(false, false, true, true, 503, quota_exhausted));
    assert!(!should_fallback_quota_auto(true, false, true, false, 503, quota_exhausted));
    assert!(!should_fallback_quota_auto(false, false, false, false, 503, quota_exhausted));
    assert!(!should_fallback_quota_auto(false, false, true, false, 503, unrelated));
    assert!(!should_fallback_quota_auto(false, false, true, false, 503, malformed));
    assert!(!should_fallback_quota_auto(false, false, true, false, 409, quota_exhausted));
}

#[test]
fn delegate_quota_fallback_trigger_rejects_post_launch_cli_exit_and_loose_errors() {
    let prelaunch = failure(json_response(
        503,
        &json!({"error": {"code": "quota_exhausted"}}),
    ));
    assert!(is_prelaunch_delegate_quota_exhausted(&prelaunch));

    let post_launch = failure(json_response(
        503,
        &json!({
            "error": {
                "code": "quota_exhausted",
                "provider": "codex",
                "exit_code": 1,
                "failure_category": "quota_exhausted",
                "diagnostic": "usage limit"
            }
        }),
    ));
    assert!(!is_prelaunch_delegate_quota_exhausted(&post_launch));
    assert!(!is_prelaunch_delegate_quota_exhausted("runner failed: quota_exhausted"));
}

#[test]
fn delegate_auto_fallback_providers_filters_bonsai_ineligible_and_pinned() {
    let status = json!({
        "ok": true,
        "stale": false,
        "meters": {
            "codex": { "ok": true },
            "claude": { "ok": true, "auth_ok": false },
            "antigravity": { "ok": true }
        }
    });
    let providers = json!({
        "bonsai": { "enabled": true, "available": true, "installed": true, "authenticated": true },
        "codex": { "enabled": true, "available": true, "installed": true, "authenticated": true },
        "claude": { "enabled": true, "available": true, "installed": true, "authenticated": true },
        "antigravity": { "enabled": true, "available": true, "installed": true, "authenticated": true },
        "agy": { "enabled": true, "available": true, "installed": true, "authenticated": true }
    });
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let filtered = delegate_auto_fallback_providers(&snap, None, "codex");
    assert_eq!(filtered["bonsai"]["enabled"], false);
    assert_eq!(filtered["codex"]["enabled"], false);
    assert_eq!(filtered["claude"]["enabled"], false);
    assert_eq!(filtered["antigravity"]["enabled"], true);
}
