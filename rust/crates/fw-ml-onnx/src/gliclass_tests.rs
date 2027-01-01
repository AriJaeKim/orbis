use super::*;

const TEST_TOKENIZER_JSON: &str = r#"{"version":"1.0","added_tokens":[
{"id":5,"content":"<<LABEL>>","single_word":false,"lstrip":false,"rstrip":false,"normalized":false,"special":true},
{"id":6,"content":"<<SEP>>","single_word":false,"lstrip":false,"rstrip":false,"normalized":false,"special":true}],
"model":{"type":"WordLevel","vocab":{"unk":0,"low":1,"mid":2,"high_risk_sensitive":3,"high":4},"unk_token":"unk"}}"#;

#[test]
fn margin_uses_runner_up_and_full_softmax() {
    let check = |scores: &[f32], minimum| {
        let (i, p) = best(scores).unwrap();
        check_margin(scores, i, p, minimum)
    };
    assert_eq!(check(&[0., 0.], 0.), Ok(()));
    assert_eq!(
        check(&[0., 0.], DEFAULT_MIN_MARGIN_PROBABILITY),
        Err("low_margin")
    );
    assert_eq!(check(&[0., 0.4, 0.], 0.15), Err("low_margin"));
    assert_eq!(check(&[0., 0.4], 0.15), Ok(()));
    assert_eq!(check(&[2., 0.], 0.8), Err("low_margin"));
    assert_eq!(check(&[2.], 1.), Ok(()));
}

#[test]
fn only_probability_margins_are_valid() {
    for invalid in ["", "NaN", "inf", "-0.1", "1.1"] {
        assert_eq!(parse_margin(invalid), None);
    }
    assert_eq!(parse_margin("0.25"), Some(0.25));
}

#[test]
fn rejects_oversized_input_before_tokenization() {
    let labels = vec!["low".to_owned(), "high".to_owned()];
    let prefix_bytes =
        SEP.len() + labels.iter().map(|l| LABEL.len() + l.len()).sum::<usize>();
    let exact_prompt = "a".repeat(MAX_CLASSIFICATION_INPUT_BYTES - prefix_bytes);
    assert_eq!(
        classification_input_bytes(&exact_prompt, &labels),
        Some(MAX_CLASSIFICATION_INPUT_BYTES)
    );
    let over_by_one = "a".repeat(MAX_CLASSIFICATION_INPUT_BYTES - prefix_bytes + 1);
    assert_eq!(classification_input_bytes(&over_by_one, &labels), None);

    let guard_model = Model {
        tokenizer: Tokenizer::from_bytes(TEST_TOKENIZER_JSON).unwrap(),
        min_margin: DEFAULT_MIN_MARGIN_PROBABILITY,
        scorer: Scorer::Fixture(|_| panic!("scorer must not run for oversized input")),
    };
    let huge_prompt = "a".repeat(MAX_CLASSIFICATION_INPUT_BYTES + 1);
    assert_eq!(guard_model.logits(&huge_prompt, &labels), None);
    assert_eq!(guard_model.logits(&over_by_one, &labels), None);

    // Oversized label list also fails before tokenization.
    let huge_labels = vec!["x".repeat(1024); 128];
    assert_eq!(guard_model.logits("ok", &huge_labels), None);

    // Normal in-bounds input still tokenizes and scores.
    let ok_model = Model {
        tokenizer: Tokenizer::from_bytes(TEST_TOKENIZER_JSON).unwrap(),
        min_margin: DEFAULT_MIN_MARGIN_PROBABILITY,
        scorer: Scorer::Fixture(|ids| vec![ids[1] as f32, ids[3] as f32]),
    };
    assert_eq!(ok_model.logits("notes", &labels), Some(vec![1.0, 4.0]));
}

#[test]
fn configured_fails_closed_on_malformed_sha256_env_pin() {
    const CHILD: &str = "FW_TEST_GLICLASS_BAD_PIN";
    if std::env::var_os(CHILD).is_some() {
        let classifier = OnnxGliClassClassifier::configured();
        assert_eq!(
            classifier.availability(),
            Err("model_or_runtime_unavailable")
        );
        return;
    }
    let f = fw_core::daemon_fs::tests::RedirectFixture::new("gli-bad-pin");
    std::fs::write(f.target.join("tokenizer.json"), TEST_TOKENIZER_JSON).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(CHILD, "1")
        .env("FW_DECISION_MODEL_DIR", &f.target)
        .env(DECISION_MODEL_SHA256_ENV, "not-a-valid-sha256")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
