use super::*;
use fw_core::redact::{REDACTED_UNAVAILABLE, serialize_diagnostics_json_fail_closed};
use serde::Serialize;

#[test]
fn diagnostics_masks_typed_password_in_text_and_json_events() {
    let field = r#"field password: CONCEALED = "my-secret-value""#;
    let events = format!("{field}\n{}\n", json!({"note": field}));
    let mut ctr = ExportCounter::default();
    let (bytes, count, cut) =
        scrub_diagnostics_jsonl_tail(events.as_bytes(), false, 2, "", "", &mut ctr);
    assert_eq!((count, cut), (2, false));
    let output = String::from_utf8(bytes).unwrap();
    for line in output.lines() {
        assert!(line.contains("field password"));
        assert!(line.contains("<redacted>"));
        assert!(!line.contains("my-secret-value"));
    }
}

#[test]
fn diagnostics_pem_search_stops_at_invalid_labels_and_finds_later_markers() {
    let invalid = "-----BEGIN ".repeat(20_000) + "\u{1f511}\nPRIVATE KEY-----";
    assert_eq!(find_pem_begin_marker(&invalid, 0), None);
    let valid = format!("{invalid}-----BEGIN PGP PRIVATE KEY BLOCK-----");
    assert_eq!(
        find_pem_begin_marker(&valid, 0),
        Some((invalid.len(), valid.len()))
    );
}

struct FailingDiagPayload;
impl Serialize for FailingDiagPayload {
    fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("diagnostics serialize error"))
    }
}

#[test]
fn diagnostics_text_redaction_fails_closed_on_error_and_panic() {
    let secret = ["sk-", "proj-Zx9Qm2Lp7Wv4Rt8Yb3Nc6"].concat();
    let mut ctr = ExportCounter::default();

    let on_err = scrub_diagnostics_text_with(&secret, &mut ctr, |_, _| Err::<String, _>("boom"));
    assert_eq!(on_err, REDACTED_UNAVAILABLE);
    assert!(!on_err.contains(&secret));
    assert_eq!(ctr.redactions, 1);

    let on_panic = scrub_diagnostics_text_with(&secret, &mut ctr, |_, _| -> Result<String, &str> {
        panic!("diagnostics redactor panic");
    });
    assert_eq!(on_panic, REDACTED_UNAVAILABLE);
    assert!(!on_panic.contains(&secret));
    assert_eq!(ctr.redactions, 2);
}

#[test]
fn diagnostics_json_serialization_fails_closed_with_sentinel() {
    let expected = format!("\"{REDACTED_UNAVAILABLE}\"");
    assert_eq!(
        serialize_diagnostics_json_fail_closed(&FailingDiagPayload, true),
        expected
    );
    assert_eq!(
        serialize_diagnostics_json_fail_closed(&FailingDiagPayload, false),
        expected
    );
}

#[test]
fn scrub_diagnostics_value_redacts_secret_keys_nested_tokens_and_paths() {
    let sk = ["sk-", "ant-api03-A1b2C3d4E5f6G7h8I9j0"].concat();
    let pem = concat!(
        "-----BEGIN RSA PRIVATE ",
        "KEY-----\nMIIEBodySecret1234\n-----END RSA PRIVATE ",
        "KEY-----"
    );
    let skill_native = ["C:\\", "Users\\", "fixture\\.fleet-watch"].concat();
    let skill_posix = ["C:/", "Users/", "fixture/.fleet-watch"].concat();
    let input = json!({
        "api_token": "opaque-secret-field-val",
        "enabled": true,
        "count": 42,
        "nested": {
            "note": format!("Bearer {sk} at {skill_native}\\daemon"),
            "cert_log": pem,
        }
    });

    let mut ctr = ExportCounter::default();
    let scrubbed = scrub_diagnostics_value(input, &skill_native, &skill_posix, &mut ctr, 0);
    assert_eq!(scrubbed["api_token"], "[redacted]");
    assert_eq!(scrubbed["enabled"], true);
    assert_eq!(scrubbed["count"], 42);
    let serialized = serde_json::to_string(&scrubbed).unwrap();
    assert!(!serialized.contains("opaque-secret-field-val"));
    assert!(!serialized.contains(&sk));
    assert!(!serialized.contains("MIIEBodySecret1234"));
    assert!(!serialized.contains(&skill_native));
    assert!(ctr.redactions >= 3);
}

#[test]
fn scrub_diagnostics_jsonl_tail_redacts_multiline_and_truncated_pem_blocks() {
    let begin = ["-----BEGIN ", "RSA PRIVATE ", "KEY-----"].concat();
    let end = ["-----END ", "RSA PRIVATE ", "KEY-----"].concat();
    let body = "MIIBVQIBADANBgkqhkiG9w0BAQEFAASCAT8wggE7";
    let pgp_begin = ["-----BEGIN PGP PRIVATE ", "KEY BLOCK-----"].concat();
    let pgp_end = ["-----END PGP PRIVATE ", "KEY BLOCK-----"].concat();
    let pgp_body = "lQOYBGXyz0123456789ABCDEF";

    // Full multi-line PEM and PGP blocks mixed with structured JSON lines.
    let raw = format!(
        "{{\"event\":\"before\"}}\n\
         {begin}\n\
         {body}\n\
         {end}\n\
         {{\"event\":\"middle\"}}\n\
         {pgp_begin}\n\
         {pgp_body}\n\
         {pgp_end}\n\
         {{\"event\":\"after\"}}\n"
    );
    let mut ctr = ExportCounter::default();
    let (bytes, _lines, _trunc) =
        scrub_diagnostics_jsonl_tail(raw.as_bytes(), false, 100, "", "", &mut ctr);
    let out = String::from_utf8(bytes).unwrap();
    assert!(!out.contains(body), "leaked PEM body: {out:?}");
    assert!(!out.contains(&end), "leaked PEM END marker: {out:?}");
    assert!(!out.contains(pgp_body), "leaked PGP body: {out:?}");
    assert!(!out.contains(&pgp_end), "leaked PGP END marker: {out:?}");
    assert!(out.contains("\"before\""), "{out:?}");
    assert!(out.contains("\"middle\""), "{out:?}");
    assert!(out.contains("\"after\""), "{out:?}");

    // Tail started mid-key (orphan END with no preceding BEGIN): preceding plain-text body
    // lines must be retroactively dropped while preceding structured JSON lines survive.
    let orphan = format!(
        "{{\"event\":\"keep_me\"}}\n\
         {body}\n\
         second_raw_key_body_line\n\
         {end}\n\
         {{\"event\":\"after_orphan\"}}\n"
    );
    let mut ctr2 = ExportCounter::default();
    let (bytes2, _, _) =
        scrub_diagnostics_jsonl_tail(orphan.as_bytes(), false, 100, "", "", &mut ctr2);
    let out2 = String::from_utf8(bytes2).unwrap();
    assert!(!out2.contains(body), "orphan PEM body leaked: {out2:?}");
    assert!(
        !out2.contains("second_raw_key_body_line"),
        "second orphan body line leaked: {out2:?}"
    );
    assert!(!out2.contains(&end), "orphan PEM END leaked: {out2:?}");
    assert!(out2.contains("\"keep_me\""), "{out2:?}");
    assert!(out2.contains("\"after_orphan\""), "{out2:?}");
}
