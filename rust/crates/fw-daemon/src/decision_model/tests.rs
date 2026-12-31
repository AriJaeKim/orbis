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
    fn predict(&self, _: &Question) -> Option<Prediction> {
        Some(Prediction {
            label: self.1.into(),
            confidence: Some(self.0),
        })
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
                    min_confidence: 0.9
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
    let d = one(&LocalLlmLogprobClassifier {
        port: 0,
        model: "qwen".into(),
    });
    assert!(d.escalated);
    assert_eq!(d.confidence, None);
}

#[test]
fn receipts_distinguish_absent_evidence_from_a_measured_zero() {
    let dir = crate::storage::tests::TempDir::new("decision-confidence");
    let store = ReceiptStore(dir.path().to_owned());
    let rule = one(&DeterministicHeuristicClassifier::default());
    assert!(!rule.escalated);
    let invalid = one(&Fake(f64::NAN, "light"));
    let zero = one(&Fake(0.0, "light"));
    assert!(invalid.escalated && zero.escalated);
    for decision in [rule, invalid, zero] {
        store.append(&decision, None).unwrap();
    }
    const MAX_TEST_BYTES: usize = 4096;
    let file = dir.path().join("decision_receipts.jsonl");
    let data = crate::storage::read(&file, MAX_TEST_BYTES).unwrap();
    let rows = serde_json::Deserializer::from_slice(&data)
        .into_iter::<serde_json::Value>()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].get("confidence"), Some(&serde_json::Value::Null));
    assert_eq!(rows[1].get("confidence"), Some(&serde_json::Value::Null));
    assert_eq!(rows[2]["confidence"], 0.0);
}
#[test]
fn bounded_and_redacted() {
    let dir = crate::storage::tests::temp_root("orbis-decisions");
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
fn escaped_label_value_does_not_match_json_key_logprob() {
    let content = r#"{"label":"\u006cabel"}"#;
    let payload = serde_json::json!({
        "choices": [{
            "finish_reason": "stop",
            "message": { "content": content },
            "logprobs": {
                "content": [
                    { "token": "{\"label\":\"", "logprob": 0.0 },
                    { "token": "\\u006cabel", "logprob": -1.0 },
                    { "token": "\"}", "logprob": 0.0 }
                ]
            }
        }]
    });
    let (label, prob) = local::decode(&payload).unwrap();
    assert_eq!(label, "label");
    assert!((prob - (-1.0_f64).exp()).abs() < 1e-6);
}

#[test]
fn receipt_store_rejects_hard_linked_file() {
    let dir = crate::storage::tests::temp_root("orbis-decisions-hardlink");
    let outside = crate::storage::tests::temp_root("orbis-decisions-outside");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let victim = outside.join("victim.txt");
    std::fs::write(&victim, "original").unwrap();
    let receipt = dir.join("decision_receipts.jsonl");
    std::fs::hard_link(&victim, &receipt).unwrap();
    let store = ReceiptStore(dir.clone());
    let d = one(&Fake(0.9, "light"));
    assert!(store.append(&d, Some("pass")).is_err());
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original");
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::remove_dir_all(outside).unwrap();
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
