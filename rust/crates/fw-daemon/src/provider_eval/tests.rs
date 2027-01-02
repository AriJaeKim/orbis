use super::*;
use crate::{
    http::{BearerToken, Snapshot, route_with_provider_eval},
    storage::tests::temp_root,
};
use chrono::TimeZone;
use std::fs;

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 5, 0, 0).unwrap()
}

struct MockProbeRunner {
    ping: ProbeOutcome,
    json: ProbeOutcome,
    coding: ProbeOutcome,
}

impl ProbeRunner for MockProbeRunner {
    fn run_probe(&self, req: &ProbeRequest) -> ProbeOutcome {
        match req.kind {
            ProbeKind::LatencyLiveness => self.ping.clone(),
            ProbeKind::JsonToolSchema => self.json.clone(),
            ProbeKind::CodingReasoning => self.coding.clone(),
        }
    }
}

fn all_pass_runner() -> Arc<dyn ProbeRunner> {
    Arc::new(MockProbeRunner {
        ping: ProbeOutcome {
            reachable: true,
            latency_ms: Some(42),
            response_text: Some("pong".into()),
            error: None,
        },
        json: ProbeOutcome {
            reachable: true,
            latency_ms: Some(85),
            response_text: Some(r#"{"tool":"read_file","args":{"path":"README.md"}}"#.into()),
            error: None,
        },
        coding: ProbeOutcome {
            reachable: true,
            latency_ms: Some(120),
            response_text: Some(
                "fn add(a: i32, b: i32) -> i32 { return a + b; } // because sum".into(),
            ),
            error: None,
        },
    })
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = temp_root(&format!("provider_eval_{name}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn estop_blocks_direct_smoke_eval_before_probe_or_write() {
    struct Never;
    impl ProbeRunner for Never {
        fn run_probe(&self, _: &ProbeRequest) -> ProbeOutcome {
            panic!("unexpected probe");
        }
    }
    let root = crate::storage::tests::TempDir::new("eval-estop");
    let store = ProviderEvalStore::with_runner(root.path(), Arc::new(Never));
    crate::estop::engage(root.path(), None, fixed_now()).unwrap();
    for skip in [false, true] {
        let req = SmokeEvalRequest { provider: "demo".into(), model: "local".into(), skip };
        assert!(matches!(store.run_smoke_eval(&req, 1), Err(ProviderEvalError::EstopActive)));
    }
    assert!(!root.path().join(PROVIDER_CAPABILITIES_FILE_NAME).exists());
    crate::estop::clear(root.path()).unwrap();
}

#[test]
fn smoke_eval_all_pass_scores_one_and_persists_atomically() {
    let dir = temp_dir("all_pass");
    let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());
    let profile = store
        .run_smoke_eval(
            &SmokeEvalRequest {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                skip: false,
            },
            1_700_000_000_000,
        )
        .unwrap();

    assert_eq!(profile.provider, "anthropic");
    assert_eq!(profile.model, "claude-sonnet-4");
    assert_eq!(profile.latency_ms, Some(120));
    assert!((profile.json_tool_score - 1.0).abs() < 1e-9);
    assert!((profile.coding_score - 1.0).abs() < 1e-9);
    assert!((profile.reasoning_score - 1.0).abs() < 1e-9);
    assert!((profile.overall_score - 1.0).abs() < 1e-9);
    assert_eq!(profile.benchmark_source, BenchmarkSource::SmokeEval);

    let reloaded = store.list_profiles(Some("anthropic"), None).unwrap();
    assert_eq!(reloaded.len(), 1);
    assert_eq!(reloaded[0], profile);
}

#[test]
fn smoke_eval_partial_json_fail_and_unreachable_fail() {
    let dir = temp_dir("partial_and_unreachable");
    let partial_runner = Arc::new(MockProbeRunner {
        ping: ProbeOutcome {
            reachable: true,
            latency_ms: Some(50),
            response_text: Some("ok".into()),
            error: None,
        },
        json: ProbeOutcome {
            reachable: true,
            latency_ms: Some(60),
            response_text: Some(r#"{"hello":"world"}"#.into()),
            error: None,
        },
        coding: ProbeOutcome {
            reachable: true,
            latency_ms: Some(70),
            response_text: Some("short".into()),
            error: None,
        },
    });
    let store = ProviderEvalStore::with_runner(&dir, partial_runner);
    let partial = store
        .run_smoke_eval(
            &SmokeEvalRequest {
                provider: "local_llm".into(),
                model: "qwen4".into(),
                skip: false,
            },
            1000,
        )
        .unwrap();
    assert!((partial.json_tool_score - JSON_PROBE_PARTIAL_SCORE).abs() < 1e-9);
    assert!((partial.coding_score - CODING_PROBE_PARTIAL_SCORE).abs() < 1e-9);
    assert!((partial.reasoning_score - REASONING_PROBE_PARTIAL_SCORE).abs() < 1e-9);

    let unreachable_sub_probes_runner = Arc::new(MockProbeRunner {
        ping: ProbeOutcome {
            reachable: true,
            latency_ms: Some(40),
            response_text: Some("ok".into()),
            error: None,
        },
        json: ProbeOutcome {
            reachable: false,
            latency_ms: None,
            response_text: None,
            error: Some("timeout".into()),
        },
        coding: ProbeOutcome {
            reachable: false,
            latency_ms: None,
            response_text: None,
            error: Some("timeout".into()),
        },
    });
    let sub_fail_store = ProviderEvalStore::with_runner(&dir, unreachable_sub_probes_runner);
    let failed = sub_fail_store
        .run_smoke_eval(
            &SmokeEvalRequest {
                provider: "offline_llm".into(),
                model: "missing-model".into(),
                skip: false,
            },
            2000,
        )
        .unwrap();
    assert!((failed.json_tool_score - 0.0).abs() < 1e-9);
    assert!((failed.coding_score - 0.0).abs() < 1e-9);
    assert!((failed.reasoning_score - 0.0).abs() < 1e-9);
    assert!((failed.overall_score - 0.0).abs() < 1e-9);

    let unreachable_store = ProviderEvalStore::new(&dir);
    let err = unreachable_store
        .run_smoke_eval(
            &SmokeEvalRequest {
                provider: "offline_llm".into(),
                model: "missing-model".into(),
                skip: false,
            },
            3000,
        )
        .unwrap_err();
    assert_eq!(err, ProviderEvalError::ProbeUnavailable);
}

#[test]
fn outcome_auto_adjustment_updates_scores_within_bounds() {
    let dir = temp_dir("outcome_adjust");
    let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());

    // Start from a skipped 0.5 baseline.
    let skipped = store
        .run_smoke_eval(
            &SmokeEvalRequest {
                provider: "openai".into(),
                model: "gpt-5".into(),
                skip: true,
            },
            100,
        )
        .unwrap();
    assert!((skipped.overall_score - 0.5).abs() < 1e-9);

    // Pass raises coding_score toward 1.0.
    let after_pass = store
        .record_outcome(
            &RecordOutcomeRequest {
                provider: "openai".into(),
                model: "gpt-5".into(),
                category: Some("coding".into()),
                outcome: TaskOutcome::Pass,
                latency_ms: Some(250),
            },
            200,
        )
        .unwrap();
    assert!(after_pass.coding_score > 0.5);
    assert_eq!(after_pass.pass_count, 1);
    assert_eq!(after_pass.benchmark_source, BenchmarkSource::OutcomeAdjusted);
    assert!(after_pass.overall_score <= SCORE_MAX && after_pass.overall_score >= SCORE_MIN);

    // Fail lowers coding_score toward 0.0.
    let after_fail = store
        .record_outcome(
            &RecordOutcomeRequest {
                provider: "openai".into(),
                model: "gpt-5".into(),
                category: Some("coding".into()),
                outcome: TaskOutcome::Fail,
                latency_ms: Some(400),
            },
            300,
        )
        .unwrap();
    assert!(after_fail.coding_score < after_pass.coding_score);
    assert_eq!(after_fail.fail_count, 1);

    // Revise pulls toward 0.4.
    let after_revise = store
        .record_outcome(
            &RecordOutcomeRequest {
                provider: "openai".into(),
                model: "gpt-5".into(),
                category: None,
                outcome: TaskOutcome::Revise,
                latency_ms: None,
            },
            400,
        )
        .unwrap();
    assert_eq!(after_revise.revise_count, 1);
    assert!((SCORE_MIN..=SCORE_MAX).contains(&after_revise.overall_score));
}

#[test]
fn corrupt_store_fails_closed_without_overwriting() {
    let dir = temp_dir("corrupt_fail_closed");
    let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());
    let corrupt = b"{not valid json!!!";
    fs::write(store.capabilities_path(), corrupt).unwrap();

    let err = store.load_profiles().unwrap_err();
    assert_eq!(err, ProviderEvalError::StoreUnavailable);

    let write_err = store
        .run_smoke_eval(
            &SmokeEvalRequest {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                skip: false,
            },
            1000,
        )
        .unwrap_err();
    assert_eq!(write_err, ProviderEvalError::StoreUnavailable);
    assert_eq!(fs::read(store.capabilities_path()).unwrap(), corrupt);
}

#[test]
fn rejects_invalid_ids_and_non_finite_scores() {
    let dir = temp_dir("invalid_ids");
    let store = ProviderEvalStore::new(&dir);

    assert!(matches!(
        store.run_smoke_eval(
            &SmokeEvalRequest {
                provider: "../bad".into(),
                model: "m".into(),
                skip: true,
            },
            1,
        ),
        Err(ProviderEvalError::InvalidInput("invalid_provider_id"))
    ));

    let bad_profile = ProviderCapabilityProfile {
        provider: "anthropic".into(),
        model: "claude-sonnet-4".into(),
        latency_ms: Some(10),
        json_tool_score: f64::NAN,
        coding_score: 0.5,
        reasoning_score: 0.5,
        overall_score: 0.5,
        benchmark_source: BenchmarkSource::Manual,
        evaluated_at_ms: 1,
        pass_count: 0,
        revise_count: 0,
        fail_count: 0,
    };
    assert_eq!(
        bad_profile.validate(),
        Err(ProviderEvalError::InvalidInput("invalid_score"))
    );

    let inf_profile = ProviderCapabilityProfile {
        overall_score: f64::INFINITY,
        json_tool_score: 0.5,
        ..bad_profile
    };
    assert_eq!(
        inf_profile.validate(),
        Err(ProviderEvalError::InvalidInput("invalid_score"))
    );
}

#[test]
fn http_routes_auth_methods_validation_and_roundtrip() {
    let dir = temp_dir("http_roundtrip");
    let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let st = json!({"snapshot_at": "2026-12-10T05:00:00Z"});
    let pr = json!({});
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let now = fixed_now();

    // Missing auth -> 401
    let unauth = route_with_provider_eval(
        b"GET /v1/providers/capabilities HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(unauth.status, 401);

    // Wrong method -> 405 + Allow
    let bad_method = route_with_provider_eval(
        b"DELETE /v1/providers/eval HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n",
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(bad_method.status, 405);
    assert!(
        bad_method
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("Allow") && v == "POST")
    );

    // POST /v1/providers/eval -> 200
    let eval_body = br#"{"provider":"anthropic","model":"claude-sonnet-4","skip":false}"#;
    let eval_req = format!(
        "POST /v1/providers/eval HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        eval_body.len()
    );
    let mut raw_eval = eval_req.into_bytes();
    raw_eval.extend_from_slice(eval_body);
    let eval_resp = route_with_provider_eval(&raw_eval, &snap, Some(&store), Some(&token), now);
    assert_eq!(eval_resp.status, 200);

    // POST /v1/providers/outcome -> 200
    let outcome_body =
        br#"{"provider":"anthropic","model":"claude-sonnet-4","category":"coding","outcome":"pass","latency_ms":100}"#;
    let outcome_req = format!(
        "POST /v1/providers/outcome HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        outcome_body.len()
    );
    let mut raw_outcome = outcome_req.into_bytes();
    raw_outcome.extend_from_slice(outcome_body);
    let outcome_resp =
        route_with_provider_eval(&raw_outcome, &snap, Some(&store), Some(&token), now);
    assert_eq!(outcome_resp.status, 200);

    // GET & HEAD /v1/providers/capabilities -> 200
    let get_resp = route_with_provider_eval(
        b"GET /v1/providers/capabilities HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n",
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(get_resp.status, 200);
    let parsed: Value = serde_json::from_slice(&get_resp.body).unwrap();
    assert_eq!(parsed["profiles"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["profiles"][0]["pass_count"], 1);

    let head_resp = route_with_provider_eval(
        b"HEAD /v1/providers/capabilities HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n",
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(head_resp.status, 200);
    assert!(head_resp.body.is_empty());

    // Corrupt file -> 503 fail-closed
    fs::write(store.capabilities_path(), b"{corrupt").unwrap();
    let corrupt_resp = route_with_provider_eval(
        b"GET /v1/providers/capabilities HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n",
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(corrupt_resp.status, 503);
}

#[test]
fn unreachable_liveness_probe_returns_503_and_preserves_existing_profile() {
    let dir = temp_dir("unreachable_preserves");
    let pass_store = ProviderEvalStore::with_runner(&dir, all_pass_runner());
    let initial = pass_store
        .run_smoke_eval(
            &SmokeEvalRequest {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                skip: false,
            },
            1_000,
        )
        .unwrap();
    assert!(initial.overall_score > 0.9);
    let initial_bytes = fs::read(pass_store.capabilities_path()).unwrap();

    // Direct store call with default UnavailableProbeRunner returns ProbeUnavailable.
    let unreachable_store = ProviderEvalStore::new(&dir);
    let err = unreachable_store
        .run_smoke_eval(
            &SmokeEvalRequest {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                skip: false,
            },
            2_000,
        )
        .unwrap_err();
    assert_eq!(err, ProviderEvalError::ProbeUnavailable);

    // HTTP POST /v1/providers/eval with unreachable liveness probe returns 503 probe_unavailable.
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let st = json!({"snapshot_at": "2026-12-10T05:00:00Z"});
    let pr = json!({});
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let eval_body = br#"{"provider":"anthropic","model":"claude-sonnet-4","skip":false}"#;
    let eval_req = format!(
        "POST /v1/providers/eval HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        eval_body.len()
    );
    let mut raw_eval = eval_req.into_bytes();
    raw_eval.extend_from_slice(eval_body);
    let resp = route_with_provider_eval(
        &raw_eval,
        &snap,
        Some(&unreachable_store),
        Some(&token),
        fixed_now(),
    );
    assert_eq!(resp.status, 503);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["error"]["code"], "probe_unavailable");

    // Stored profile and file bytes remain completely unchanged.
    let profiles = unreachable_store
        .list_profiles(Some("anthropic"), Some("claude-sonnet-4"))
        .unwrap();
    assert_eq!(profiles, vec![initial]);
    assert_eq!(
        fs::read(unreachable_store.capabilities_path()).unwrap(),
        initial_bytes
    );
}

#[test]
fn skip_eval_preserves_existing_profile_and_creates_baseline_when_missing() {
    let dir = temp_dir("skip_preserves");
    let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());

    // Creating a brand-new profile with skip: true initializes the 0.5 Manual baseline.
    let baseline = store
        .run_smoke_eval(
            &SmokeEvalRequest {
                provider: "openai".into(),
                model: "gpt-5-new".into(),
                skip: true,
            },
            100,
        )
        .unwrap();
    assert_eq!(baseline.benchmark_source, BenchmarkSource::Manual);
    assert!((baseline.overall_score - SKIP_DEFAULT_SCORE).abs() < 1e-9);

    // Evaluate and record an outcome for another model so it has learned scores.
    store
        .run_smoke_eval(
            &SmokeEvalRequest {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                skip: false,
            },
            200,
        )
        .unwrap();
    let learned = store
        .record_outcome(
            &RecordOutcomeRequest {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                category: Some("coding".into()),
                outcome: TaskOutcome::Pass,
                latency_ms: Some(90),
            },
            300,
        )
        .unwrap();
    assert_eq!(learned.benchmark_source, BenchmarkSource::OutcomeAdjusted);
    assert_eq!(learned.pass_count, 1);
    let bytes_before_skip = fs::read(store.capabilities_path()).unwrap();

    // Calling skip: true for an existing profile leaves it completely unchanged.
    let skipped_existing = store
        .run_smoke_eval(
            &SmokeEvalRequest {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                skip: true,
            },
            400,
        )
        .unwrap();
    assert_eq!(skipped_existing, learned);
    assert_eq!(fs::read(store.capabilities_path()).unwrap(), bytes_before_skip);
}

#[test]
fn denied_model_in_persisted_store_does_not_brick_load() {
    let dir = temp_dir("denied_in_store");
    let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());

    // Simulate a previously persisted profile whose model was later added to FORBIDDEN_MODELS.
    let denied_model = crate::dispatch_eval::FORBIDDEN_MODELS[0];
    let mut persisted = ProviderCapabilitiesFile::default();
    persisted.profiles.insert(
        profile_key("antigravity", denied_model),
        ProviderCapabilityProfile {
            provider: "antigravity".into(),
            model: denied_model.into(),
            latency_ms: Some(150),
            json_tool_score: 0.8,
            coding_score: 0.8,
            reasoning_score: 0.8,
            overall_score: 0.8,
            benchmark_source: BenchmarkSource::SmokeEval,
            evaluated_at_ms: 500,
            pass_count: 1,
            revise_count: 0,
            fail_count: 0,
        },
    );
    persisted.updated_at_ms = 500;
    fs::write(
        store.capabilities_path(),
        serde_json::to_vec_pretty(&persisted).unwrap(),
    )
    .unwrap();

    // Loading and listing profiles must succeed (must not fail closed with 503).
    let loaded = store.load_profiles().unwrap();
    assert_eq!(loaded.profiles.len(), 1);

    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let st = json!({"snapshot_at": "2026-12-10T05:00:00Z"});
    let pr = json!({});
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let get_resp = route_with_provider_eval(
        b"GET /v1/providers/capabilities HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n",
        &snap,
        Some(&store),
        Some(&token),
        fixed_now(),
    );
    assert_eq!(get_resp.status, 200);

    // New writes for the denied model are still rejected with 400 forbidden_model.
    let write_err = store
        .run_smoke_eval(
            &SmokeEvalRequest {
                provider: "antigravity".into(),
                model: denied_model.into(),
                skip: true,
            },
            600,
        )
        .unwrap_err();
    assert_eq!(write_err, ProviderEvalError::InvalidInput("forbidden_model"));

    // Writes for non-denied models still succeed while the legacy entry is on disk.
    let ok = store
        .run_smoke_eval(
            &SmokeEvalRequest {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                skip: true,
            },
            700,
        )
        .unwrap();
    assert_eq!(ok.model, "claude-sonnet-4");

    // Format/secret hygiene checks on load remain strict (invalid format still returns 503).
    persisted.profiles.insert(
        profile_key("antigravity", "../escape"),
        ProviderCapabilityProfile {
            provider: "antigravity".into(),
            model: "../escape".into(),
            latency_ms: Some(10),
            json_tool_score: 0.5,
            coding_score: 0.5,
            reasoning_score: 0.5,
            overall_score: 0.5,
            benchmark_source: BenchmarkSource::Manual,
            evaluated_at_ms: 800,
            pass_count: 0,
            revise_count: 0,
            fail_count: 0,
        },
    );
    fs::write(
        store.capabilities_path(),
        serde_json::to_vec_pretty(&persisted).unwrap(),
    )
    .unwrap();
    assert_eq!(
        store.load_profiles().unwrap_err(),
        ProviderEvalError::StoreUnavailable
    );
}

#[test]
fn rejects_latency_ms_above_max_bound() {
    let dir = temp_dir("latency_bound");
    let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());

    let err = store
        .record_outcome(
            &RecordOutcomeRequest {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                category: Some("coding".into()),
                outcome: TaskOutcome::Pass,
                latency_ms: Some(MAX_LATENCY_MS + 1),
            },
            100,
        )
        .unwrap_err();
    assert_eq!(err, ProviderEvalError::InvalidInput("invalid_latency_ms"));

    // HTTP route maps excess latency_ms to 400.
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let st = json!({"snapshot_at": "2026-12-10T05:00:00Z"});
    let pr = json!({});
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let outcome_body = format!(
        r#"{{"provider":"anthropic","model":"claude-sonnet-4","outcome":"pass","latency_ms":{}}}"#,
        MAX_LATENCY_MS + 1
    );
    let outcome_req = format!(
        "POST /v1/providers/outcome HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        outcome_body.len(),
        outcome_body
    );
    let resp = route_with_provider_eval(
        outcome_req.as_bytes(),
        &snap,
        Some(&store),
        Some(&token),
        fixed_now(),
    );
    assert_eq!(resp.status, 400);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["error"]["code"], "invalid_latency_ms");

    // Exact MAX_LATENCY_MS is accepted.
    let ok = store
        .record_outcome(
            &RecordOutcomeRequest {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                category: Some("coding".into()),
                outcome: TaskOutcome::Pass,
                latency_ms: Some(MAX_LATENCY_MS),
            },
            200,
        )
        .unwrap();
    assert_eq!(ok.latency_ms, Some(MAX_LATENCY_MS));

    // ProviderCapabilityProfile::validate rejects latency_ms > MAX_LATENCY_MS.
    let mut bad_profile = ok;
    bad_profile.latency_ms = Some(MAX_LATENCY_MS + 1);
    assert_eq!(
        bad_profile.validate(),
        Err(ProviderEvalError::InvalidInput("invalid_latency_ms"))
    );
}

#[test]
fn measured_zero_latency_differs_from_a_missing_timing() {
    let dir = temp_dir("zero_latency");
    let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());
    let record = |model: &str, latency_ms: Option<u64>| {
        store
            .record_outcome(
                &RecordOutcomeRequest {
                    provider: "openai".into(),
                    model: model.into(),
                    category: None,
                    outcome: TaskOutcome::Pass,
                    latency_ms,
                },
                100,
            )
            .unwrap()
            .latency_ms
    };
    assert_eq!(record("untimed", None), None);
    assert_eq!(record("instant", Some(0)), Some(0));
    // A missing timing keeps the last measurement; a measured zero is blended, not replaced.
    assert_eq!(record("instant", None), Some(0));
    let blended = record("instant", Some(1_000)).unwrap();
    assert!((1..1_000).contains(&blended), "{blended}");
    assert_eq!(record("untimed", Some(1_000)), Some(1_000));

    let skipped = store
        .run_smoke_eval(
            &SmokeEvalRequest {
                provider: "openai".into(),
                model: "skipped".into(),
                skip: true,
            },
            100,
        )
        .unwrap();
    assert_eq!(skipped.latency_ms, None);
    // Unknown is stored and served as an explicit null.
    let raw: Value = serde_json::from_slice(&fs::read(store.capabilities_path()).unwrap()).unwrap();
    assert!(raw["profiles"][profile_key("openai", "skipped")]["latency_ms"].is_null());
    assert_eq!(store.load_profiles().unwrap().schema_version, 2);
}

