use fw_contract::delivery::{DeliveryHold, DeliveryHoldReason};
use std::path::Path;

type Report = fn(&Path, &str, &str, Option<DeliveryHoldReason>, i64) -> rusqlite::Result<()>;
pub(crate) struct DeliveryOps {
    pub(crate) report: Report,
    pub(crate) active_holds: fn(&Path, i64) -> rusqlite::Result<Vec<DeliveryHold>>,
}

/// One name per provider account, whichever client reports the failure.
pub(crate) fn provider_name(raw: &str) -> String {
    let name = raw.trim().to_ascii_lowercase();
    match name.as_str() {
        "claudeagent" | "claude_code" | "claude-code" | "anthropic" => "claude".into(),
        "agy" | "antigravity" | "google" => "gemini".into(),
        "openai" => "codex".into(),
        _ => name,
    }
}
