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
"model":{"type":"WordLevel","vocab":{"unk":0,"low":1,"mid":2,"other":3,"high":4},"unk_token":"unk"}}"#;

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
    let resolve = |letter| if letter == b'C' { DRIVE_FIXED } else { DRIVE_REMOTE };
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

#[test]
fn auto_classify_dispatches_to_gliclass_and_abstains_on_low_confidence() {
    use crate::auto_policy::{AutoPolicy, AutoPolicyStore, respond_auto_classify};
    let f = RedirectFixture::new("gli-http");
    fs::write(f.target.join("tokenizer.json"), JSON).unwrap();
    fs::write(f.target.join("model.onnx"), hex::decode(GRAPH).unwrap()).unwrap();
    let store = AutoPolicyStore::new(&f.target);
    store
        .model
        .set(OnnxGliClassClassifier::load(&f.target, None, None))
        .unwrap();
    let classify = |label: &str| {
        let mut policy = AutoPolicy::default();
        const FIXTURE_LABELS: usize = 2;
        policy.categories.truncate(FIXTURE_LABELS);
        policy.categories[0].id = "low".into();
        policy.categories[0].allowed_providers = vec!["codex".into()];
        policy.categories[1].id = label.into();
        policy.categories[1].allowed_providers = vec!["cloud".into(), "colab".into()];
        fs::write(store.policy_path(), serde_json::to_vec(&policy).unwrap()).unwrap();
        let raw =
            b"POST /v1/auto/classify HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n{\"prompt\":\"notes\"}";
        let head = crate::http::parse_head(raw).unwrap();
        let response = respond_auto_classify(&head, Some(&store));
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
    let result = classify("high");
    if std::env::var_os("ORT_DYLIB_PATH").is_some() {
        assert_eq!(result["backend"], "local_onnx");
        assert_eq!(result["suggested_category"], "high");
    } else {
        assert_eq!(result["backend"], "deterministic_heuristic");
        assert_eq!(result["suggested_category"], "low");
    }
    let abstained = classify("mid");
    assert_eq!(abstained["backend"], "deterministic_heuristic");
    assert_eq!(abstained["suggested_category"], "low");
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