#[test]
fn smoke_eval_keeps_unknown_probe_timings_out_of_the_latency() {
    let probe = |latency_ms, text: &str| ProbeOutcome {
        reachable: true,
        latency_ms,
        response_text: Some(text.into()),
        error: None,
    };
    let latency = |ping, json, coding| {
        let runner = MockProbeRunner {
            ping: probe(ping, "ok"),
            json: probe(json, "{}"),
            coding: probe(coding, "ok"),
        };
        evaluate_with_runner(&runner, "openai", "gpt-5", 1)
            .unwrap()
            .latency_ms
    };
    assert_eq!(latency(None, None, None), None);
    assert_eq!(latency(Some(0), None, None), Some(0));
    assert_eq!(latency(Some(0), Some(30), None), Some(30));
}

#[test]
fn version_one_zero_latencies_load_as_unknown() {
    let dir = temp_dir("latency_migration");
    let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());
    let profile = |model: &str, latency_ms: u64| {
        json!({
            "provider": "openai", "model": model, "latency_ms": latency_ms,
            "json_tool_score": 0.5, "coding_score": 0.5, "reasoning_score": 0.5,
            "overall_score": 0.5, "benchmark_source": BenchmarkSource::Manual,
            "evaluated_at_ms": 1, "pass_count": 3, "revise_count": 0, "fail_count": 0,
        })
    };
    let write = |version: u8| {
        let file = json!({
            "schema_version": version,
            "updated_at_ms": 1,
            "profiles": {
                profile_key("openai", "zero"): profile("zero", 0),
                profile_key("openai", "timed"): profile("timed", 75),
            },
        });
        fs::write(store.capabilities_path(), serde_json::to_vec(&file).unwrap()).unwrap();
    };
    let latency = |model: &str| store.list_profiles(None, Some(model)).unwrap()[0].latency_ms;
    write(1);
    assert_eq!(latency("zero"), None);
    assert_eq!(latency("timed"), Some(75));
    write(2);
    assert_eq!(latency("zero"), Some(0));
    write(3);
    assert_eq!(
        store.load_profiles().unwrap_err(),
        ProviderEvalError::StoreUnavailable
    );
}

