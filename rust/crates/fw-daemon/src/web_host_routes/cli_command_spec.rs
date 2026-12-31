//! Provider CLI command specification and validation.

use super::*;
use crate::context_policy::TurnBudget;

impl StdCliPromptRunner {
    pub(super) fn turn_budget(&self) -> TurnBudget {
        TurnBudget::load(self.media_state.as_deref())
    }
}

pub(super) fn stage_env(cmd: &mut Command, budget: TurnBudget, program: &str) {
    if budget.compact_mcp(program) {
        cmd.env("FW_COMPACT_MCP", "1");
    }
    if budget.defer_tools(program) {
        cmd.env("ENABLE_TOOL_SEARCH", "auto:0");
    }
}

// The dispatch classifier has three tiers. Explicit CLI choices also support xhigh and max.
fn append_prompt_effort(request: &ResolvedPromptRequest, args: &mut Vec<String>) {
    let Some(level) = request.effort.as_deref().filter(|s| super::request_validation::model_effort(request.model.as_deref(), s) && *s != "auto") else {
        return;
    };
    match request.provider.as_str() {
        "claude" => args.extend(["--effort".into(), level.into()]),
        "codex" => args.extend(["-c".into(), format!("model_reasoning_effort=\"{level}\"")]),
        _ => {}
    }
}

pub(super) fn validate_cli_prompt_and_model(
    request: &ResolvedPromptRequest,
) -> Result<Option<String>, PromptError> {
    if request.prompt.trim().is_empty() {
        return Err(PromptError::InvalidInput("empty prompt".into()));
    }
    if request.prompt.bytes().any(|b| b == 0) {
        return Err(PromptError::InvalidInput(
            "prompt must not contain NUL bytes".into(),
        ));
    }
    check_attempt_budget(request)?;
    match request.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(model) => {
            if is_forbidden_model(model) {
                return Err(PromptError::ForbiddenModel("forbidden model".into()));
            }
            if validate_model(model).is_err() {
                return Err(PromptError::InvalidInput("invalid model".into()));
            }
            Ok(Some(model.to_owned()))
        }
        None => Ok(None),
    }
}

pub(super) fn format_cli_history_turn(msg: &ChatMessage) -> Option<String> {
    if msg.content.bytes().any(|b| b == 0) {
        return None;
    }
    let trimmed = msg.content.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut body = String::new();
    let mut chars = trimmed.chars();
    for ch in chars.by_ref().take(MAX_CLI_HISTORY_MESSAGE_CHARS) {
        body.push(ch);
    }
    if chars.next().is_some() {
        body.push_str("...");
    }
    Some(format!("{}{body}", history_label(msg)))
}

fn history_label(msg: &ChatMessage) -> &'static str {
    match msg.role {
        ChatRole::System => "[System]: ",
        ChatRole::User => "[User]: ",
        ChatRole::Assistant => "[Assistant]: ",
    }
}

/// Required history including role labels and line separators, without the frozen prefix.
pub(super) fn protected_bytes(history: &[ChatMessage]) -> usize {
    history_bytes(history.iter().filter(|m| m.protected()))
}

pub(crate) fn history_bytes<'a>(messages: impl Iterator<Item = &'a ChatMessage>) -> usize {
    let mut bytes = 0;
    for msg in messages {
        bytes += usize::from(bytes > 0) + history_label(msg).len() + msg.content.len();
    }
    if bytes == 0 { 0 } else { HEADER.len() + bytes + CURRENT.len() }
}

/// Preserve the frozen prefix and all protected turns, then keep the newest
/// contiguous suffix of optional turns that fits, including CLI framing.
pub(crate) fn trim_restore_history(messages: &mut Vec<ChatMessage>, budget: usize) -> Result<(), &'static str> {
    let (_, history) = crate::frozen_context::split_cli(messages);
    let required = protected_bytes(history);
    if required > budget {
        return Err("protected_context_too_large");
    }
    let mut remaining = budget.saturating_sub(required.max(HEADER.len() + CURRENT.len()));
    let mut separator = usize::from(required != 0);
    let mut keep_from = messages.len();
    for (index, msg) in messages.iter().enumerate().rev().filter(|(_, m)| !m.protected()) {
        let cost = separator + history_label(msg).len() + msg.content.len();
        let Some(left) = remaining.checked_sub(cost) else { break };
        remaining = left;
        separator = 1;
        keep_from = index;
    }
    let mut index = 0;
    messages.retain(|msg| {
        let keep = msg.protected() || index >= keep_from;
        index += 1;
        keep
    });
    Ok(())
}

