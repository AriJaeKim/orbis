use super::*;
use serde_json::json;
fn question() -> Question {
    Question {
        question_id: "route".into(),
        prompt: "summarize notes".into(),
        allowed_labels: vec!["standard".into(), "complex".into(), "light".into()],
        escalate_label: "review".into(),
    }
}
struct Fake(f64, &'static str);
impl Backend for Fake {
    const KIND: DecisionBackendKind = DecisionBackendKind::LocalLlm;
    fn predict(&self, _: &Question) -> Option<(String, f64)> {
        Some((self.1.into(), self.0))
    }
}
fn one(c: &dyn DecisionClassifier) -> Decision {
    c.classify(&[question()], &DecisionPolicy::default())
        .unwrap()
        .remove(0)
}
#[test]
fn batch_bounds() {
    let c = DeterministicHeuristicClassifier::default();
    let p = DecisionPolicy::default();
    assert_eq!(c.classify(&[], &p).unwrap_err(), "empty decision batch");
    let batch = vec![question(); MAX_DECISION_QUESTIONS + 1];
    let results = c.classify(&batch[..MAX_DECISION_QUESTIONS], &p).unwrap();
    assert_eq!(results.len(), MAX_DECISION_QUESTIONS);
    assert!(results.iter().all(|d| !d.escalated));
    assert!(c.classify(&batch, &p).is_err());
}
#[test]
fn safety() {
    for p in [f64::NAN, f64::INFINITY, -1., 1.01, 0.79] {
        assert_eq!(one(&Fake(p, "light")).label, "review");
    }
    assert!(one(&Fake(1., "grant")).escalated);
    assert!(!one(&Fake(0.80, "light")).escalated);
    assert!(
        Fake(0.80, "light")
            .classify(
                &[question()],
                &DecisionPolicy {
                    min_confidence: 0.9,
                    ..DecisionPolicy::default()
                }
            )
            .unwrap()[0]
            .escalated
    );
}
#[test]
fn logprob_evidence() {
    let mut response = json!({"choices":[{"finish_reason":"stop","message":{"content":"{\"label\":\"light\"}"},
            "logprobs":{"content":[{"token":"{\"label\":\"","logprob":-5.0},{"token":"light","logprob":0.9_f64.ln()},{"token":"\"}","logprob":-1.0}]}}]});
    assert!((local::decode(&response).unwrap().1 - 0.9).abs() < 1e-12);
    response["choices"][0]["logprobs"]["content"][1]["logprob"] = json!(1);
    assert!(local::decode(&response).is_none());
    assert!(local::decode(&json!({})).is_none());
}
#[test]
fn unavailable() {
    assert!(
        one(&LocalLlmLogprobClassifier {
            port: 0,
            model: "qwen".into()
        })
        .escalated
    );
}
#[test]
fn bounded_and_redacted() {
    let dir = std::env::temp_dir().join(format!(
        "orbis-decisions-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    let store = ReceiptStore(dir.clone());
    let mut d = one(&Fake(0.7, "light"));
    d.question_id = "token=secret".into();
    for _ in 0..20 {
        store.write(&d, Some("password=secret"), 512).unwrap()
    }
    for name in ["decision_receipts.jsonl", "decision_receipts.1.jsonl"] {
        let data = std::fs::read_to_string(dir.join(name)).unwrap();
        assert!(data.len() <= 512 && !data.contains("secret"));
        for line in data.lines() {
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(line).unwrap()["predicted_label"],
                "light"
            )
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}
#[test]
fn loopback_schema_and_malformed_response() {
    use std::io::{BufRead, BufReader, Read, Write};
    for valid in [true, false] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut length = 0;
            for header in reader.by_ref().lines() {
                let header = header.unwrap();
                if header.is_empty() {
                    break;
                }
                if let Some(n) = header.strip_prefix("Content-Length: ") {
                    length = n.parse().unwrap()
                }
            }
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            let request: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request["logprobs"], true);
            assert_eq!(
                request["response_format"]["json_schema"]["schema"]["properties"]["label"]["enum"],
                json!(question().allowed_labels)
            );
            let content = r#"{"label":"light"}"#;
            let body = if valid {
                json!({"choices":[{"finish_reason":"stop","message":{"content":content},
            "logprobs":{"content":[{"token":content,"logprob":-0.01}]}}]})
                .to_string()
            } else {
                "{".into()
            };
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });
        let result = one(&LocalLlmLogprobClassifier {
            port,
            model: "qwen".into(),
        });
        server.join().unwrap();
        assert_eq!(result.label, if valid { "light" } else { "review" });
    }
}

