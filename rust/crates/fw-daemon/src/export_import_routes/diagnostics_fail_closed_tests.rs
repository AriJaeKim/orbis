use super::*;
use fw_core::redact::{REDACTED_UNAVAILABLE, serialize_diagnostics_json_fail_closed};
use serde::Serialize;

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