const CURRENT: &str = "\n\nCurrent user message:\n";
const HEADER: &str = "Conversation history (oldest to newest):\n";

/// Format bounded recent conversation turns ahead of `prompt` for single-shot CLI runners
/// (`claude -p`, `codex exec`, `gemini -p`, `agy --print=...`). Returns `prompt` unchanged
/// when `history` has no valid non-empty turns or when no turn fits within the argv budget.
pub(crate) fn format_cli_prompt_with_history(prompt: &str, history: &[ChatMessage]) -> String {
    format_history_with_budget(prompt, history, cli_history_limit(prompt))
}

/// Argv bytes left for history once `prompt` is reserved.
pub(crate) fn cli_history_limit(prompt: &str) -> usize {
    MAX_CLI_ARGV_PROMPT_BYTES.saturating_sub(prompt.len())
}

/// Cap supplemental bytes separately. Delegates run on stdin with their own
/// budget for project rules and context, independent of the CLI argv ceiling.
pub(crate) fn format_history_with_budget(prompt: &str, history: &[ChatMessage], limit: usize) -> String {
    let (prefix, history) = crate::frozen_context::split_cli(history);
    let selected = select_cli_history(history, limit.saturating_sub(prefix.len()));
    if selected.is_empty() {
        return format!("{prefix}{prompt}");
    }
    let mut out = format!("{prefix}{HEADER}");
    for (idx, (_, turn)) in selected.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(turn);
    }
    out.push_str(CURRENT);
    out.push_str(prompt);
    out
}

/// The turns a CLI prompt carries, as rendered text with their index in `history`
/// (which excludes the frozen prefix), oldest first. Empty when none fit `available` bytes.
pub(super) fn select_cli_history(history: &[ChatMessage], available: usize) -> Vec<(usize, String)> {
    // Reserve every protected turn verbatim, then spend the remainder on recent history.
    let required = protected_bytes(history);
    if required > available {
        return Vec::new();
    }
    let mut selected: Vec<_> = history.iter().enumerate()
        .filter(|(_, m)| m.protected())
        .map(|(i, m)| (i, format!("{}{}", history_label(m), m.content)))
        .collect();
    let mut remaining = MAX_CLI_HISTORY_BYTES.min(
        available.saturating_sub(required.max(HEADER.len() + CURRENT.len())),
    );
    for (index, turn) in history.iter().enumerate().rev()
        .filter(|(_, m)| !m.protected())
        .filter_map(|(i, m)| format_cli_history_turn(m).map(|turn| (i, turn)))
        .take(MAX_CLI_HISTORY_TURNS.saturating_sub(selected.len()))
    {
        let extra = usize::from(!selected.is_empty()) + turn.len();
        if extra > remaining {
            break;
        }
        remaining -= extra;
        selected.push((index, turn));
    }
    selected.sort_unstable_by_key(|(index, _)| *index);
    selected
}

pub(super) fn check_attempt_budget(request: &ResolvedPromptRequest) -> Result<(), PromptError> {
    check_handoff_budget(request).map_err(|(_, code)| PromptError::InvalidInput(code.into()))
}

pub(super) fn check_handoff_budget(request: &ResolvedPromptRequest) -> Result<(), (u16, &'static str)> {
    let (prefix, history) = crate::frozen_context::split_cli(&request.history);
    let reserved = prefix.len() + protected_bytes(history);
    if reserved > 0 {
        let prompt = if request.provider == "codex" {
            format_cli_prompt_with_history(&request.prompt, &request.history)
        } else {
            cli_prompt_with_image_names(request).map_err(|_| (400, "invalid_image"))?
        };
        if prompt.len() > MAX_CLI_ARGV_PROMPT_BYTES
            || reserved > MAX_CLI_ARGV_PROMPT_BYTES.saturating_sub(request.prompt.len())
        {
            return Err((413, "protected_context_too_large"));
        }
    }
    Ok(())
}

/// Build the allowlisted `(program, args)` invocation for a cloud CLI prompt without
/// any shell interpolation. Validates non-empty NUL-free prompts and optional models,
/// and injects bounded recent conversation history into the effective prompt.
#[cfg(test)]
pub(crate) fn build_cli_command_spec(
    request: &ResolvedPromptRequest,
) -> Result<(&'static str, Vec<String>), PromptError> {
    build_cli_command_spec_for_mode(request, false)
}