#[test]
fn receipt_paths_reject_redirects_and_traversal() {
    use crate::storage::tests::{RedirectFixture, RedirectGuard};
    let f = RedirectFixture::new("receipt-path");
    let d = one(&Fake(0.9, "light"));
    for dir in [f.target.join("../escape"), f.link.join("child")] {
        assert!(ReceiptStore(dir).append(&d, None).is_err());
    }
    assert!(!f.root.join("escape").exists());
    for name in [
        "decision_receipts.lock",
        "decision_receipts.jsonl",
        "decision_receipts.1.jsonl",
    ] {
        let dir = f.root.join(format!("case-{name}"));
        std::fs::create_dir(&dir).unwrap();
        let _guard = RedirectGuard::new(dir.join(name), &f.target);
        assert!(ReceiptStore(dir).append(&d, None).is_err());
    }
    assert_eq!(f.target.read_dir().unwrap().count(), 0);
}

#[test]
fn receipt_identifiers_reject_freeform_values() {
    let dir = crate::storage::tests::temp_root("receipt-slug");
    let mut d = one(&Fake(0.9, "light"));
    d.question_id = "opaque/xyz".into();
    d.predicted_label = Some("opaque+xyz".into());
    ReceiptStore(dir.clone())
        .append(&d, Some("opaque@xyz"))
        .unwrap();
    let row = std::fs::read_to_string(dir.join("decision_receipts.jsonl")).unwrap();
    assert_eq!(row.matches("hash:").count(), 3);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn receipt_hashes_opaque_alphanumeric_secrets() {
    let dir = crate::storage::tests::temp_root("receipt-opaque");
    let secret = "Ab12Cd34".repeat(5);
    let mut d = one(&Fake(0.9, "light"));
    d.question_id = secret.clone();
    d.predicted_label = Some(secret.clone());
    ReceiptStore(dir.clone()).append(&d, Some(&secret)).unwrap();
    let row = std::fs::read_to_string(dir.join("decision_receipts.jsonl")).unwrap();
    assert!(!row.contains(&secret));
    let parsed: serde_json::Value = serde_json::from_str(&row).unwrap();
    for field in ["question_id", "predicted_label", "actual_outcome"] {
        assert_eq!(parsed[field], "hash:2d87de27b0e8dcbb");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Multi-class backend returning an explicit probability distribution.
struct Dist(Vec<f64>);
impl Backend for Dist {
    const KIND: DecisionBackendKind = DecisionBackendKind::LocalLlm;
    fn predict(&self, _: &Question) -> Option<(String, f64)> {
        let top = self.0.iter().copied().fold(f64::NAN, f64::max);
        Some(("light".into(), top))
    }
    fn distribution(&self, _: &Question, _: &str, _: f64) -> Vec<f64> {
        self.0.clone()
    }
}
fn lax(min_confidence: f64) -> DecisionPolicy {
    DecisionPolicy {
        min_confidence,
        ..DecisionPolicy::default()
    }
}
fn classify_dist(p: Vec<f64>, policy: &DecisionPolicy) -> Decision {
    Dist(p).classify(&[question()], policy).unwrap().remove(0)
}

#[test]
fn entropy_math() {
    assert_eq!(normalized_entropy(&[1.0]), Some(0.));
    assert_eq!(normalized_entropy(&[1.0, 0.0, 0.0]), Some(0.));
    assert!((normalized_entropy(&[0.5, 0.5]).unwrap() - 1.).abs() < 1e-12);
    assert!((normalized_entropy(&[0.25; 4]).unwrap() - 1.).abs() < 1e-12);
    let h = normalized_entropy(&[0.9, 0.05, 0.05]).unwrap();
    assert!(h > 0. && h < 0.5);
    for bad in [
        vec![],
        vec![f64::NAN, 0.5],
        vec![f64::INFINITY, 0.],
        vec![-0.1, 1.1],
        vec![0.4, 0.4],
        vec![0.5, 0.5, 0.5],
    ] {
        assert_eq!(normalized_entropy(&bad), None, "{bad:?}");
    }
}

#[test]
fn sharp_distribution_accepts() {
    let d = classify_dist(vec![0.96, 0.02, 0.02], &DecisionPolicy::default());
    assert!(!d.escalated && d.label == "light");
    assert!(d.normalized_entropy < DEFAULT_MAX_NORMALIZED_ENTROPY);
}

#[test]
fn near_uniform_tie_escalates_despite_low_min_confidence() {
    let d = classify_dist(vec![0.36, 0.33, 0.31], &lax(0.1));
    assert!(d.confidence >= 0.1 && d.normalized_entropy > 0.99);
    assert!(d.escalated && d.label == "review");
}

#[test]
fn binary_even_split_has_unit_entropy_and_escalates() {
    let d = classify_dist(vec![0.5, 0.5], &lax(0.1));
    assert!((d.normalized_entropy - 1.).abs() < 1e-12);
    assert!(d.escalated && d.label == "review");
    let d = Fake(0.5, "light")
        .classify(&[question()], &lax(0.1))
        .unwrap()
        .remove(0);
    assert!((d.normalized_entropy - 1.).abs() < 1e-12 && d.escalated);
}

#[test]
fn entropy_gate_applies_when_confidence_barely_clears() {
    // Top-1 0.82 clears min_confidence 0.80 but the tail is spread out.
    let spread = vec![0.82, 0.06, 0.06, 0.06];
    let d = classify_dist(spread.clone(), &lax(0.80));
    assert!(d.confidence >= 0.80 && d.normalized_entropy > 0.4);
    let strict = DecisionPolicy {
        max_normalized_entropy: 0.4,
        ..lax(0.80)
    };
    assert!(classify_dist(spread.clone(), &strict).escalated);
    assert!(!classify_dist(spread, &lax(0.80)).escalated);
}

#[test]
fn invalid_distribution_or_entropy_policy_fails_closed() {
    for p in [
        vec![f64::NAN, 0.5],
        vec![f64::INFINITY, 0.0],
        vec![0.9, 0.9],
        vec![],
    ] {
        let d = Dist(p).classify(&[question()], &lax(0.0)).unwrap().remove(0);
        assert!(d.escalated && d.label == "review" && d.predicted_label.is_none());
        assert_eq!(d.normalized_entropy, 1.);
    }
    for m in [0., -0.5, 1.01, f64::NAN, f64::INFINITY] {
        let policy = DecisionPolicy {
            max_normalized_entropy: m,
            ..DecisionPolicy::default()
        };
        let d = Fake(1., "light")
            .classify(&[question()], &policy)
            .unwrap()
            .remove(0);
        assert!(d.escalated, "max_normalized_entropy={m}");
    }
    let max = DecisionPolicy {
        max_normalized_entropy: 1.,
        ..DecisionPolicy::default()
    };
    assert!(!Fake(0.9, "light").classify(&[question()], &max).unwrap()[0].escalated);
}

#[test]
fn receipt_surfaces_entropy_without_leaking() {
    let dir = crate::storage::tests::temp_root("receipt-entropy");
    let mut d = classify_dist(vec![0.9, 0.05, 0.05], &DecisionPolicy::default());
    d.question_id = "token=secret".into();
    ReceiptStore(dir.clone()).append(&d, None).unwrap();
    let row = std::fs::read_to_string(dir.join("decision_receipts.jsonl")).unwrap();
    assert!(!row.contains("secret"));
    let parsed: serde_json::Value = serde_json::from_str(&row).unwrap();
    assert!((parsed["normalized_entropy"].as_f64().unwrap() - d.normalized_entropy).abs() < 1e-12);
    assert!(parsed["question_id"].as_str().unwrap().starts_with("hash:"));
    std::fs::remove_dir_all(dir).unwrap();
}
