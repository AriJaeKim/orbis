use super::*;

struct MockProcessRunner {
    calls: Mutex<Vec<ColabCommandSpec>>,
    next_output: Mutex<Result<ColabCommandOutput, ColabError>>,
}

impl MockProcessRunner {
    fn new(output: Result<ColabCommandOutput, ColabError>) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            next_output: Mutex::new(output),
        })
    }
}

impl ColabProcessRunner for MockProcessRunner {
    fn first_start_cap(&self, _fw_dir: &Path) -> Option<f64> {
        Some(100.0)
    }

    fn run(&self, spec: &ColabCommandSpec) -> Result<ColabCommandOutput, ColabError> {
        self.calls.lock().unwrap().push(spec.clone());
        self.next_output.lock().unwrap().clone()
    }
}

fn post_local_start(ctrl: &Arc<dyn ColabController>) -> Response {
    let (s, p) = empty_snap();
    route_with_colab(
        &req_bytes(
            "POST",
            COLAB_START_PATH,
            Some(&format!("Bearer {TEST_TOKEN}")),
            "{}",
        ),
        &Snapshot {
            status: &s.into(),
            providers: &p,
        },
        Some(ctrl),
        Some(&test_token()),
        Utc::now(),
    )
}

fn assert_start_refused(ctrl: &Arc<dyn ColabController>, expected: ColabError) {
    let response = post_local_start(ctrl);
    let mapped = map_colab_error(expected.clone());
    assert_eq!(response.status, mapped.status);
    assert_eq!(
        parse_body(&response)["error"]["code"],
        parse_body(&mapped)["error"]["code"]
    );
    assert_eq!(
        ctrl.check_start_budget(&ctrl.status().unwrap()),
        Err(expected.clone())
    );
    assert_eq!(ctrl.start(&Default::default()), Err(expected));
}