pub(super) fn cli_image_paths(request: &ResolvedPromptRequest) -> Result<Vec<&str>, PromptError> {
    request
        .attachments
        .iter()
        .filter(|attachment| is_image_attachment(attachment))
        .map(|attachment| {
            attachment["saved_path"].as_str().ok_or_else(|| {
                PromptError::InvalidInput("image attachment requires an uploaded file".into())
            })
        })
        .collect()
}

pub(super) fn cli_prompt_with_image_names(
    request: &ResolvedPromptRequest,
) -> Result<String, PromptError> {
    let mut prompt = format_cli_prompt_with_history(&request.prompt, &request.history);
    for path in cli_image_paths(request)? {
        let filename = path.rsplit(['/', '\\']).next().unwrap_or_default();
        if filename.is_empty() || filename == "." || filename == ".."
            || !filename.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            return Err(PromptError::InvalidInput("invalid image upload filename".into()));
        }
        prompt.push_str("\nOpen and inspect this image before answering: ");
        prompt.push_str(&Value::String(format!("./{filename}")).to_string());
    }
    Ok(prompt)
}

#[cfg(test)]
pub(crate) fn build_cli_command_spec_for_mode(
    request: &ResolvedPromptRequest,
    stream_json: bool,
) -> Result<(&'static str, Vec<String>), PromptError> {
    build_cli_command_spec_for_runner(&StdCliPromptRunner::new(), TurnBudget::load(None), request, stream_json)
}

pub(super) fn build_cli_command_spec_for_runner(
    runner: &StdCliPromptRunner,
    budget: TurnBudget,
    request: &ResolvedPromptRequest,
    stream_json: bool,
) -> Result<(&'static str, Vec<String>), PromptError> {
    runner.guard_prompt_effort(request, request.model.as_deref())?;
    let validated_model = validate_cli_prompt_and_model(request)?;
    let effective_prompt = if request.provider == "codex" {
        format_cli_prompt_with_history(&request.prompt, &request.history)
    } else {
        cli_prompt_with_image_names(request)?
    };


    match request.provider.as_str() {
        "claude" => {
            let mut args = vec!["-p".to_owned(), effective_prompt];
            if stream_json {
                args.push("--output-format".to_owned());
                args.push("stream-json".to_owned());
                args.push("--verbose".to_owned());
            }
            if let Some(model) = validated_model {
                args.push("--model".to_owned());
                args.push(model);
            }
            append_prompt_effort(request, &mut args);
            push_claude_permission_mode(request, &mut args);
            Ok(("claude", args))
        }
        "codex" => {
            let mut args = codex_exec_args(request.agy_mode.access);
            budget.stage_codex(&mut args);
            if stream_json {
                args.push("--json".to_owned());
            }
            if let Some(model) = validated_model {
                args.push("--model".to_owned());
                args.push(model);
            }
            append_prompt_effort(request, &mut args);
            push_codex_permission(request.agy_mode.access, &mut args);
            for path in cli_image_paths(request)? {
                args.extend(["--image".to_owned(), path.to_owned()]);
            }
            args.push("--".to_owned());
            args.push(effective_prompt);
            Ok(("codex", args))
        }
        "gemini" | "antigravity" | "agy" => {
            let mut args = vec!["-p".to_owned(), effective_prompt];
            if let Some(model) = validated_model {
                args.push("--model".to_owned());
                args.push(model);
            }
            push_gemini_permission(request.agy_mode.access, &mut args);
            Ok(("gemini", args))
        }
        _ => Err(PromptError::Unavailable(format!(
            "no cli fallback for provider {}",
            request.provider
        ))),
    }
}

/// Build a prompt-free `(program, args, stdin_prompt)` invocation for `.cmd` wrappers
/// so user prompt text is never placed on a `cmd.exe` command line.
#[cfg(test)]
pub(crate) fn build_cli_stdin_command_spec(
    request: &ResolvedPromptRequest,
) -> Result<(&'static str, Vec<String>, String), PromptError> {
    build_cli_stdin_command_spec_for_mode(request, false)
}

#[cfg(test)]
pub(crate) fn build_cli_stdin_command_spec_for_mode(
    request: &ResolvedPromptRequest,
    stream_json: bool,
) -> Result<(&'static str, Vec<String>, String), PromptError> {
    build_cli_stdin_command_spec_for_runner(&StdCliPromptRunner::new(), TurnBudget::load(None), request, stream_json)
}