#[test]
fn first_write_backs_up_a_version_one_store_once() {
    let dir = temp_dir("v1_backup");
    let store = ProviderEvalStore::with_runner(&dir, all_pass_runner());
    let backup = dir.join(PROVIDER_CAPABILITIES_V1_BACKUP_FILE_NAME);
    let v1 = |updated_at_ms: i64| {
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "updated_at_ms": updated_at_ms,
            "profiles": { profile_key("openai", "zero"): {
                "provider": "openai", "model": "zero", "latency_ms": 0,
                "json_tool_score": 0.5, "coding_score": 0.5, "reasoning_score": 0.5,
                "overall_score": 0.5, "benchmark_source": BenchmarkSource::Manual,
                "evaluated_at_ms": 1, "pass_count": 3, "revise_count": 0, "fail_count": 0,
            }},
        }))
        .unwrap()
    };
    let record = || {
        store.record_outcome(
            &RecordOutcomeRequest {
                provider: "openai".into(),
                model: "zero".into(),
                category: None,
                outcome: TaskOutcome::Pass,
                latency_ms: None,
            },
            100,
        )
    };
    let original = v1(1);
    fs::write(store.capabilities_path(), &original).unwrap();
    store.load_profiles().unwrap();
    assert!(!backup.exists(), "a read must not write a backup");

    // Without a usable backup path the version 1 store is left as it was.
    fs::create_dir(&backup).unwrap();
    assert_eq!(record().unwrap_err(), ProviderEvalError::StoreUnavailable);
    assert_eq!(fs::read(store.capabilities_path()).unwrap(), original);
    fs::remove_dir(&backup).unwrap();

    record().unwrap();
    assert_eq!(fs::read(&backup).unwrap(), original);
    let raw: Value = serde_json::from_slice(&fs::read(store.capabilities_path()).unwrap()).unwrap();
    assert_eq!(raw["schema_version"], 2);
    assert!(raw.get("v1_source").is_none());
    let reloaded = store.load_profiles().unwrap();
    let profile = &reloaded.profiles[&profile_key("openai", "zero")];
    assert_eq!((profile.latency_ms, profile.pass_count), (None, 4));

    // Later version 2 writes and a second migration both keep the first backup.
    record().unwrap();
    fs::write(store.capabilities_path(), v1(2)).unwrap();
    record().unwrap();
    assert_eq!(fs::read(&backup).unwrap(), original);
    assert_eq!(store.load_profiles().unwrap().schema_version, 2);
}

#[test]
fn version_one_backup_never_follows_a_symlink() {
    #[cfg(unix)]
    use std::os::unix::fs::symlink as symlink_file;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_file;

    let dir = temp_dir("v1_backup_symlink");
    let outside = temp_dir("v1_backup_outside").join("target");
    // Dangling, so following the link would create the target.
    if symlink_file(&outside, dir.join(PROVIDER_CAPABILITIES_V1_BACKUP_FILE_NAME)).is_err() {
        return; // Windows without the symlink privilege.
    }
    let mut file = ProviderCapabilitiesFile {
        schema_version: 1,
        ..ProviderCapabilitiesFile::default()
    };
    file.migrate(b"{}".to_vec());
    assert_eq!(
        ProviderEvalStore::new(&dir).save_unlocked(&file),
        Err(ProviderEvalError::StoreUnavailable)
    );
    assert!(!outside.exists());
}
