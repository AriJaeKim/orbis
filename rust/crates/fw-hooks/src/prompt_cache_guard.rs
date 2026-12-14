//! Stateless prefix protection. Hosts supply the session and idle measurements.
#![forbid(unsafe_code)]

use crate::guards::{advisory, envelope, tool_path, Checked, ALLOW};
use serde_json::Value;

pub const MODULE_NAME: &str = "prompt_cache_guard";
pub const PROMPT_CACHE_TTL_SECS: u64 = fw_core::cache_warming::FIVE_MINUTE_TTL.as_secs();
pub const PROMPT_CACHE_WARM_CTX_TOKENS: u64 = 100_000;
const PREFIX_FILES: &[&str] = &[
    "GEMINI.md",
    "CLAUDE.md",
    "AGENTS.md",
    ".cursorrules",
    "user_global",
];
const EDIT_HINT: &str = "Editing prompt rules mid-session can invalidate the cached prefix. Defer the edit until a session boundary if possible.";
const IDLE_HINT: &str = "Prompt cache may be cold after this idle gap. Compact the large context before continuing and keep the prompt prefix stable.";

fn prefix_edit(event: &Value) -> Checked<bool> {
    if !matches!(
        event["tool_name"].as_str(),
        Some(
            "Edit"
                | "MultiEdit"
                | "Write"
                | "write_file"
                | "replace"
                | "write_to_file"
                | "replace_file_content"
                | "multi_replace_file_content"
        )
    ) {
        return Ok(false);
    }
    let path = tool_path(&event["tool_input"])?;
    let leaf = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim_end_matches([' ', '.']);
    Ok(PREFIX_FILES
        .iter()
        .any(|file| leaf.eq_ignore_ascii_case(file)))
}

pub(crate) fn evaluate(event: &Value, strict: bool) -> Checked<String> {
    let name = event["hook_event_name"].as_str().unwrap_or_default();
    let tokens = event["active_context_tokens"]
        .as_u64()
        .or_else(|| event["context_tokens"].as_u64());
    let active = tokens.is_some_and(|n| n > 0)
        || event["session_id"]
            .as_str()
            .is_some_and(|id| !id.trim().is_empty());
    let edit = name == "PreToolUse" && active && prefix_edit(event)?;
    if edit && strict {
        return Ok(envelope(MODULE_NAME, "deny", "prefix_edit", EDIT_HINT));
    }
    let cold = tokens.is_some_and(|n| n > PROMPT_CACHE_WARM_CTX_TOKENS)
        && event["idle_secs"]
            .as_u64()
            .is_some_and(|s| s > PROMPT_CACHE_TTL_SECS);
    Ok(match (edit, cold) {
        (true, true) => advisory(name, &format!("{EDIT_HINT} {IDLE_HINT}")),
        (true, false) => advisory(name, EDIT_HINT),
        (false, true) => advisory(name, IDLE_HINT),
        (false, false) => ALLOW.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guards;
    use serde_json::json;

    fn decision(event: &Value, settings: Value) -> Value {
        let doc = json!({"enabled":true, "modules":{(MODULE_NAME):settings}});
        let cfg = guards::config(&doc, MODULE_NAME).unwrap();
        assert!(cfg.enabled);
        serde_json::from_str(&guards::evaluate(MODULE_NAME, &cfg, event).unwrap()).unwrap()
    }

    #[test]
    fn active_edits_warn_by_default_and_deny_only_when_strict() {
        let mut event = json!({"hook_event_name":"PreToolUse","tool_name":"Edit",
            "tool_input":{"file_path":"AGENTS.md"}});
        let strict = json!({"enabled":true,"strict":true});
        assert_eq!(decision(&event, strict.clone()), json!({}));
        event["context_tokens"] = json!(1);
        assert_eq!(
            decision(&event, strict.clone())["hookSpecificOutput"]["permissionDecision"],
            "deny"
        );
        event["context_tokens"] = Value::Null;
        event["session_id"] = json!("active");
        for file in PREFIX_FILES {
            event["tool_input"]["file_path"] = json!(format!(r"C:\repo\{file}"));
            let warn = decision(&event, json!({"enabled":true}));
            assert_eq!(warn["hookSpecificOutput"]["additionalContext"], EDIT_HINT);
            assert!(warn["hookSpecificOutput"]
                .get("permissionDecision")
                .is_none());
            let deny = decision(&event, strict.clone());
            assert_eq!(deny["hookSpecificOutput"]["permissionDecision"], "deny");
        }
        event["tool_input"]["file_path"] = json!("foo/CLAUDE.md.bak");
        assert_eq!(decision(&event, strict.clone()), json!({}));
        event["tool_input"] = json!({"TargetFile":"foo/claude.md"});
        event["tool_name"] = json!("replace_file_content");
        assert_eq!(
            decision(&event, strict.clone())["hookSpecificOutput"]["permissionDecision"],
            "deny"
        );
        event["tool_name"] = json!("Read");
        assert_eq!(decision(&event, strict), json!({}));
    }

    #[test]
    fn idle_hint_needs_both_measurements_above_threshold_and_never_denies() {
        let mut event = json!({"hook_event_name":"UserPromptSubmit","active_context_tokens":100_001,"idle_secs":301});
        let strict = json!({"enabled":true,"strict":true});
        let output = decision(&event, strict.clone());
        assert_eq!(
            output["hookSpecificOutput"],
            json!({"hookEventName":"UserPromptSubmit","additionalContext":IDLE_HINT})
        );
        for (tokens, idle) in [(100_000, 301), (100_001, 300)] {
            event["active_context_tokens"] = json!(tokens);
            event["idle_secs"] = json!(idle);
            assert_eq!(decision(&event, strict.clone()), json!({}));
        }
        event["idle_secs"] = Value::Null;
        assert_eq!(decision(&event, strict), json!({}));
    }
}
