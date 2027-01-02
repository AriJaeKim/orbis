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
        survivors: None,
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
                status: &status_json.into(),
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
        pinned_console_model("codex", ml, None, Some("claude-sonnet-5-5"), true),
        None
    );
    // Non-ML pinned schedule with blank model never overrides its provider default.
    assert_eq!(
        pinned_console_model("codex", plain, None, Some(crate::dispatch_eval::ASTRA_MODEL), true),
        None
    );
    assert_eq!(
        pinned_console_model("agy", plain, None, Some("gemini-4-neon"), true),
        None
    );
    // Compatible ML-promoted model for Codex overrides None or non-ML explicit model.
    assert_eq!(
        pinned_console_model("codex", ml, None, Some(crate::dispatch_eval::ASTRA_MODEL), true),
        Some(crate::dispatch_eval::ASTRA_MODEL)
    );
    assert_eq!(
        pinned_console_model(
            "codex",
            ml,
            Some("gpt-6.2-sol"),
            Some(crate::dispatch_eval::ASTRA_MODEL),
            true,
        ),
        Some(crate::dispatch_eval::ASTRA_MODEL)
    );
    // Non-promoted req.model preserves schedule's explicit run.model.
    assert_eq!(
        pinned_console_model("codex", ml, Some("gpt-6.2-sol"), Some("claude-sonnet-5-5"), true),
        Some("gpt-6.2-sol")
    );
    // Antigravity promoted ML models (both gemini-4-neon and gemini-helium) are forwarded for agy,
    // but never for claude or codex.
    assert_eq!(
        pinned_console_model("agy", ml, None, Some("gemini-4-neon"), true),
        Some("gemini-4-neon")
    );
    assert_eq!(
        pinned_console_model("agy", ml, None, Some("gemini-helium"), true),
        Some("gemini-helium")
    );
    assert_eq!(
        pinned_console_model("agy", ml, Some("gemini-4-carbon"), Some("gemini-helium"), true),
        Some("gemini-helium")
    );
    assert_eq!(
        pinned_console_model("codex", ml, None, Some("gemini-4-neon"), true),
        None
    );
    assert_eq!(
        pinned_console_model("codex", ml, None, Some("gemini-helium"), true),
        None
    );
    assert_eq!(
        pinned_console_model("claude", ml, None, Some(crate::dispatch_eval::ASTRA_MODEL), true),
        None
    );
    // When claude_ml_context_isolation = false, console schedules preserve their explicit run_model.
    assert_eq!(
        pinned_console_model("agy", ml, Some("gemini-4-carbon"), Some("gemini-helium"), false),
        Some("gemini-4-carbon")
    );
    assert_eq!(
        pinned_console_model(
            "codex",
            ml,
            Some("gpt-6.2-sol"),
            Some(crate::dispatch_eval::ASTRA_MODEL),
            false,
        ),
        Some("gpt-6.2-sol")
    );
}

#[test]
fn schedule_quota_auto_fallback_guard_checks_mode_pin_and_blind_review() {
    assert!(allow_pinned_console_quota_fallback(false, false, true, false));
    assert!(!allow_pinned_console_quota_fallback(false, true, true, false));
    assert!(!allow_pinned_console_quota_fallback(false, false, true, true));
    assert!(!allow_pinned_console_quota_fallback(true, false, true, false));
    assert!(!allow_pinned_console_quota_fallback(false, false, false, false));
}

