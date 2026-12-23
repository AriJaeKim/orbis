use super::*;
use crate::decision_model::{Decision, DecisionClassifier, DecisionPolicy};
use crate::storage::tests::RedirectFixture;
use std::fs;

// ONNX checker-validated opset 17 fixture. Cast(Gather(input_ids *
// attention_mask, [1,3], axis=1), FLOAT) returns the two label token IDs.
const GRAPH: &str = concat!(
    "08083af0010a280a09696e7075745f6964730a0e617474656e74696f6e5f6d61736b12066d61736b656422034d756c",
    "0a2a0a066d61736b65640a03706f73120673636f72657322064761746865722a0b0a04617869731801a00102",
    "0a210a0673636f72657312066c6f676974732204436173742a090a02746f1801a00102120766697874757265",
    "2a0d080210073a0201034203706f735a1e0a09696e7075745f69647312110a0f0807120b0a0208010a051203736571",
    "5a230a0e617474656e74696f6e5f6d61736b12110a0f0807120b0a0208010a051203736571",
    "62180a066c6f67697473120e0a0c080112080a0208010a02080242040a001011"
);
const JSON: &str = r#"{"version":"1.0","added_tokens":[
{"id":5,"content":"<<LABEL>>","single_word":false,"lstrip":false,"rstrip":false,"normalized":false,"special":true},
{"id":6,"content":"<<SEP>>","single_word":false,"lstrip":false,"rstrip":false,"normalized":false,"special":true}],
"model":{"type":"WordLevel","vocab":{"unk":0,"low":1,"mid":2,"high_risk_sensitive":3,"high":4},"unk_token":"unk"}}"#;

fn decide(c: &dyn DecisionClassifier, labels: &[&str], min_confidence: f64) -> Decision {
    let q = Question {
        question_id: "route".into(),
        prompt: "notes".into(),
        allowed_labels: labels.iter().map(|s| s.to_string()).collect(),
        escalate_label: "review".into(),
    };
    c.classify(&[q], &DecisionPolicy { min_confidence })
        .unwrap()
        .remove(0)
}

#[cfg(windows)]
const DRIVE_REMOTE: u32 = 4;

#[cfg(windows)]
#[test]
fn only_fixed_and_ram_drives_are_local() {
    for kind in [0, 1, 2, DRIVE_REMOTE, 5, 7, u32::MAX] {
        assert!(!local_drive_type(kind), "{kind}");
    }
    assert!(local_drive_type(DRIVE_FIXED));
    assert!(local_drive_type(DRIVE_RAMDISK));
}

#[cfg(windows)]
#[test]
fn mapped_drives_fail_before_file_inspection() {
    for name in ["model.onnx", "tokenizer.json", "onnxruntime.dll"] {
        let path = Path::new(r"Z:\models").join(name);
        let seen = std::cell::Cell::new(None);
        let remote = |letter| {
            seen.set(Some(letter));
            DRIVE_REMOTE
        };
        assert!(windows_local_file(&path, remote, |_| panic!("probed {path:?}")).is_none());
        assert_eq!(seen.get(), Some(b'Z'));
    }
}

#[cfg(windows)]
#[test]
fn canonical_drive_must_also_be_local() {
    let path = Path::new(r"C:\models\model.onnx");
    let resolve = |letter| {
        if letter == b'C' {
            DRIVE_FIXED
        } else {
            DRIVE_REMOTE
        }
    };
    for target in [
        r"Z:\model.onnx",
        r"\\?\Z:\model.onnx",
        r"\\?\UNC\host\share\model.onnx",
    ] {
        assert!(windows_local_file(path, resolve, |_| Some(target.into())).is_none());
    }
    assert_eq!(
        windows_local_file(path, resolve, |_| Some(r"\\?\C:\models\model.onnx".into())),
        Some(path)
    );
}

#[test]
fn stable_scores() {
    assert_eq!(best(&[0.]), Some((0, 0.5)));
    assert_eq!(best(&[1000., 1000.]), Some((1, 0.5)));
    assert!((best(&[1000., 1003.]).unwrap().1 - 0.9525741268).abs() < 1e-9);
    assert!(best(&[]).is_none());
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(best(&[10., invalid]).is_none());
    }
}