pub(super) fn build_cli_stdin_command_spec_for_runner(
    runner: &StdCliPromptRunner,
    budget: TurnBudget,
    request: &ResolvedPromptRequest,
    stream_json: bool,
) -> Result<(&'static str, Vec<String>, String), PromptError> {
    runner.guard_prompt_effort(request, request.model.as_deref())?;
    let validated_model = validate_cli_prompt_and_model(request)?;
    let stdin_prompt = if request.provider == "codex" {
        format_cli_prompt_with_history(&request.prompt, &request.history)
    } else {
        cli_prompt_with_image_names(request)?
    };


    match request.provider.as_str() {
        "claude" => {
            let mut args = vec!["-p".to_owned()];
            if stream_json {
                args.push("--output-format".to_owned());
                args.push("stream-json".to_owned());
                args.push("--verbose".to_owned());
            }
            if let Some(model) = validated_model {
                args.push("--model".to_owned());
                args.push(model);
            }
            append_prompt_effort(request, &mut args);
            push_claude_permission_mode(request, &mut args);
            Ok(("claude", args, stdin_prompt))
        }
        "codex" => {
            let mut args = codex_exec_args(request.agy_mode.access);
            budget.stage_codex(&mut args);
            if stream_json {
                args.push("--json".to_owned());
            }
            if let Some(model) = validated_model {
                args.push("--model".to_owned());
                args.push(model);
            }
            append_prompt_effort(request, &mut args);
            push_codex_permission(request.agy_mode.access, &mut args);
            for path in cli_image_paths(request)? {
                args.extend(["--image".to_owned(), path.to_owned()]);
            }
            args.push("-".to_owned());
            Ok(("codex", args, stdin_prompt))
        }
        "gemini" | "antigravity" | "agy" => {
            let mut args = vec!["-p".to_owned(), String::new()];
            if let Some(model) = validated_model {
                args.push("--model".to_owned());
                args.push(model);
            }
            push_gemini_permission(request.agy_mode.access, &mut args);
            Ok(("gemini", args, stdin_prompt))
        }
        _ => Err(PromptError::Unavailable(format!(
            "no cli fallback for provider {}",
            request.provider
        ))),
    }
}

#[test]
fn prompt_effort_extended_levels_are_model_specific() {
    for (provider, model, level) in [
        ("codex", "gpt-6.3-astra", "persistent"),
        ("claude", "claude-fable-5-2", "ultrathink"),
    ] {
        let request = ResolvedPromptRequest {
            prompt: "hello".into(), provider: provider.into(), model: Some(model.into()),
            effort: Some(level.into()), project: None, attachments: vec![],
            history: vec![], prompt_id: None, permission_mode: None,
            agy_mode: Default::default(),
        };
        let result = build_cli_command_spec_for_mode(&request, false);
        if level == "persistent" {
            assert!(matches!(result, Err(PromptError::InvalidInput(_))));
        } else {
            assert!(result.unwrap().1.iter().any(|arg| arg.contains(level)));
        }
    }
}

#[test]
fn prompt_effort_matches_cli_arguments_and_validator() {
    for provider in ["codex", "claude"] {
        for level in ["low", "medium", "high", "xhigh", "max", "auto", "ultra", "persistent", "ultrathink"] {
            let request = ResolvedPromptRequest {
                prompt: "hello".into(), provider: provider.into(), model: None,
                effort: Some(level.into()), project: None, attachments: vec![],
                history: vec![], prompt_id: None, permission_mode: None,
                agy_mode: Default::default(),
            };
            let expected = matches!(level, "low" | "medium" | "high" | "xhigh" | "max");
            assert_eq!(valid_effort(level), expected || level == "auto");
            if matches!(level, "ultra" | "persistent") {
                assert!(build_cli_command_spec_for_mode(&request, false).is_err());
                assert!(build_cli_stdin_command_spec_for_mode(&request, true).is_err());
                continue;
            }
            let (_, args) = build_cli_command_spec_for_mode(&request, false).unwrap();
            let (_, stdin, _) = build_cli_stdin_command_spec_for_mode(&request, true).unwrap();
            for argv in [args, stdin] {
                assert_eq!(argv.iter().any(|arg| arg.contains(level)), expected, "{argv:?}");
            }
        }
    }
}

