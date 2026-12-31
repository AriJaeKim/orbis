//! Fail-closed diagnostics redaction and serialization wrappers.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT License, Copyright (c) 2025 Nous Research)
//! — `hermes_cli/debug_redaction.py` and `agent/redact.py` (`REDACTION_UNAVAILABLE`).

#![forbid(unsafe_code)]

use serde::Serialize;
use serde_json::Value;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Sentinel emitted whenever diagnostics redaction or serialization fails or panics.
/// Callers MUST emit this marker instead of leaking raw unredacted text.
pub const REDACTED_UNAVAILABLE: &str = "[REDACTED_UNAVAILABLE]";

/// Execute a fallible redaction closure, failing closed with [`REDACTED_UNAVAILABLE`] on
/// any returned `Err` or caught panic so raw input can never escape.
pub fn redact_or_unavailable<E, F>(redact: F) -> String
where
    F: FnOnce() -> Result<String, E>,
{
    match catch_unwind(AssertUnwindSafe(redact)) {
        Ok(Ok(scrubbed)) => scrubbed,
        Ok(Err(_)) | Err(_) => REDACTED_UNAVAILABLE.to_owned(),
    }
}

/// Scrub diagnostics/support text with [`super::scrub_for_export`], failing closed with
/// [`REDACTED_UNAVAILABLE`] if a panic occurs during redaction.
pub fn scrub_diagnostics_text_fail_closed(text: &str, home: Option<&str>) -> String {
    if text.is_empty() {
        return String::new();
    }
    redact_or_unavailable(|| Ok::<String, std::convert::Infallible>(super::scrub_for_export(text, home)))
}

/// Execute a fallible JSON-value redaction closure, failing closed with
/// `Value::String("[REDACTED_UNAVAILABLE]")` on any `Err` or caught panic.
pub fn scrub_diagnostics_value_fail_closed<E, F>(redact: F) -> Value
where
    F: FnOnce() -> Result<Value, E>,
{
    match catch_unwind(AssertUnwindSafe(redact)) {
        Ok(Ok(value)) => value,
        Ok(Err(_)) | Err(_) => Value::String(REDACTED_UNAVAILABLE.to_owned()),
    }
}

/// Serialize a diagnostics payload as JSON, failing closed with `"[REDACTED_UNAVAILABLE]"`
/// (a valid JSON string) on any serialization error or caught panic.
pub fn serialize_diagnostics_json_fail_closed<T: Serialize + ?Sized>(
    value: &T,
    pretty: bool,
) -> String {
    let encoded = catch_unwind(AssertUnwindSafe(|| {
        if pretty {
            serde_json::to_string_pretty(value)
        } else {
            serde_json::to_string(value)
        }
    }));
    match encoded {
        Ok(Ok(text)) => text,
        Ok(Err(_)) | Err(_) => format!("\"{REDACTED_UNAVAILABLE}\""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::ser::Error as _;

    struct FailingSerialize;
    impl Serialize for FailingSerialize {
        fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
            Err(S::Error::custom("simulated serialization error"))
        }
    }

    struct PanickingSerialize;
    impl Serialize for PanickingSerialize {
        fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
            panic!("simulated serialization panic");
        }
    }

    #[test]
    fn redact_or_unavailable_fails_closed_on_error_and_panic() {
        let raw_secret = ["sk-", "ant-api03-", "A1b2C3d4E5f6G7h8I9j0"].concat();

        let err_out = redact_or_unavailable::<&str, _>(|| Err("redactor failed"));
        assert_eq!(err_out, REDACTED_UNAVAILABLE);
        assert!(!err_out.contains(&raw_secret));

        let panic_out = redact_or_unavailable::<&str, _>(|| -> Result<String, &str> {
            panic!("simulated redactor panic carrying {raw_secret}");
        });
        assert_eq!(panic_out, REDACTED_UNAVAILABLE);
        assert!(!panic_out.contains(&raw_secret));

        let ok_out = redact_or_unavailable::<&str, _>(|| Ok("safe output".to_owned()));
        assert_eq!(ok_out, "safe output");
    }

    #[test]
    fn scrub_diagnostics_text_fail_closed_scrubs_secrets_and_preserves_empty() {
        assert_eq!(scrub_diagnostics_text_fail_closed("", None), "");
        let tok = ["ghp_", "Z9y8X7w6V5u4T3s2R1q0P9o8"].concat();
        let out = scrub_diagnostics_text_fail_closed(&format!("token={tok}"), None);
        assert!(!out.contains(&tok));
        assert!(out.contains("<redacted>"));
    }

    #[test]
    fn scrub_diagnostics_value_fail_closed_handles_error_and_panic() {
        let err_val = scrub_diagnostics_value_fail_closed::<&str, _>(|| Err("bad"));
        assert_eq!(err_val, Value::String(REDACTED_UNAVAILABLE.to_owned()));

        let panic_val = scrub_diagnostics_value_fail_closed::<&str, _>(|| {
            panic!("value scrubber panic");
        });
        assert_eq!(panic_val, Value::String(REDACTED_UNAVAILABLE.to_owned()));
    }

    #[test]
    fn serialize_diagnostics_json_fail_closed_handles_error_and_panic() {
        let expected = format!("\"{REDACTED_UNAVAILABLE}\"");
        assert_eq!(
            serialize_diagnostics_json_fail_closed(&FailingSerialize, true),
            expected
        );
        assert_eq!(
            serialize_diagnostics_json_fail_closed(&FailingSerialize, false),
            expected
        );
        assert_eq!(
            serialize_diagnostics_json_fail_closed(&PanickingSerialize, true),
            expected
        );
        assert_eq!(
            serialize_diagnostics_json_fail_closed(&PanickingSerialize, false),
            expected
        );
        // Valid JSON must still serialize normally.
        assert_eq!(
            serialize_diagnostics_json_fail_closed(&serde_json::json!({"ok": true}), false),
            r#"{"ok":true}"#
        );
    }
}