#[test]
fn rejects_network_and_device_paths_before_io() {
    // Only call the lexical predicate, even if a regression accepts a share.
    for name in ["model.onnx", "tokenizer.json", "onnxruntime.dll"] {
        for prefix in [
            r"\\server\share\",
            "//server/share/",
            r"\\?\UNC\server\share\",
            r"\\.\C:\",
            r"\\?\C:\",
            r"/\server\share\",
            r"\/server/share/",
        ] {
            let path = format!("{prefix}{name}");
            assert!(!local_path(Path::new(&path)), "{path}");
        }
    }
}

#[test]
fn runtime_library_rejects_redirects() {
    let f = RedirectFixture::new("gli-runtime");
    let file = f.target.join("onnxruntime.dll");
    fs::write(&file, b"fixture").unwrap();
    assert_eq!(verified_file(&file), Some(file.as_path()));
    assert!(verified_file(&f.link.join("onnxruntime.dll")).is_none());
}

#[test]
fn confined_verified_artifacts() {
    let f = RedirectFixture::new("gli-path");
    for name in ["tokenizer.json", "model.onnx"] {
        let file = f.target.join(name);
        fs::write(&file, b"data").unwrap();
        let pin = Some(Sha256::digest(b"data").into());
        assert_eq!(artifact(&file, 4, pin).unwrap(), b"data");
        assert!(artifact(&file, 3, pin).is_none());
        assert!(artifact(&file, 4, Some([0; 32])).is_none());
        assert!(artifact(&f.link.join(name), 4, pin).is_none());
        assert!(artifact(&f.target.join("../target").join(name), 4, pin).is_none());
    }
}

#[test]
fn missing_or_mismatched_artifacts_escalate() {
    let f = RedirectFixture::new("gli-missing");
    let check = |model, tokenizer| {
        let c = OnnxGliClassClassifier::load(&f.target, model, tokenizer);
        let d = decide(&c, &["high", "low"], 0.);
        assert!(d.escalated && d.predicted_label.is_none());
        assert_eq!(d.confidence, None);
        assert_eq!(d.label, "review");
        assert_eq!(d.provenance, DecisionBackendKind::OnnxEncoder);
    };
    check(None, None);
    fs::write(f.target.join("tokenizer.json"), JSON).unwrap();
    check(None, None);
    fs::write(f.target.join("model.onnx"), hex::decode(GRAPH).unwrap()).unwrap();
    check(Some([0; 32]), None);
    check(None, Some([0; 32]));
}

#[test]
fn runtime_routes_by_label_order_and_enforces_floor() {
    let f = RedirectFixture::new("gli-run");
    let bytes = hex::decode(GRAPH).unwrap();
    fs::write(f.target.join("tokenizer.json"), JSON).unwrap();
    fs::write(f.target.join("model.onnx"), &bytes).unwrap();
    let c = OnnxGliClassClassifier::load(
        &f.target,
        Some(Sha256::digest(bytes).into()),
        Some(Sha256::digest(JSON).into()),
    );
    if std::env::var_os("ORT_DYLIB_PATH").is_none() {
        assert!(decide(&c, &["high", "low"], 0.).escalated);
        return;
    }
    for labels in [["high", "low"], ["low", "high"]] {
        assert_eq!(decide(&c, &labels, 0.8).label, "high");
        assert!(decide(&c, &labels, 0.99).escalated);
    }
    let d = decide(&c, &["low", "mid"], 0.);
    assert_eq!(d.predicted_label.as_deref(), Some("mid"));
    assert_eq!(d.label, "review");
    assert!(decide(&c, &["high", "<<SEP>>"], 0.).escalated);
    assert!(decide(&c, &["high", "low", "mid"], 0.).escalated);
}