#[test]
fn cli_command_spec_reserves_verified_handoff_before_recent_turns() {
    let text = "verified snapshot ".repeat(300);
    let mut history = vec![ChatMessage { verified_handoff: true, ..ChatMessage::assistant(&text) }];
    history.extend((0..25).map(|i| ChatMessage::user(format!("turn-{i}"))));
    let rendered = format_cli_prompt_with_history("next", &history);
    assert!(rendered.contains(&text) && rendered.contains("turn-24"));
    assert!(!rendered.contains("turn-0"));
    assert_eq!(rendered.matches("[User]:").count(), MAX_CLI_HISTORY_TURNS - 1);
    assert_eq!(format_history_with_budget("next", &history, text.len()), "next");
}

#[cfg(test)]
pub(super) fn matching_prefix_prompt() -> String {
    let prefix = format!("{HEADER}[Assistant]: verified snapshot");
    format!("{prefix}{}", "x".repeat(MAX_CLI_ARGV_PROMPT_BYTES - prefix.len()))
}

#[test]
fn cli_command_spec_rejects_lost_handoff_for_argv_and_stdin() {
    let mut request = ResolvedPromptRequest {
        prompt: "next".into(),
        provider: "codex".into(),
        model: None,
        effort: None,
        project: None,
        attachments: vec![],
        history: vec![ChatMessage {
            verified_handoff: true,
            ..ChatMessage::assistant("verified snapshot")
        }],
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };
    let overhead = format_cli_prompt_with_history("", &request.history).len();
    request.prompt = "x".repeat(MAX_CLI_ARGV_PROMPT_BYTES - overhead);
    assert!(build_cli_command_spec(&request).is_ok());
    assert!(build_cli_stdin_command_spec(&request).is_ok());
    request.prompt.push('x');
    let expected = PromptError::InvalidInput("protected_context_too_large".into());
    assert_eq!(build_cli_command_spec(&request).unwrap_err(), expected);
    assert_eq!(build_cli_stdin_command_spec(&request).unwrap_err(), expected);
    request.prompt = matching_prefix_prompt();
    assert_eq!(build_cli_command_spec(&request).unwrap_err(), expected);
    assert_eq!(build_cli_stdin_command_spec(&request).unwrap_err(), expected);
}

#[test]
fn cli_command_spec_uses_saved_profile_on_argv_and_stdin() {
    use crate::context_policy::{BudgetProfile, ContextPolicy};
    let dir = crate::storage::tests::TempDir::new("launch-profile");
    let store = crate::threads::ThreadStore::open(dir.path()).unwrap();
    let runner = StdCliPromptRunner::new().with_media_state(dir.path().to_owned());
    let request = ResolvedPromptRequest {
        prompt: "private task".into(), provider: "codex".into(), model: None,
        effort: None, project: None, attachments: vec![], history: vec![],
        prompt_id: None, permission_mode: None, agy_mode: Default::default(),
    };
    for compact_cli in [None, Some(false), Some(true)] {
        store.set_context_policy(ContextPolicy {
            budget_profile: Some(BudgetProfile::Compact), compact_cli, ..Default::default()
        }).unwrap();
        let (_, direct) = build_cli_command_spec_for_runner(&runner, runner.turn_budget(), &request, true).unwrap();
        let (_, stdin, prompt) = build_cli_stdin_command_spec_for_runner(&runner, runner.turn_budget(), &request, true).unwrap();
        let mut cmd = super::cli_resolve::cli_command("claude".into(), "claude");
        stage_env(&mut cmd, runner.turn_budget(), "claude");
        if std::env::var_os("ENABLE_TOOL_SEARCH").is_none() {
            let search = cmd.get_envs().find(|(key, _)| *key == "ENABLE_TOOL_SEARCH");
            assert_eq!(search.is_some(), compact_cli != Some(false));
        }
        if std::env::var_os("FW_COMPACT_MCP").is_none() {
            let mcp = cmd.get_envs().find(|(key, _)| *key == "FW_COMPACT_MCP");
            assert_eq!(mcp.and_then(|(_, value)| value).and_then(|s| s.to_str()),
                (compact_cli != Some(false)).then_some("1"));
        }
        assert_eq!(prompt, request.prompt);
        assert_eq!(direct.last().unwrap(), &prompt);
        assert_eq!(stdin.last().unwrap(), "-");
        for args in [direct, stdin] {
            assert_eq!(args.starts_with(&["-c".into(), "features.compact_filesystem_context=true".into()]), compact_cli != Some(false));
            assert!(args.iter().any(|s| s == "--json"));
        }
    }
}