#[test]
fn pinned_console_quota_fallback_records_single_user_and_assistant_turn() {
    use crate::threads::{NewThread, ThreadStore};
    use crate::web_host_routes::{
        PromptError, PromptExecutionOutput, PromptExecutor, ResolvedPromptRequest, WebHostConfig,
        respond_api_prompt_with_stores,
    };
    use std::sync::Mutex;

    struct QuotaFallbackExecutor {
        calls: Mutex<Vec<String>>,
    }

    impl PromptExecutor for QuotaFallbackExecutor {
        fn execute(
            &self,
            req: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            self.calls.lock().unwrap().push(req.provider.clone());
            if req.provider == "codex" {
                return Err(PromptError::QuotaExhausted("quota_exhausted".into()));
            }
            Ok(PromptExecutionOutput {
                reply: "fallback-ok".into(),
                provider: req.provider.clone(),
                model: req
                    .model
                    .clone()
                    .unwrap_or_else(|| "claude-sonnet-5-5".into()),
                latency_ms: Some(1),
            })
        }
    }

    let dir = crate::storage::tests::temp_root("sched-pinned-console-quota-fallback");
    let now = Utc::now();
    let store = ThreadStore::open(&dir).unwrap();
    let thread = store
        .create_thread(
            NewThread {
                id: Some("thr-pinned-quota".into()),
                title: "pinned quota".into(),
                provider: "codex".into(),
                model: "auto".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    let threads = Arc::new(Mutex::new(store));
    let exec = Arc::new(QuotaFallbackExecutor {
        calls: Mutex::new(Vec::new()),
    });
    let mut cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::clone(&threads))
        .with_prompt_executor(exec.clone())
        .for_schedule();
    cfg.schedule_pinned_quota_fallback =
        allow_pinned_console_quota_fallback(false, false, true, false);

    let as_of = now.to_rfc3339();
    let reset = (now + chrono::Duration::hours(4)).to_rfc3339();
    let status = json!({
        "snapshot_at": as_of,
        "provider_pacing_modes": {},
        "meters": {
            "codex": {
                "ok": true,
                "as_of": as_of,
                "five_hour": { "pct": 10.0, "resets_at": reset },
                "weekly": { "pct": 10.0, "window_min": 10080, "resets_at": reset }
            },
            "claude": {
                "ok": true,
                "as_of": as_of,
                "five_hour": { "pct": 20.0, "resets_at": reset },
                "weekly": { "pct": 20.0, "window_min": 10080, "resets_at": reset }
            }
        }
    });
    let providers = json!({
        "codex": { "enabled": true, "available": true, "installed": true, "authenticated": true },
        "claude": { "enabled": true, "available": true, "installed": true, "authenticated": true }
    });
    let body = json!({
        "thread_id": thread.id,
        "prompt": "scheduled check",
        "record_in_thread": true,
        "prompt_id": "sched-pinned-quota-1",
        "provider": "codex",
        "ad_hoc": false
    });
    let response = respond_api_prompt_with_stores(
        None,
        body.to_string().as_bytes(),
        &Snapshot {
            status: &status.into(),
            providers: &providers,
        },
        Some(&cfg),
        None,
        None,
        now,
    );
    assert_eq!(
        response.status,
        200,
        "expected fallback 200, got {}",
        String::from_utf8_lossy(&response.body)
    );
    let resp_json: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(resp_json["reply"], "fallback-ok");
    let calls = exec.calls.lock().unwrap();
    assert_eq!(calls.as_slice(), &["codex", "claude"]);

    let recorded = threads.lock().unwrap().get_thread(&thread.id).unwrap();
    let roles: Vec<&str> = recorded.messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(
        roles,
        vec!["user", "assistant"],
        "thread must record exactly 1 user turn and 1 assistant reply"
    );
    assert_eq!(recorded.messages[0].content, "scheduled check");
    assert_eq!(recorded.messages[1].content, "fallback-ok");
    let _ = std::fs::remove_dir_all(&dir);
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
fn scheduled_auto_fallback_excludes_actual_placement_on_quota_but_preserves_blind_pin() {
    for code in ["quota_exhausted", "hard_cap"] {
        let result = Err(format!("schedule dispatch HTTP 503: {code}"));
        let retry = |blind| delegate_retry_provider(&result, Some("agy".into()), true, blind);
        assert_eq!(retry(true), None);
        assert_eq!(delegate_retry_provider(&result, None, true, false), None);
        let mut providers = json!({"agy":{"enabled":true},"antigravity":{"enabled":true},
            "codex":{"enabled":true}});
        crate::web_host_routes::disable_provider_in_map(&mut providers, &retry(false).unwrap());
        assert_eq!(providers["agy"]["enabled"], false);
        assert_eq!(providers["antigravity"]["enabled"], false);
        assert_eq!(providers["codex"]["enabled"], true);
    }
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
        status: &status.into(),
        providers: &providers,
    };
    let filtered = delegate_auto_fallback_providers(&snap, None, "codex");
    assert_eq!(filtered["bonsai"]["enabled"], false);
    assert_eq!(filtered["codex"]["enabled"], false);
    assert_eq!(filtered["claude"]["enabled"], false);
    assert_eq!(filtered["antigravity"]["enabled"], true);
}

#[test]
fn delegate_schedule_effort_preserves_pinned_and_computed_effort() {
    use crate::dispatch_eval::EffortLevel;

    // Pinned (non-computed) delegates preserve explicitly configured reasoning effort.
    assert_eq!(
        delegate_schedule_effort(false, false, "codex", Some("high")),
        Some(EffortLevel::High)
    );
    assert_eq!(
        delegate_schedule_effort(false, false, "claude", Some(" low ")),
        Some(EffortLevel::Low)
    );
    assert_eq!(
        delegate_schedule_effort(false, false, "agy", Some("medium")),
        Some(EffortLevel::Medium)
    );
    // Computed delegates preserve their computed effort.
    assert_eq!(
        delegate_schedule_effort(true, true, "codex", Some("high")),
        Some(EffortLevel::High)
    );
    // Non-computed auto delegates defer effort selection to delegate_placement,
    // including when they inherit a concrete default provider.
    assert_eq!(delegate_schedule_effort(false, true, "auto", Some("high")), None);
    assert_eq!(delegate_schedule_effort(false, true, "codex", Some("high")), None);
    assert_eq!(delegate_schedule_effort(false, false, "auto", Some("high")), None);
    // Missing or unsupported effort values yield None.
    assert_eq!(delegate_schedule_effort(false, false, "codex", None), None);
    assert_eq!(delegate_schedule_effort(false, false, "codex", Some("turbo")), None);
}

#[test]
fn generated_occurrence_does_not_classify_console_work_as_account_security() {
    let policy = crate::auto_policy::AutoPolicy::default();
    let sensitive = |s: &str| policy.classify_prompt(s, &[]).matched_rules.iter()
        .any(|r| r == "non_coder_pii_accounts");
    let mut content = scheduled_content("Observe", "Summarize these notes");
    assert!(!sensitive(&content));
    assert!(sensitive(&scheduled_content("Observe", "Review 2fa settings")));
    append_occurrence(&mut content, "occ:sched-2fa123456789abcd:1:1");
    assert!(sensitive(&content), "the assembled transport text would trigger the 2fa rule");
}

#[test]
fn scheduled_runs_share_a_stable_prefix_and_end_with_the_occurrence() {
    let prompt = "Summarize open pull requests.";
    let first = scheduled_text("Daily review", "occ-2026-12-18T09:00:00+09:00", prompt);
    let second = scheduled_text("Daily review", "occ-2026-12-19T09:00:00+09:00", prompt);
    let stable = format!("[Scheduled: Daily review]\n{prompt}");
    assert!(first.starts_with(&stable) && second.starts_with(&stable));
    assert_ne!(first, second);
    assert!(first.ends_with("[Scheduled occurrence: occ-2026-12-18T09:00:00+09:00]"));
    assert!(second.ends_with("[Scheduled occurrence: occ-2026-12-19T09:00:00+09:00]"));
}

#[test]
fn redirected_delegate_schedule_honors_read_only_and_missing_legacy_target_ceilings() {
    use crate::runner::{PermissionMode, StubAgentRunner, StubBehavior};
    use crate::schedules::{DueScheduleRun, ExecutionMode, ScheduleCategory, ScheduleRouting};
    use crate::threads::ThreadStore;

    let dir = crate::storage::tests::temp_root("sched-redirected-delegate-ceiling");
    let now = Utc::now();
    let store = ThreadStore::open(&dir).unwrap();
    store
        .set_permission_ceiling("main-console", PermissionMode::ReadOnly)
        .unwrap();

    let stub = Arc::new(StubAgentRunner::with_behavior(
        StubBehavior::CompleteImmediately {
            summary: "done".into(),
        },
    ));
    let mut svc = SessionService::new(store, stub.clone());
    svc.managed_policy_path = dir.join("no-policy.json");
    let svc = Arc::new(svc);
    let completions = Arc::new(Completions::default());
    svc.subscribe(completions.clone());
    let routes = ScheduleRoutes {
        balancer: None,
        telemetry: None,
        sessions: Arc::clone(&svc),
        web: WebHostConfig::new()
            .with_managed_policy_path(dir.join("no-policy.json"))
            .with_prompt_threads(svc.thread_store()),
        policy: Some(AutoPolicyStore::new(&dir)),
        live: Some(super::delegate_guards::healthy()),
        eval: None,
        toggles: Some(ToggleStore::new(&dir)),
        slots: Arc::new(AtomicUsize::new(0)),
        completions,
    };

    let as_of = now.to_rfc3339();
    let reset = (now + chrono::Duration::hours(4)).to_rfc3339();
    let status = json!({
        "ok": true,
        "snapshot_at": as_of,
        "provider_pacing_modes": {},
        "meters": {
            "claude": {
                "ok": true,
                "as_of": as_of,
                "five_hour": { "pct": 10.0, "resets_at": reset },
                "weekly": { "pct": 10.0, "window_min": 10080, "resets_at": reset }
            }
        }
    });
    let providers = json!({
        "claude": {"enabled": true, "available": true, "installed": true, "authenticated": true}
    });
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let make_run = |id: &str, target: &str, legacy_target: bool| DueScheduleRun {
        category: ScheduleCategory::Custom,
        core_id: None,
        schedule_id: id.into(),
        occurrence_id: format!("occ-{id}"),
        name: id.into(),
        prompt: "check repo".into(),
        provider: Some("claude".into()),
        model: Some("claude-sonnet-5-5".into()),
        reasoning_effort: None,
        execution_mode: ExecutionMode::Delegate,
        target_thread_id: Some(target.into()),
        use_schedule_provider: true,
        legacy_target,
        compute: None,
        routing: ScheduleRouting::default(),
        scheduled_for_ms: now.timestamp_millis(),
        run_number: 1,
    };
    let make_req = || ResolvedPromptRequest {
        prompt: "check repo".into(),
        provider: "claude".into(),
        model: Some("claude-sonnet-5-5".into()),
        effort: None,
        project: None,
        history: Vec::new(),
        attachments: Vec::new(),
        prompt_id: None,
        permission_mode: None,
        agy_mode: crate::web_host_routes::HeadlessMode::resolve(None, false, None),
    };

    // 1. Redirected from ReadOnly main-console -> must run as ReadOnly (Claude plan + research).
    let run_ro = make_run("sch-ro-main", "main-console", false);
    assert_eq!(
        routes
            .dispatch(
                &run_ro,
                &make_req(),
                false,
                false,
                ComputeAttempts::default(),
                &snap,
                &Handoff::default()
            )
            .unwrap(),
        "done"
    );
    // 2. Redirected from missing legacy target -> fails closed to ReadOnly.
    let run_missing = make_run("sch-missing-legacy", "legacy-deleted-thread", true);
    assert_eq!(
        routes
            .dispatch(
                &run_missing,
                &make_req(),
                false,
                false,
                ComputeAttempts::default(),
                &snap,
                &Handoff::default()
            )
            .unwrap(),
        "done"
    );
    // 3. Redirected from FullAccess main-console -> default work-thread ceiling (Supervised).
    svc.thread_store()
        .lock()
        .unwrap()
        .set_permission_ceiling("main-console", PermissionMode::FullAccess)
        .unwrap();
    let run_full = make_run("sch-full-main", "main-console", false);
    assert_eq!(
        routes
            .dispatch(
                &run_full,
                &make_req(),
                false,
                false,
                ComputeAttempts::default(),
                &snap,
                &Handoff::default()
            )
            .unwrap(),
        "done"
    );

    let plans = stub.recorded_plans();
    assert_eq!(plans.len(), 3);
    fn claude_mode(plan: &crate::runner::CommandPlan) -> Option<&str> {
        plan.args
            .windows(2)
            .find(|w| w[0] == "--permission-mode")
            .map(|w| w[1].as_str())
    }
    assert_eq!(claude_mode(&plans[0]), Some("plan"));
    assert_eq!(
        plans[0].env.get(fw_contract::tool_profile::TOOL_PROFILE_ENV).map(String::as_str),
        Some(fw_contract::tool_profile::RESEARCH),
        "redirected ReadOnly main-console must clamp delegate to ReadOnly: {:?}",
        plans[0].args
    );
    assert_eq!(claude_mode(&plans[1]), Some("plan"));
    assert_eq!(
        plans[1].env.get(fw_contract::tool_profile::TOOL_PROFILE_ENV).map(String::as_str),
        Some(fw_contract::tool_profile::RESEARCH),
        "redirected missing legacy target must fail closed to ReadOnly: {:?}",
        plans[1].args
    );
    assert_eq!(claude_mode(&plans[2]), Some("manual"));
    assert_eq!(
        plans[2].env.get(fw_contract::tool_profile::TOOL_PROFILE_ENV).map(String::as_str),
        Some(fw_contract::tool_profile::RESEARCH),
        "redirected FullAccess main-console keeps default work-thread Supervised ceiling: {:?}",
        plans[2].args
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn exhausted_pinned_schedule_on_restricted_project_reports_quota_exhausted() {
    use crate::runner::StubAgentRunner;
    use crate::schedules::{DueScheduleRun, ExecutionMode, ScheduleCategory, ScheduleDispatcher, ScheduleRouting};
    use crate::threads::ThreadStore;
    use crate::web_host_routes::{
        PromptError, PromptExecutionOutput, PromptExecutor, PromptExecutorScheduleDispatcher,
        ResolvedPromptRequest, WebHostConfig,
    };

    struct UnusedExec;
    impl PromptExecutor for UnusedExec {
        fn execute(&self, _: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            Err(PromptError::Unavailable("unexpected_call".into()))
        }
    }

    let dir = crate::storage::tests::TempDir::new("sched-restricted-quota");
    let now = Utc::now();
    let store = ThreadStore::open(dir.path()).unwrap();
    let feed = store.ensure_project_thread("locked", Some("Locked")).unwrap();
    std::fs::write(
        dir.path().join("projects.json"),
        json!([{"id": "locked", "providers": ["codex"]}]).to_string(),
    )
    .unwrap();
    let mut svc = SessionService::new(store, Arc::new(StubAgentRunner::default()));
    svc.managed_policy_path = dir.path().join("no-policy.json");
    let svc = Arc::new(svc);
    let web = WebHostConfig::new()
        .with_managed_policy_path(dir.path().join("no-policy.json"))
        .with_prompt_threads(svc.thread_store())
        .with_prompt_executor(Arc::new(UnusedExec))
        .for_schedule();
    let routes = ScheduleRoutes {
        balancer: None,
        telemetry: None,
        sessions: Arc::clone(&svc),
        web,
        policy: Some(AutoPolicyStore::new(dir.path())),
        live: None,
        eval: None,
        toggles: Some(ToggleStore::new(dir.path())),
        slots: Arc::new(AtomicUsize::new(0)),
        completions: Arc::new(Completions::default()),
    };

    let as_of = now.to_rfc3339();
    let reset = (now + chrono::Duration::hours(4)).to_rfc3339();
    let status = json!({
        "ok": true, "stale": false, "snapshot_at": as_of, "ram_used_pct": 40.0,
        "provider_pacing_modes": {},
        "meters": {
            "codex": { "ok": true, "as_of": as_of, "five_hour": {"pct": 100.0, "resets_at": reset}, "weekly": {"pct": 100.0, "window_min": 10080, "resets_at": reset} },
            "claude": { "ok": true, "as_of": as_of, "five_hour": {"pct": 10.0, "resets_at": reset}, "weekly": {"pct": 10.0, "window_min": 10080, "resets_at": reset} }
        }
    });
    let providers = json!({
        "codex": {"enabled": true, "available": true, "installed": true, "authenticated": true},
        "claude": {"enabled": true, "available": true, "installed": true, "authenticated": true}
    });
    let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::new(UnusedExec))
        .with_schedule_test_memory()
        .with_toggle_store(ToggleStore::new(dir.path()))
        .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), providers.clone()))));
    let _ = dispatcher.routes.set(routes);
    let run = DueScheduleRun {
        schedule_id: "sched-locked".into(),
        name: "Locked Check".into(),
        occurrence_id: "occ-locked-1".into(),
        run_number: 1,
        scheduled_for_ms: now.timestamp_millis(),
        prompt: "Summarize today's commits".into(),
        provider: Some("codex".into()),
        model: None,
        reasoning_effort: None,
        category: ScheduleCategory::Custom,
        execution_mode: ExecutionMode::Console,
        target_thread_id: Some(feed.id),
        legacy_target: false,
        use_schedule_provider: true,
        compute: None,
        core_id: None,
        routing: ScheduleRouting::default(),
    };
    let seen = dispatcher.dispatch_observed(&run);
    assert_eq!(seen.submission, crate::schedules::Submission::NotSubmitted);
    assert_eq!(seen.result.unwrap_err(), "quota_exhausted");
}
