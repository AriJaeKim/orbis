use super::*;

#[test]
fn legacy_defaults_and_independent_safety_patches() {
    let root = temp_root("fw-safety-guardrails");
    let store = ToggleStore::new(&root);
    let (status, providers) = snap_values();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = bearer();
    let mut legacy = json!(ToggleState::default());
    legacy.as_object_mut().unwrap().remove("safety_guardrails");
    atomic(&store.path(), legacy.to_string().as_bytes(), None).unwrap();
    let mut expected = json!(SafetyGuardrailsConfig::default());
    assert_eq!(expected.as_object().unwrap().len(), 5);
    assert!(expected.as_object().unwrap().values().all(|v| v == true));
    assert_eq!(json!(store.load().unwrap().safety_guardrails), expected);
    let invalid = [json!(null), json!({"unknown": true})].into_iter().chain(
        expected
            .as_object()
            .unwrap()
            .keys()
            .map(|key| json!({(key): null})),
    );
    for value in invalid {
        let body = json!({"safety_guardrails": value}).to_string();
        let headers = format!("{}Content-Length: {}\r\n", auth_hdr(), body.len());
        let req = req_bytes("PATCH", TOGGLES_PATH, &headers, body.as_bytes());
        let resp = route_with_toggles(&req, &snap, Some(&store), Some(&token), at_now());
        assert_eq!(resp.status, 400, "{body}");
        assert_eq!(json!(store.load().unwrap().safety_guardrails), expected);
    }
    for (i, key) in expected.clone().as_object().unwrap().keys().enumerate() {
        let body = json!({"safety_guardrails":{(key):false}}).to_string();
        let headers = format!("{}Content-Length: {}\r\n", auth_hdr(), body.len());
        let method = if i % 2 == 0 { "PATCH" } else { "POST" };
        let req = req_bytes(method, TOGGLES_PATH, &headers, body.as_bytes());
        let resp = route_with_toggles(&req, &snap, Some(&store), Some(&token), at_now());
        assert_eq!(resp.status, 200);
        expected[key] = json!(false);
        assert_eq!(parsed_body(&resp)["toggles"]["safety_guardrails"], expected);
        assert_eq!(
            json!(ToggleStore::new(&root).load().unwrap().safety_guardrails),
            expected
        );
    }
    let partial: SafetyGuardrailsConfig =
        serde_json::from_value(json!({"signed_junit_merge_receipts":false, "future":true})).unwrap();
    assert!(partial.claude_ml_context_isolation);
    assert!(!partial.signed_junit_merge_receipts);
}
