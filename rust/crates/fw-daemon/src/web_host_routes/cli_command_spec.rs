//! Provider CLI command specification and validation.

use super::*;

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
    let role = match msg.role {
        ChatRole::System => "System",
        ChatRole::User => "User",
        ChatRole::Assistant => "Assistant",
    };
    let mut body = String::new();
    let mut chars = trimmed.chars();
    for ch in chars.by_ref().take(MAX_CLI_HISTORY_MESSAGE_CHARS) {
        body.push(ch);
    }
    if chars.next().is_some() {
        body.push_str("...");
    }
    Some(format!("[{role}]: {body}"))
}

/// Format bounded recent conversation turns ahead of `prompt` for single-shot CLI runners
/// (`claude -p`, `codex exec`, `gemini -p`, `agy --print=...`). Returns `prompt` unchanged
/// when `history` has no valid non-empty turns or when no turn fits within the argv budget.
pub(crate) fn format_cli_prompt_with_history(prompt: &str, history: &[ChatMessage]) -> String {
    let limit = MAX_CLI_ARGV_PROMPT_BYTES.saturating_sub(prompt.len());
    format_history_with_budget(prompt, history, limit)
}

/// Cap supplemental bytes separately. Delegates run on stdin with their own
/// budget for project rules and context, independent of the CLI argv ceiling.
pub(crate) fn format_history_with_budget(prompt: &str, history: &[ChatMessage], limit: usize) -> String {
    let (prefix, history) = crate::frozen_context::split_cli(history);
    let plain = || format!("{prefix}{prompt}");
    if history.is_empty() {
        return plain();
    }
    const HEADER: &str = "Conversation history (oldest to newest):\n";
    const CURRENT: &str = "\n\nCurrent user message:\n";
    let budget_bytes = MAX_CLI_HISTORY_BYTES.min(
        limit.saturating_sub(prefix.len() + HEADER.len() + CURRENT.len()),
    );
    if budget_bytes == 0 {
        return plain();
    }

    let mut selected_rev = Vec::new();
    let mut used_bytes = 0usize;
    for turn in history
        .iter()
        .rev()
        .filter_map(format_cli_history_turn)
        .take(MAX_CLI_HISTORY_TURNS)
    {
        let extra = usize::from(!selected_rev.is_empty()) + turn.len();
        if used_bytes.saturating_add(extra) > budget_bytes {
            break;
        }
        used_bytes += extra;
        selected_rev.push(turn);
    }

    if selected_rev.is_empty() {
        return plain();
    }
    selected_rev.reverse();

    let mut out = format!("{prefix}{HEADER}");
    for (idx, turn) in selected_rev.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(turn);
    }
    out.push_str(CURRENT);
    out.push_str(prompt);
    out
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

pub(crate) fn build_cli_command_spec_for_mode(
    request: &ResolvedPromptRequest,
    stream_json: bool,
) -> Result<(&'static str, Vec<String>), PromptError> {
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
            let mut args = vec!["exec".to_owned(), "--skip-git-repo-check".to_owned()];
            if stream_json {
                args.push("--json".to_owned());
            }
            if let Some(model) = validated_model {
                args.push("--model".to_owned());
                args.push(model);
            }
            append_prompt_effort(request, &mut args);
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

pub(crate) fn build_cli_stdin_command_spec_for_mode(
    request: &ResolvedPromptRequest,
    stream_json: bool,
) -> Result<(&'static str, Vec<String>, String), PromptError> {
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
            let mut args = vec!["exec".to_owned(), "--skip-git-repo-check".to_owned()];
            if stream_json {
                args.push("--json".to_owned());
            }
            if let Some(model) = validated_model {
                args.push("--model".to_owned());
                args.push(model);
            }
            append_prompt_effort(request, &mut args);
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
        let (_, args) = build_cli_command_spec_for_mode(&request, false).unwrap();
        assert!(args.iter().any(|arg| arg.contains(level)));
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
            let (_, args) = build_cli_command_spec_for_mode(&request, false).unwrap();
            let (_, stdin, _) = build_cli_stdin_command_spec_for_mode(&request, true).unwrap();
            for argv in [args, stdin] {
                assert_eq!(argv.iter().any(|arg| arg.contains(level)), expected, "{argv:?}");
            }
        }
    }
}
