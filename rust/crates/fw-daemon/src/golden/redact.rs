//! The closed typed schema is authoritative. This additional scan never logs inputs.
use super::{Result, require};
use serde_json::Value;

fn scan(text: &str) -> Result<()> {
    require(text.is_ascii() && !text.contains(['/', '\\', '@', '=', '%', ' ', '.', '+']))?;
    let lower = text.to_ascii_lowercase();
    require(
        ![
            "bearer",
            "authorization",
            "secret",
            "password",
            "sk-",
            "ghp_",
            "github_pat_",
            "private_key",
            "access_token",
            "xoxb-",
            "akia",
        ]
        .iter()
        .any(|s| lower.contains(s)),
    )
}

fn strings(value: &Value) -> Result<()> {
    match value {
        Value::String(s) => scan(s),
        Value::Object(map) => map.iter().try_for_each(|(k, v)| {
            scan(k)?;
            strings(v)
        }),
        Value::Array(a) => a.iter().try_for_each(strings),
        _ => Ok(()),
    }
}
pub fn check(value: &Value, bytes: &[u8]) -> Result<()> {
    strings(value)?;
    scan(std::str::from_utf8(bytes).map_err(|_| super::INVALID)?)
}