// Configure the model only in a fresh process so parallel tests keep their environment.
fn with_configured_model(test: impl FnOnce(&crate::auto_policy::AutoPolicyStore)) {
    const CHILD: &str = "FW_TEST_GLICLASS_CONFIGURED";
    if std::env::var_os(CHILD).is_some() {
        let state = RedirectFixture::new("gli-state");
        let store = crate::auto_policy::AutoPolicyStore::new(&state.target);
        assert!(store.model.get().is_none());
        test(&store);
        return;
    }

    let f = RedirectFixture::new("gli-configured");
    fs::write(f.target.join("tokenizer.json"), JSON).unwrap();
    fs::write(f.target.join("model.onnx"), hex::decode(GRAPH).unwrap()).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(CHILD, "1")
        .env("FW_DECISION_MODEL_DIR", &f.target)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn write_two_label_policy(store: &crate::auto_policy::AutoPolicyStore) {
    use crate::auto_policy::AutoPolicy;

    let mut policy = AutoPolicy::default();
    policy.categories.truncate(2);
    for (category, id) in policy.categories.iter_mut().zip(["low", "high"]) {
        category.id = id.into();
        category.allowed_providers = vec!["cloud".into()];
    }
    fs::write(store.policy_path(), serde_json::to_vec(&policy).unwrap()).unwrap();
}

#[test]
fn configured_auto_classify_keeps_ml_isolation() {
    use crate::auto_policy::tests::post_classify;
    use crate::auto_router::AutoRoutePolicy;

    with_configured_model(|store| {
        write_two_label_policy(store);
        let response = post_classify(store, br#"{"prompt":"Review GLiClass"}"#);
        assert!(store.model.get().is_some());
        assert_eq!(response.status, 200);
        let result: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        if std::env::var_os("ORT_DYLIB_PATH").is_some() {
            assert_eq!(result["backend"], "local_onnx");
            assert_eq!(result["suggested_category"], "high");
        } else {
            assert_eq!(result["backend"], "deterministic_heuristic");
            assert_eq!(result["fallback_reason"], "model_or_runtime_unavailable");
            assert_eq!(result["suggested_category"], "low");
        }
        let route = AutoRoutePolicy::from_stores(
            Some(store),
            None,
            "Review GLiClass",
            &[],
            chrono::Utc::now(),
        );
        assert_eq!(result["suggested_category"], route.category);
        for endpoint in ["claude", "claudeAgent", "anthropic"] {
            assert!(!route.allows_endpoint(endpoint));
        }
        assert!(route.allows_endpoint("codex"));
    });
}

#[test]
fn auto_classify_loads_configured_model_and_recovers_after_shape_mismatch() {
    use crate::auto_policy::tests::post_classify;

    with_configured_model(|store| {
        let classify = || {
            let response = post_classify(store, br#"{"prompt":"notes"}"#);
            assert_eq!(response.status, 200);
            serde_json::from_slice::<serde_json::Value>(&response.body).unwrap()
        };
        // The graph has two columns, fewer than the default policy's categories.
        let fallback = classify();
        assert!(store.model.get().is_some());
        assert_eq!(fallback["backend"], "deterministic_heuristic");
        assert_eq!(
            fallback["suggested_category"],
            crate::auto_policy::CATEGORY_GENERAL_CHAT
        );
        assert_eq!(fallback.get("confidence"), Some(&serde_json::Value::Null));
        if std::env::var_os("ORT_DYLIB_PATH").is_none() {
            assert_eq!(fallback["fallback_reason"], "model_or_runtime_unavailable");
            return;
        }
        assert_eq!(fallback["fallback_reason"], "prediction_unavailable");
        write_two_label_policy(store);
        let recovered = classify();
        assert_eq!(recovered["backend"], "local_onnx");
        assert_eq!(recovered["suggested_category"], "high");
        assert_eq!(
            recovered.get("fallback_reason"),
            Some(&serde_json::Value::Null)
        );
    });
}

// The real tokenizer with the GRAPH fixture's arithmetic: the IDs of the tokens after
// each of the first two label markers.
fn fixture_model() -> OnnxGliClassClassifier {
    OnnxGliClassClassifier(Ok(Model {
        tokenizer: Tokenizer::from_bytes(JSON).unwrap(),
        scorer: Scorer::Fixture(|ids| vec![ids[1] as f32, ids[3] as f32]),
    }))
}

#[test]
fn auto_classify_dispatches_to_gliclass_and_abstains_on_low_confidence() {
    let f = RedirectFixture::new("gli-http");
    fs::write(f.target.join("tokenizer.json"), JSON).unwrap();
    fs::write(f.target.join("model.onnx"), hex::decode(GRAPH).unwrap()).unwrap();
    assert_auto_classify_route(
        &f,
        OnnxGliClassClassifier::load(&f.target, None, None),
        std::env::var_os("ORT_DYLIB_PATH").is_some(),
    );
}

#[test]
fn auto_classify_route_uses_the_enabled_model_without_onnx_runtime() {
    let f = RedirectFixture::new("gli-http-fixture");
    assert_auto_classify_route(&f, fixture_model(), true);
}

#[test]
fn auto_classify_route_falls_back_when_model_output_does_not_match_the_policy() {
    use crate::auto_policy::{AutoPolicyStore, CATEGORY_GENERAL_CHAT, tests::post_classify};

    let f = RedirectFixture::new("gli-http-shape");
    let store = AutoPolicyStore::new(&f.target);
    store.model.set(fixture_model()).unwrap();
    let classify = || {
        let response = post_classify(&store, br#"{"prompt":"notes"}"#);
        assert_eq!(response.status, 200);
        serde_json::from_slice::<serde_json::Value>(&response.body).unwrap()
    };
    // Two logits cannot be matched to the default policy's categories.
    let fallback = classify();
    assert_eq!(fallback["backend"], "deterministic_heuristic");
    assert_eq!(fallback["fallback_reason"], "prediction_unavailable");
    assert_eq!(fallback["suggested_category"], CATEGORY_GENERAL_CHAT);
    assert_eq!(fallback.get("confidence"), Some(&serde_json::Value::Null));
    write_two_label_policy(&store);
    let recovered = classify();
    assert_eq!(recovered["backend"], "local_onnx");
    assert_eq!(recovered["suggested_category"], "high");
}

fn assert_auto_classify_route(
    f: &RedirectFixture,
    model: OnnxGliClassClassifier,
    model_available: bool,
) {
    use crate::auto_policy::{
        AutoPolicy, AutoPolicyStore, CATEGORY_HIGH_RISK_SENSITIVE, tests::post_classify,
    };
    let store = AutoPolicyStore::new(&f.target);
    store.model.set(model).unwrap();
    let classify = |first: &str, label: &str| {
        let mut policy = AutoPolicy::default();
        const FIXTURE_LABELS: usize = 2;
        policy.categories.truncate(FIXTURE_LABELS);
        policy.categories[0].id = first.into();
        policy.categories[0].allowed_providers = vec!["codex".into()];
        policy.categories[1].id = label.into();
        policy.categories[1].allowed_providers = vec!["cloud".into(), "colab".into()];
        fs::write(store.policy_path(), serde_json::to_vec(&policy).unwrap()).unwrap();
        let response = post_classify(&store, br#"{"prompt":"notes"}"#);
        assert_eq!(response.status, 200);
        let result: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        let expected = result["suggested_category"].as_str().unwrap();
        let route = crate::auto_router::AutoRoutePolicy::from_stores(
            Some(&store),
            None,
            "notes",
            &[],
            chrono::Utc::now(),
        );
        assert_eq!(route.category, expected);
        assert_eq!(route.allowed_providers, ["codex"]);
        assert_auto_web_and_detached_category(&store, expected);
        result
    };
    let result = classify("low", "high");
    if model_available {
        assert_eq!(result["backend"], "local_onnx");
        assert_eq!(result["suggested_category"], "high");
        assert_eq!(
            result.get("fallback_reason"),
            Some(&serde_json::Value::Null)
        );
        // The fixture emits logits [1, 4] for the two labels.
        let expected = 1.0 / (1.0 + (-3.0_f64).exp());
        assert!((result["confidence"].as_f64().unwrap() - expected).abs() < 1e-12);
    } else {
        assert_eq!(result["backend"], "deterministic_heuristic");
        assert_eq!(result["suggested_category"], "low");
        assert_eq!(result["fallback_reason"], "model_or_runtime_unavailable");
        assert_eq!(result.get("confidence"), Some(&serde_json::Value::Null));
    }
    let abstained = classify("low", "mid");
    assert_eq!(abstained["backend"], "deterministic_heuristic");
    assert_eq!(abstained["suggested_category"], "low");
    assert_eq!(abstained.get("confidence"), Some(&serde_json::Value::Null));
    if model_available {
        assert_eq!(abstained["fallback_reason"], "low_confidence");
        let rejected = post_classify(&store, br#"{"prompt":"notes <<SEP>>"}"#);
        assert_eq!(rejected.status, 200);
        let body: serde_json::Value = serde_json::from_slice(&rejected.body).unwrap();
        assert_eq!(body["suggested_category"], "low");
        assert_eq!(body["backend"], "deterministic_heuristic");
        assert_eq!(body["fallback_reason"], "prediction_unavailable");
        assert_eq!(body.get("confidence"), Some(&serde_json::Value::Null));

        // Even a confident model escalation cannot rewrite deterministic risk.
        let escalated = classify("low", CATEGORY_HIGH_RISK_SENSITIVE);
        assert_eq!(escalated["risk_level"], "normal");
        assert_eq!(escalated["suggested_category"], "low");
        assert_eq!(escalated["fallback_reason"], "model_escalated");
        assert_eq!(escalated.get("confidence"), Some(&serde_json::Value::Null));
        // Logits [2, 3] select the sensitive label below the confidence threshold.
        let uncertain = classify("mid", CATEGORY_HIGH_RISK_SENSITIVE);
        assert_eq!(uncertain["fallback_reason"], "low_confidence");
        assert_eq!(uncertain["suggested_category"], "mid");
        assert_eq!(uncertain.get("confidence"), Some(&serde_json::Value::Null));
        let protected = post_classify(&store, br#"{"prompt":"notes","touched_paths":["auth.rs"]}"#);
        assert_eq!(protected.status, 200);
        let body: serde_json::Value = serde_json::from_slice(&protected.body).unwrap();
        assert_eq!(body["backend"], "deterministic_heuristic");
        assert_eq!(body["fallback_reason"], "high_risk_policy");
        assert_eq!(body["suggested_category"], CATEGORY_HIGH_RISK_SENSITIVE);
        assert_eq!(body["requires_action_confirmation"], true);
        assert_eq!(body.get("confidence"), Some(&serde_json::Value::Null));
    }
}

fn assert_auto_web_and_detached_category(
    store: &crate::auto_policy::AutoPolicyStore,
    expected: &str,
) {
    use crate::{
        ad_hoc::{AdHocStatus, AdHocStore},
        http::Snapshot,
        web_host_routes::{
            PromptError, PromptExecutionOutput, PromptExecutor, ResolvedPromptRequest,
            WebHostConfig, respond_api_prompt_with_stores,
        },
    };
    use serde_json::json;
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    struct Echo;
    impl PromptExecutor for Echo {
        fn execute(
            &self,
            request: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            Ok(PromptExecutionOutput {
                provider: request.provider.clone(),
                model: "test".into(),
                reply: "ok".into(),
                latency_ms: None,
            })
        }
    }

    let now = chrono::Utc::now();
    const USED_PCT: f64 = 10.0;
    const WEEK_MINUTES: i64 = chrono::Duration::weeks(1).num_minutes();
    let reset = now + chrono::Duration::hours(1);
    let status = json!({
        "snapshot_at": now,
        "meters": {"codex": {
            "ok": true, "as_of": now,
            "five_hour": {"pct": USED_PCT, "resets_at": reset},
            "weekly": {"pct": USED_PCT, "resets_at": reset, "window_min": WEEK_MINUTES}
        }}
    });
    let providers = json!({"codex": {"enabled": true}});
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let config = WebHostConfig::new().with_prompt_executor(Arc::new(Echo));
    let payload = br#"{"prompt":"notes","provider":"auto"}"#;
    let web =
        respond_api_prompt_with_stores(None, payload, &snap, Some(&config), Some(store), None, now);
    let body: serde_json::Value = serde_json::from_slice(&web.body).unwrap();
    assert_eq!(web.status, 200, "{body}");
    assert_eq!(body["auto_classification"]["category"], expected);
    assert_eq!(body["provider"], "codex");

    let detached = AdHocStore::new(store.state_dir());
    let mut record = detached
        .spawn_detached(
            serde_json::from_slice(payload).unwrap(),
            &snap,
            Some(&config),
            Some(store),
            None,
            now,
        )
        .unwrap();
    const TIMEOUT: Duration = Duration::from_secs(5);
    const POLL: Duration = Duration::from_millis(10);
    let deadline = Instant::now() + TIMEOUT;
    while !record.status.is_terminal() {
        assert!(
            Instant::now() < deadline,
            "detached prompt did not complete"
        );
        std::thread::sleep(POLL);
        record = detached.get(&record.id).unwrap();
    }
    assert_eq!(record.status, AdHocStatus::Completed);
    assert_eq!(record.category.as_deref(), Some(expected));
    assert_eq!(record.provider, "codex");
}
