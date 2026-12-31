//! Stateless prefix protection. Hosts supply the session and idle measurements.
#![forbid(unsafe_code)]

use crate::guards::{
    advisory, envelope, in_workspace, normalized_tail, tool_path, windows_prefix, Checked, ALLOW,
};
use crate::token_guard::History;
use fw_core::cache_warming::CacheTtl;
use fw_core::turn_meter::prompt_cache::{CacheIssue, LARGE_PROMPT_TOKENS};
use serde_json::Value;

pub const MODULE_NAME: &str = "prompt_cache_guard";
pub const PROMPT_CACHE_TTL_SECS: u64 = fw_core::cache_warming::FIVE_MINUTE_TTL.as_secs();
pub const PROMPT_CACHE_WARM_CTX_TOKENS: u64 = LARGE_PROMPT_TOKENS;
const PREFIX_FILES: &[&str] = &[
    "GEMINI.md",
    "CLAUDE.md",
    "AGENTS.md",
    ".cursorrules",
    "user_global",
    ".mcp.json",
    "copilot-instructions.md",
];
const AGENT_DIRS: &[&str] = &[".agents", ".gemini", ".claude", ".cursor"];
const SCOPED_FILES: &[&str] = &["SKILL.md", "hooks.json", "mcp_config.json"];
const DRIVE_PREFIX_BYTES: usize = "C:".len();
const EDIT_HINT: &str = "Editing prompt rules mid-session can invalidate the cached prefix. Defer the edit until a session boundary if possible.";
const IDLE_HINT: &str = "Prompt cache may be cold after this idle gap. Compact the large context before continuing and keep the prompt prefix stable.";
const MISSES_HINT: &str = "Two consecutive large prompts had zero cache reads. Check for changing instructions or a changing prompt prefix.";
const INVALIDATION_HINT: &str = "Cache reads dropped from a large prefix to zero. Check for an expired or invalidated prompt prefix.";

fn strip_drive_prefix(path: &str) -> &str {
    match path.as_bytes() {
        [drive, b':', ..] if drive.is_ascii_alphabetic() => &path[DRIVE_PREFIX_BYTES..],
        _ => path,
    }
}

fn in_prefix_dir(path: &str, cwd: Option<&str>, leaf: &str) -> bool {
    let windows = cwd.is_none_or(windows_prefix);
    // Classify ambiguous paths lexically. The workspace check still receives
    // the original path so a drive-relative edit requires confirmation.
    let resolved = crate::guards::candidate(path, cwd, windows).ok().flatten();
    let path = resolved.unwrap_or_else(|| {
        if windows {
            normalized_tail(&strip_drive_prefix(path).replace('\\', "/"), true)
        } else {
            normalized_tail(path, false)
        }
    });
    let Some((parent, _)) = path.rsplit_once('/') else {
        return false;
    };
    let scoped = SCOPED_FILES
        .iter()
        .any(|file| leaf.eq_ignore_ascii_case(file));
    let mut parts = parent.split('/').peekable();
    while let Some(part) = parts.next() {
        let agent = AGENT_DIRS.iter().any(|dir| part.eq_ignore_ascii_case(dir));
        if agent
            && parts
                .peek()
                .is_some_and(|next| next.eq_ignore_ascii_case("rules"))
        {
            return true;
        }
        if scoped
            && (agent || part.eq_ignore_ascii_case("skills") || part.eq_ignore_ascii_case("hooks"))
        {
            return true;
        }
    }
    false
}

fn prefix_edit(event: &Value) -> Checked<bool> {
    let tool = event["tool_name"].as_str().unwrap_or_default();
    if !matches!(
        tool,
        "Edit"
            | "MultiEdit"
            | "Write"
            | "write_file"
            | "edit_file"
            | "replace"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
    ) {
        return Ok(false);
    }
    let raw_path = tool_path(tool, &event["tool_input"])?;
    let cwd = event["cwd"].as_str().filter(|cwd| !cwd.is_empty());
    let leaf = if cwd.is_none_or(windows_prefix) {
        strip_drive_prefix(raw_path)
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .trim_end_matches([' ', '.'])
    } else {
        raw_path.rsplit('/').next().unwrap_or_default()
    };
    if !PREFIX_FILES
        .iter()
        .any(|file| leaf.eq_ignore_ascii_case(file))
        && !in_prefix_dir(raw_path, cwd, leaf)
    {
        return Ok(false);
    }
    cwd.map_or(Ok(true), |dir| in_workspace(raw_path, dir))
}