#[test]
fn local_colab_start_uses_durable_balance_without_warm_ledger() {
    let root = crate::storage::tests::temp_root("colab-balance-only");
    let state = root.join("daemon");
    fs::create_dir_all(&state).unwrap();
    let runner = MockProcessRunner::new(Ok(ColabCommandOutput::default()));
    let toggles = state.join("toggles.json");
    let ctrl: Arc<dyn ColabController> =
        Arc::new(LocalColabController::new(&root, &toggles, runner.clone()));
    let balance = state.join("colab_balance.json");
    fs::write(&balance, br#"{"balance_cu":2974}"#).unwrap();
    assert_start_refused(&ctrl, ColabError::CuBudgetUnknown);
    for cap in [Value::Null, json!(0), json!(3001), json!("100"), json!(99)] {
        fs::write(
            &toggles,
            json!({"provider_pacing":{"colab":{"daily_cu_cap":cap}}}).to_string(),
        )
        .unwrap();
        assert_start_refused(&ctrl, ColabError::CuBudgetUnknown);
    }
    ctrl.update_settings(&ColabSettingsRequest {
        per_runtime_cu_cap: None,
        max_concurrent_runtimes: None,
        daily_cu_cap: Some(100.0),
        always_active: None,
    })
    .unwrap();
    fs::write(&balance, br#"{"balance_cu":-1}"#).unwrap();
    assert_start_refused(&ctrl, ColabError::CuBudgetUnknown);
    fs::write(&balance, br#"{"balance_cu":0}"#).unwrap();
    assert_start_refused(&ctrl, ColabError::CuBalanceExhausted);
    assert!(runner.calls.lock().unwrap().is_empty());
    fs::write(&balance, br#"{"balance_cu":2974}"#).unwrap();
    let mut partial = ctrl.status().unwrap();
    partial.daily_settled_cu = partial.daily_cu_cap;
    assert_eq!(
        ctrl.check_start_budget(&partial),
        Err(ColabError::CuBudgetUnknown)
    );
    let response = post_local_start(&ctrl);
    assert_eq!(response.status, 200);
    let started = parse_body(&response);
    assert_eq!(started["status"], "starting");
    assert!(started["settled_cu"].is_null());
    assert!(started["daily_settled_cu"].is_null());
    wait_until(|| runner.calls.lock().unwrap().len() == 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn local_colab_start_positive_balance_cannot_replace_existing_spend() {
    let root = crate::storage::tests::temp_root("colab-existing-spend");
    let profile = root.join("qwen4-abliterated-colab-l4-warm");
    fs::create_dir_all(&profile).unwrap();
    fs::write(root.join("colab_balance.json"), br#"{"balance_cu":2974}"#).unwrap();
    let runner = MockProcessRunner::new(Ok(ColabCommandOutput::default()));
    let ctrl: Arc<dyn ColabController> = Arc::new(LocalColabController::new(
        &root,
        root.join("toggles.json"),
        runner.clone(),
    ));
    ctrl.update_settings(&ColabSettingsRequest {
        per_runtime_cu_cap: None,
        max_concurrent_runtimes: None,
        daily_cu_cap: Some(100.0),
        always_active: None,
    })
    .unwrap();
    // An empty profile is fresh until a marker appears, even after preflight.
    assert!(ctrl.check_start_budget(&ctrl.status().unwrap()).is_ok());
    fs::write(profile.join("api_key.txt"), b"").unwrap();
    assert_start_refused(&ctrl, ColabError::CuBudgetUnknown);

    let budget = profile.join("budget.json");
    for contents in [
        r#"{"spent":1,"active":null}"#,
        r#"{"spent":1,"active":null,"daily_date":"2020-01-01"}"#,
        r#"{"spent":-1,"active":null}"#,
        "{broken",
    ] {
        fs::write(&budget, contents).unwrap();
        assert_start_refused(&ctrl, ColabError::CuBudgetUnknown);
    }
    let today = Utc::now().date_naive().to_string();
    for damaged in [
        json!({"spent":1,"daily_date":today,"daily_spent":1}),
        json!({"spent":1,"active":false,"daily_date":today,"daily_spent":1}),
        json!({"spent":1,"active":null,"daily_date":today,"daily_spent":1,"extra":0}),
        json!({"spent":1,"active":null,"daily_date":null,"daily_spent":1}),
        json!({"spent":1,"active":null,"daily_date":today,"daily_spent":null}),
    ] {
        fs::write(&budget, damaged.to_string()).unwrap();
        let status = ctrl.status().unwrap();
        assert_eq!(status.settled_cu, None);
        assert_eq!(status.daily_settled_cu, None);
        assert_start_refused(&ctrl, ColabError::CuBudgetUnknown);
    }
    fs::write(
        &budget,
        json!({"spent":150,"active":null,"daily_date":today,"daily_spent":100}).to_string(),
    )
    .unwrap();
    assert_start_refused(
        &ctrl,
        ColabError::CuCapReached {
            settled_cu: 100.0,
            cap_cu: 100.0,
        },
    );
    fs::write(
        &budget,
        json!({"spent":150,"active":null,"daily_date":today,"daily_spent":10}).to_string(),
    )
    .unwrap();
    assert!(ctrl.check_start_budget(&ctrl.status().unwrap()).is_ok());
    // A healthy L4 ledger cannot mask damage on another tier.
    let h100 = root.join("qwen4-colab-h100-warm");
    fs::create_dir_all(&h100).unwrap();
    fs::write(h100.join("api_key.txt"), b"").unwrap();
    assert_start_refused(&ctrl, ColabError::CuBudgetUnknown);
    let other_budget = h100.join("budget.json");
    fs::write(
        &other_budget,
        json!({"spent":2,"daily_date":today,"daily_spent":2}).to_string(),
    )
    .unwrap();
    assert_start_refused(&ctrl, ColabError::CuBudgetUnknown);
    fs::write(
        &other_budget,
        json!({"spent":2,"active":null,"daily_date":today,"daily_spent":2}).to_string(),
    )
    .unwrap();
    let repaired = ctrl.status().unwrap();
    assert_eq!(repaired.settled_cu, Some(152.0));
    assert_eq!(repaired.daily_settled_cu, Some(12.0));
    assert!(ctrl.check_start_budget(&repaired).is_ok());

    let other = root.join("qwen4-colab-warm");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("last-result.json"), "{broken").unwrap();
    assert_start_refused(&ctrl, ColabError::CuBudgetUnknown);
    assert!(runner.calls.lock().unwrap().is_empty());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn local_colab_controller_missing_and_corrupt_files_fail_closed_never_zero() {
    let root = crate::storage::tests::temp_root("fw-local-colab-fail-closed");
    let fw_dir = root.join("fw");
    let toggles_path = fw_dir.join("personal-live").join("toggles.json");
    fs::create_dir_all(toggles_path.parent().unwrap()).unwrap();
    let runner = MockProcessRunner::new(Ok(ColabCommandOutput::default()));
    let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner.clone());

    // 1. Missing profile ledgers -> settled_cu is None (never 0.0), start fails closed.
    let st = ctrl.status().unwrap();
    assert_eq!(st.status, ColabRuntimeState::Unknown);
    assert_eq!(st.settled_cu, None);
    assert_eq!(st.daily_cu_cap, Some(DEFAULT_COLAB_DAILY_CU_CAP));
    assert_eq!(st.cap_cu, Some(DEFAULT_COLAB_DAILY_CU_CAP));
    assert!(!st.always_active);
    assert_eq!(
        ctrl.start(&ColabStartRequest::default()),
        Err(ColabError::CuBudgetUnknown)
    );
    assert!(runner.calls.lock().unwrap().is_empty());

    // 2. Corrupt budget.json alongside valid profile -> entire CU scan fails closed.
    let t4_dir = fw_dir.join("qwen4-abliterated-colab-t4-warm");
    let l4_dir = fw_dir.join("qwen4-abliterated-colab-l4-warm");
    fs::create_dir_all(&t4_dir).unwrap();
    fs::create_dir_all(&l4_dir).unwrap();
    fs::write(
        t4_dir.join("budget.json"),
        r#"{"spent": 2.5, "active": null}"#,
    )
    .unwrap();
    fs::write(l4_dir.join("budget.json"), "{corrupt-json").unwrap();

    let corrupt_st = ctrl.status().unwrap();
    assert_eq!(corrupt_st.status, ColabRuntimeState::Unknown);
    assert_eq!(corrupt_st.settled_cu, None);
    assert_eq!(
        ctrl.start(&ColabStartRequest::default()),
        Err(ColabError::CuBudgetUnknown)
    );
    assert!(runner.calls.lock().unwrap().is_empty());

    // 3. Negative spent -> fails closed.
    fs::write(
        l4_dir.join("budget.json"),
        r#"{"spent": -1.0, "active": null}"#,
    )
    .unwrap();
    assert_eq!(ctrl.status().unwrap().settled_cu, None);

    // 4. Corrupt toggles.json -> daily_cu_cap & cap_cu become None; update_settings refuses overwrite.
    fs::remove_file(l4_dir.join("budget.json")).unwrap();
    fs::create_dir_all(toggles_path.parent().unwrap()).unwrap();
    fs::write(&toggles_path, "{corrupt").unwrap();
    let bad_tog_st = ctrl.status().unwrap();
    assert_eq!(bad_tog_st.daily_cu_cap, None);
    assert_eq!(bad_tog_st.cap_cu, None);
    assert!(matches!(
        ctrl.update_settings(&ColabSettingsRequest {
            per_runtime_cu_cap: None,
            max_concurrent_runtimes: None,
            always_active: Some(true),
            daily_cu_cap: None,
        }),
        Err(ColabError::Unavailable(_))
    ));
    assert_eq!(fs::read_to_string(&toggles_path).unwrap(), "{corrupt");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn local_colab_controller_scans_profiles_and_persists_toggles_atomically() {
    let root = crate::storage::tests::temp_root("fw-local-colab-scan");
    let fw_dir = root.join("fw");
    let toggles_path = fw_dir.join("personal-live").join("toggles.json");
    fs::create_dir_all(toggles_path.parent().unwrap()).unwrap();
    // Pre-populate toggles.json with sibling keys that must be preserved.
    fs::write(
        &toggles_path,
        serde_json::to_vec_pretty(&json!({
            "grid_layout": ["ov-composer"],
            "provider_pacing": {
                "claude": { "mode": "auto", "daily_cu_cap": 200 },
                "colab": { "mode": "burn", "always_active": false, "daily_cu_cap": 150.0 }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let legacy_dir = fw_dir.join("qwen4-colab-warm");
    let a100_dir = fw_dir.join("qwen4-abliterated-colab-a100-warm");
    fs::create_dir_all(&legacy_dir).unwrap();
    fs::create_dir_all(&a100_dir).unwrap();
    fs::write(
        legacy_dir.join("budget.json"),
        r#"{"spent": 10.25, "active": null}"#,
    )
    .unwrap();
    fs::write(
            legacy_dir.join("last-result.json"),
            r#"{"status": "stopped", "model": "qwen4-35b-ud-iq4-xs", "cap_cu": 200.0, "settled_cu": 10.25, "idle_timeout_s": 3600}"#,
        )
        .unwrap();
    fs::write(
        a100_dir.join("budget.json"),
        r#"{"spent": 4.75, "active": {"session": "qwen4-ablit-a100-1"}}"#,
    )
    .unwrap();

    let runner = MockProcessRunner::new(Ok(ColabCommandOutput::default()));
    let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner);

    let st = ctrl.status().unwrap();
    assert_eq!(st.status, ColabRuntimeState::Running);
    assert_eq!(st.gpu_tier, Some(GpuTier::A100));
    assert!((st.settled_cu.unwrap() - 15.0).abs() < 1e-9);
    assert_eq!(st.daily_cu_cap, Some(150.0));
    assert_eq!(st.cap_cu, Some(150.0));
    assert!(!st.always_active);

    // Update daily_cu_cap + always_active and verify sibling keys remain intact.
    let updated = ctrl
        .update_settings(&ColabSettingsRequest {
            per_runtime_cu_cap: None,
            max_concurrent_runtimes: None,
            always_active: Some(true),
            daily_cu_cap: Some(325.5),
        })
        .unwrap();
    assert!(updated.always_active);
    assert_eq!(updated.daily_cu_cap, Some(325.5));
    assert_eq!(updated.cap_cu, Some(325.5));

    let saved: Value =
        serde_json::from_slice(&fs::read(&toggles_path).unwrap()).expect("valid toggles JSON");
    let store = ToggleStore::new(toggles_path.parent().unwrap());
    let state = store.load().unwrap();
    assert_eq!(state.persisted_revision, 1);
    assert!(state.provider_pacing["colab"].always_active);
    let patch = serde_json::from_value(json!({
        "provider_pacing":{"colab":{"always_active":false}}
    }))
    .unwrap();
    store.apply_patch(&patch, state.updated_at_ms).unwrap();
    assert!(!ctrl.status().unwrap().always_active);
    assert_eq!(ctrl.status().unwrap().daily_cu_cap, Some(325.5));
    let legacy = serde_json::from_value(json!({
        "providers": {"colab": {"always_active": true, "daily_cu_cap": 125.0}}
    }))
    .unwrap();
    let updated = store.apply_patch(&legacy, state.updated_at_ms).unwrap();
    assert_eq!(updated.provider_pacing["colab"].daily_cu_cap, Some(125.0));
    assert!(ctrl.status().unwrap().always_active);
    let clear = serde_json::from_value(json!({"provider_pacing": {"colab": null}})).unwrap();
    let cleared = store.apply_patch(&clear, state.updated_at_ms).unwrap();
    assert!(!cleared.providers["colab"].always_active);
    assert!(!ctrl.status().unwrap().always_active);
    assert_eq!(saved["grid_layout"], json!(["ov-composer"]));
    assert_eq!(saved["provider_pacing"]["claude"]["mode"], "auto");
    assert_eq!(saved["provider_pacing"]["colab"]["mode"], "burn");
    assert_eq!(saved["provider_pacing"]["colab"]["always_active"], true);
    assert_eq!(saved["provider_pacing"]["colab"]["daily_cu_cap"], 325.5);

    // Reject daily_cu_cap outside 1..=3000.
    for bad_cap in [0.5, 0.0, -10.0, 3000.1, f64::NAN] {
        assert!(matches!(
            ctrl.update_settings(&ColabSettingsRequest {
                per_runtime_cu_cap: None,
                max_concurrent_runtimes: None,
                always_active: None,
                daily_cu_cap: Some(bad_cap),
            }),
            Err(ColabError::InvalidRequest(_))
        ));
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn local_colab_controller_start_stop_enforces_cu_cap_and_allowlisted_commands() {
    let root = crate::storage::tests::temp_root("fw-local-colab-exec");
    let fw_dir = root.join("fw");
    let state_dir = fw_dir.join("personal-live");
    fs::create_dir_all(&state_dir).unwrap();
    let toggles_path = state_dir.join("toggles.json");
    let h100_dir = fw_dir.join("qwen4-abliterated-colab-h100-warm");
    fs::create_dir_all(&h100_dir).unwrap();
    fs::write(fw_dir.join("colab_balance.json"), br#"{"balance_cu":2974}"#).unwrap();
    let today_str = chrono::Utc::now().format("%Y-%m-%d").to_string();
    fs::write(
        h100_dir.join("budget.json"),
        format!(
            r#"{{"spent": 20.0, "daily_date": "{today_str}", "daily_spent": 20.0, "active": null}}"#
        ),
    )
    .unwrap();
    fs::write(
            h100_dir.join("last-result.json"),
            r#"{"status": "stopped", "model": "qwen4-35b-abliterated-ud-iq4-xs", "cap_cu": 20.0, "settled_cu": 20.0, "idle_timeout_s": 3600}"#,
        )
        .unwrap();

    let runner = MockProcessRunner::new(Ok(ColabCommandOutput {
        exit_code: Some(0),
        stdout:
            r#"{"status":"ready","model":"qwen4-35b-abliterated-ud-iq4-xs","idle_timeout_s":3600}"#
                .into(),
        stderr: String::new(),
    }));
    let ctrl = Arc::new(LocalColabController::new(
        &fw_dir,
        &toggles_path,
        runner.clone(),
    ));

    // 1. A positive balance cannot override the profile cap.
    let route_ctrl: Arc<dyn ColabController> = ctrl.clone();
    assert_start_refused(
        &route_ctrl,
        ColabError::CuCapReached {
            settled_cu: 20.0,
            cap_cu: 20.0,
        },
    );
    assert!(runner.calls.lock().unwrap().is_empty());

    // 2. Raise daily_cu_cap to 100.0 -> start invokes allowlisted python command.
    ctrl.update_settings(&ColabSettingsRequest {
        per_runtime_cu_cap: None,
        max_concurrent_runtimes: None,
        always_active: None,
        daily_cu_cap: Some(100.0),
    })
    .unwrap();
    let started = ctrl
        .start(&ColabStartRequest {
            tier: Some(GpuTier::G4),
            project: Some("qwen4-abliterated/g4".into()),
        })
        .unwrap();
    assert_eq!(started.status, ColabRuntimeState::Starting);
    assert_eq!(started.gpu_tier, Some(GpuTier::G4));
    wait_until(|| !ctrl.is_in_flight() && runner.calls.lock().unwrap().len() == 1);

    // 3. Stop invokes allowlisted stop command.
    *runner.next_output.lock().unwrap() = Ok(ColabCommandOutput {
        exit_code: Some(0),
        stdout: r#"{"status":"stopped"}"#.into(),
        stderr: String::new(),
    });
    let stopped = ctrl.stop().unwrap();
    assert_eq!(stopped.status, ColabRuntimeState::Stopping);
    wait_until(|| !ctrl.is_in_flight() && runner.calls.lock().unwrap().len() == 2);

    let calls = runner.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].action, ColabAction::Start);
    assert_eq!(calls[0].profile, "g4-abliterated");
    assert_eq!(calls[0].args[0..3], ["-I", "-X", "utf8"]);
    assert!(calls[0].args[3].ends_with("qwen4_colab_warm_server.py"));
    assert_eq!(
        calls[0].args[4..7],
        ["start", "--profile", "g4-abliterated"]
    );
    assert_eq!(calls[1].action, ColabAction::Stop);
    assert_eq!(
        calls[1].args[4..7],
        ["stop", "--profile", "h100-abliterated"]
    );

    // 4. StdColabProcessRunner rejects non-allowlisted shells / batch scripts.
    let std_runner = StdColabProcessRunner;
    for bad_prog in [
        "cmd.exe",
        "powershell",
        "sh",
        "C:\\evil\\run.bat",
        "python.cmd",
    ] {
        let bad_spec = ColabCommandSpec {
            program: bad_prog.into(),
            args: calls[0].args.clone(),
            action: ColabAction::Start,
            profile: "g4-abliterated",
            tier: GpuTier::G4,
        };
        assert!(matches!(
            std_runner.run(&bad_spec),
            Err(ColabError::InvalidRequest(_))
        ));
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn local_colab_controller_rejects_redirected_fw_dir() {
    let fx = crate::storage::tests::RedirectFixture::new("fw-colab-reparse");
    let toggles_path = fx.root.join("toggles.json");
    let runner = MockProcessRunner::new(Ok(ColabCommandOutput::default()));
    let ctrl = LocalColabController::new(&fx.link, &toggles_path, runner);
    let st = ctrl.status().unwrap();
    assert_eq!(st.status, ColabRuntimeState::Unknown);
    assert_eq!(st.settled_cu, None);
    assert_eq!(
        ctrl.start(&ColabStartRequest::default()),
        Err(ColabError::CuBudgetUnknown)
    );
}

#[test]
fn check_cu_cap_distinguishes_lifetime_settled_from_daily_cap() {
    let base = ColabStatus {
        fleet: None,
        status: ColabRuntimeState::Stopped,
        gpu_tier: Some(GpuTier::L4),
        model: Some("qwen4-35b".into()),
        settled_cu: Some(1709.4),
        daily_settled_cu: Some(10.0),
        cap_cu: Some(500.0),
        daily_cu_cap: Some(500.0),
        idle_timeout_s: Some(3600),
        always_active: true,
        lock_held: false,
        per_runtime_cu_cap: None,
        last_error: None,
    };
    assert!(check_cu_cap(&base).is_ok());

    let unknown_daily = ColabStatus {
        daily_settled_cu: None,
        ..base.clone()
    };
    assert_eq!(
        check_cu_cap(&unknown_daily),
        Err(ColabError::CuBudgetUnknown)
    );

    let daily_at_cap = ColabStatus {
        daily_settled_cu: Some(500.0),
        ..base
    };
    assert_eq!(
        check_cu_cap(&daily_at_cap),
        Err(ColabError::CuCapReached {
            settled_cu: 500.0,
            cap_cu: 500.0,
        })
    );
}

#[test]
fn local_colab_controller_daily_ledger_fails_closed_on_malformed_and_resets_stale_date() {
    let root = crate::storage::tests::temp_root("fw-local-colab-daily-ledger");
    let fw_dir = root.join("fw");
    let toggles_path = fw_dir.join("personal-live").join("toggles.json");
    fs::create_dir_all(toggles_path.parent().unwrap()).unwrap();
    let l4_dir = fw_dir.join("qwen4-abliterated-colab-l4-warm");
    fs::create_dir_all(&l4_dir).unwrap();
    let runner = MockProcessRunner::new(Ok(ColabCommandOutput::default()));
    let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner);

    // Malformed daily_spent -> fail closed (CuBudgetUnknown).
    let today_str = chrono::Utc::now().format("%Y-%m-%d").to_string();
    fs::write(
        l4_dir.join("budget.json"),
        format!(
            r#"{{"spent": 50.0, "daily_date": "{today_str}", "daily_spent": -5.0, "active": null}}"#
        ),
    )
    .unwrap();
    let st_bad_spent = ctrl.status().unwrap();
    assert_eq!(st_bad_spent.settled_cu, None);
    assert_eq!(st_bad_spent.daily_settled_cu, None);
    assert_eq!(
        ctrl.start(&ColabStartRequest::default()),
        Err(ColabError::CuBudgetUnknown)
    );

    // Malformed daily_date -> fail closed (CuBudgetUnknown).
    fs::write(
        l4_dir.join("budget.json"),
        r#"{"spent": 50.0, "daily_date": "not-a-date", "daily_spent": 5.0, "active": null}"#,
    )
    .unwrap();
    assert_eq!(
        ctrl.start(&ColabStartRequest::default()),
        Err(ColabError::CuBudgetUnknown)
    );

    // Stale daily_date (yesterday) -> counts as 0.0 today.
    let yesterday_str = (chrono::Utc::now().date_naive() - chrono::Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    fs::write(
            l4_dir.join("budget.json"),
            format!(r#"{{"spent": 1709.4, "daily_date": "{yesterday_str}", "daily_spent": 499.0, "active": null}}"#),
        )
        .unwrap();
    let st_stale = ctrl.status().unwrap();
    assert_eq!(st_stale.settled_cu, Some(1709.4));
    assert_eq!(st_stale.daily_settled_cu, Some(0.0));
    assert!(check_cu_cap(&st_stale).is_ok());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn verify_only_requires_fresh_idle_evidence_and_never_stops() {
    struct Probe(Option<f64>);
    impl ColabProcessRunner for Probe {
        fn idle_balance(&self, _: &str) -> Option<f64> {
            self.0
        }
        fn run(&self, _: &ColabCommandSpec) -> Result<ColabCommandOutput, ColabError> {
            panic!("verification must not stop anything")
        }
    }
    let root = crate::storage::tests::temp_root("colab-idle");
    let (s, p) = empty_snap();
    for (balance, expected) in [
        (None, 503),
        (Some(f64::NAN), 503),
        (Some(-1.0), 503),
        (Some(8.5), 200),
    ] {
        let ctrl: Arc<dyn ColabController> = Arc::new(LocalColabController::new(
            &root,
            root.join("toggles.json"),
            Arc::new(Probe(balance)),
        ));
        let post = |body: &str| {
            route_with_colab(
                &req_bytes(
                    "POST",
                    COLAB_STOP_PATH,
                    Some(&format!("Bearer {TEST_TOKEN}")),
                    body,
                ),
                &Snapshot {
                    status: &s.clone().into(),
                    providers: &p,
                },
                Some(&ctrl),
                Some(&test_token()),
                Utc::now(),
            )
        };
        assert_eq!(post(r#"{"verify_only":false}"#).status, 400);
        assert_eq!(post(r#"{"verify_only":true,"force":true}"#).status, 400);
        let reply = post(r#"{"verify_only":true}"#);
        assert_eq!(reply.status, expected);
        if expected == 200 {
            assert_eq!(
                parse_body(&reply),
                json!({"teardown_verified":true,"sessions":0,"active_assignments":0,"cu_per_hour":0})
            );
        }
    }
}