pub(crate) fn evaluate(event: &Value, opts: &Value) -> Checked<String> {
    let name = event["hook_event_name"].as_str().unwrap_or_default();
    let tokens = event["active_context_tokens"]
        .as_u64()
        .or_else(|| event["context_tokens"].as_u64());
    let active = tokens.is_some_and(|n| n > 0)
        || event["session_id"]
            .as_str()
            .is_some_and(|id| !id.trim().is_empty());
    let edit = name == "PreToolUse" && active && prefix_edit(event)?;
    if edit && opts["strict"] == true {
        return Ok(envelope(MODULE_NAME, "deny", "prefix_edit", EDIT_HINT));
    }
    let hint = if name == "UserPromptSubmit" {
        History::load(event)
            .and_then(|history| history.cache_issue())
            .map(|issue| match issue {
                CacheIssue::RepeatedMiss => MISSES_HINT,
                CacheIssue::PossibleInvalidation => INVALIDATION_HINT,
            })
    } else {
        edit.then_some(EDIT_HINT)
    };
    // A host serving multiple providers can report the active TTL per turn.
    let ttl_secs = event["cache_ttl_secs"]
        .as_u64()
        .and_then(CacheTtl::from_secs)
        .map(|ttl| ttl.duration().as_secs())
        .or_else(|| opts["cache_ttl_secs"].as_u64())
        .unwrap_or(PROMPT_CACHE_TTL_SECS);
    let cold = tokens.is_some_and(|n| n > PROMPT_CACHE_WARM_CTX_TOKENS)
        && event["idle_secs"]
            .as_u64()
            .is_some_and(|s| s > ttl_secs);
    Ok(match (hint, cold) {
        (Some(hint), true) => advisory(name, &format!("{hint} {IDLE_HINT}")),
        (Some(hint), false) => advisory(name, hint),
        (None, true) => advisory(name, IDLE_HINT),
        (None, false) => ALLOW.to_owned(),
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
    fn rule_directories_require_complete_components_and_an_active_workspace() {
        for (cwd, path, matches) in [
            ("/repo", ".agents/rules/sub/setup.md", true),
            ("/repo", "/repo/.gemini/rules/code.md", true),
            ("/repo", ".claude/./rules/use.md", true),
            ("/repo/.claude/rules", "use.md", true),
            (r"C:\repo", r".Cursor\Rules\style.mdc", true),
            ("/repo", ".agents/rules/../notes.md", false),
            ("/repo", ".agents/rules-old/example.md", false),
            ("/repo", "not.agents/rules/setup.md", false),
            ("/repo", "../other/.agents/rules/setup.md", false),
            ("/repo", "rules/setup.md", false),
        ] {
            let mut event = json!({"hook_event_name":"PreToolUse", "cwd":cwd,
                "tool_name":"write_file", "tool_input":{"Path":path}});
            assert_eq!(decision(&event, json!({"enabled":true})), json!({}));
            event["session_id"] = json!("s");
            let result = decision(&event, json!({"enabled":true}));
            assert_eq!(
                result["hookSpecificOutput"]["additionalContext"] == EDIT_HINT,
                matches,
                "{path}"
            );
            assert!(result["hookSpecificOutput"]
                .get("permissionDecision")
                .is_none());
        }
    }

    #[test]
    fn native_fields_take_priority_over_generic_aliases() {
        let strict = json!({"enabled":true,"strict":true});
        for (tool, field) in [
            ("write_file", "Path"),
            ("edit_file", "Path"),
            ("replace_file_content", "TargetFile"),
            ("write_file", "absolute_path"),
            ("Edit", "file_path"),
        ] {
            let mut event = json!({"hook_event_name":"PreToolUse","session_id":"s",
                "tool_name":tool,"tool_input":{"path":"notes.md","file_path":"notes.md"}});
            for file in ["GEMINI.md", "CLAUDE.md", "AGENTS.md"] {
                event["tool_input"][field] = json!(file);
                assert_eq!(
                    decision(&event, strict.clone())["hookSpecificOutput"]["permissionDecision"],
                    "deny"
                );
            }
            event["tool_input"][field] = json!("notes.md");
            event["tool_input"]["path"] = json!("AGENTS.md");
            assert_eq!(decision(&event, strict.clone()), json!({}));
        }
    }

    #[test]
    fn strict_checks_are_scoped_to_the_event_workspace() {
        let strict = json!({"enabled":true,"strict":true});
        for (cwd, path, denied) in [
            ("/repo", "fixtures/hooks.json", false),
            ("/repo", "fixtures/mcp_config.json", false),
            ("/repo", "fixtures/SKILL.md", false),
            ("/repo", "myskills/foo/SKILL.md", false),
            ("/repo", ".claude/../fixtures/hooks.json", false),
            ("/repo", ".claude/hooks.json", true),
            ("/repo", ".agents/skills/foo/SKILL.md", true),
            ("/repo", "skills/foo/SKILL.md", true),
            ("/repo/.gemini", "mcp_config.json", true),
            (r"C:\repo", r"Hooks\hooks.json", true),
            ("/work/app", "/work/app/sub/AGENTS.md", true),
            ("/work/other", "/work/app/sub/AGENTS.md", false),
            ("/work/app", "/work/app2/AGENTS.md", false),
            ("/work/app", "../other/CLAUDE.md", false),
            ("/work/app", "./rules/GEMINI.md.", false),
            ("/work/app", r"dir\AGENTS.md", false),
            ("/work/app", "C:GEMINI.md", false),
            (r"C:\work\app", r"\work\app\AGENTS.md", true),
            (r"C:\work\app", r"c:/WORK/app\sub/../GEMINI.md. ", true),
            (r"C:\work\app", r"/work/app/AGENTS.md", true),
            (r"C:\w\app", r"\w\app\AGENTS.md", true),
            (r"C:\w\app", r"/w/app/AGENTS.md", true),
            (r"\\server\share\w\app", r"\w\app\AGENTS.md", true),
            (r"\\server\share\w\app", r"/w/app/AGENTS.md", true),
            (r"C:\work\other", r"C:\work\app\GEMINI.md", false),
            (r"C:\work\app", r"..\other\CLAUDE.md", false),
        ] {
            let event = json!({"hook_event_name":"PreToolUse","session_id":"same",
                "cwd":cwd,"tool_name":"edit_file","tool_input":{"Path":path}});
            let result = decision(&event, strict.clone());
            assert_eq!(
                result["hookSpecificOutput"]["permissionDecision"] == "deny",
                denied,
                "{path} in {cwd}"
            );
        }
    }

    #[test]
    fn ambiguous_windows_prefix_edits_require_confirmation() {
        for path in [
            r"C:GEMINI.md",
            r"C:.claude\rules\style.md",
            r"C:.agents\rules\setup.md",
            r"C:.claude\hooks.json",
            r"\\.\GEMINI.md",
            "//./GEMINI.md",
            "//?/GEMINI.md",
            r"\/.\GEMINI.md",
            r"/\.\GEMINI.md",
            "//GEMINI.md",
        ] {
            let event = json!({"hook_event_name":"PreToolUse","session_id":"s",
                "cwd":r"C:\work\app","tool_name":"Edit","tool_input":{"file_path":path}});
            assert_eq!(prefix_edit(&event), Err(guards::Failure::Invalid), "{path}");
        }
    }

    #[test]
    fn partial_submit_requires_an_unambiguous_top_level_event() {
        for data in [
            r#"{"hook_event_name":"UserPromptSubmit","hook_event_name":"PreToolUse"}"#,
            r#"{"hook_event_name":"UserPromptSubmit","hook_event_name":"UserPromptSubmit"}"#,
            r#"{"hook_event_name":"UserPromptSubmit","tool_input":"#,
            r#"{"tool_name":"Edit","hook_event_name":"UserPromptSubmit"}"#,
        ] {
            assert!(!crate::event::prefix(data.as_bytes()).1, "{data}");
        }
        let partial = br#"{"hook_event_name":"UserPromptSubmit","nested":{"tool_input":{}},"prompt":""#;
        assert!(crate::event::prefix(partial).1);
    }

    #[test]
    fn idle_hint_uses_active_provider_ttl_or_module_default() {
        let hour = json!({"enabled":true,"cache_ttl_secs":3600});
        let mut event = json!({"hook_event_name":"UserPromptSubmit","active_context_tokens":100_001});
        for idle in [600, 3600, 3601] {
            event["idle_secs"] = json!(idle);
            let output = decision(&event, hour.clone());
            if idle == 3601 {
                assert_eq!(output["hookSpecificOutput"]["additionalContext"], IDLE_HINT);
            } else {
                assert_eq!(output, json!({}));
            }
        }
        event["idle_secs"] = json!(301);
        event["cache_ttl_secs"] = json!(300);
        assert_eq!(
            decision(&event, hour)["hookSpecificOutput"]["additionalContext"],
            IDLE_HINT
        );
        event["cache_ttl_secs"] = json!(3600);
        assert_eq!(decision(&event, json!({"enabled":true})), json!({}));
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
