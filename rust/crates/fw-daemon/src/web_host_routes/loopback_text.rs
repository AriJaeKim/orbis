//! Shared packet boundary for interactive, scheduled and delegated text inference.

use super::*;
use crate::native_harness::{MAX_REQUEST_MESSAGES_BYTES, qwen};

pub(super) fn validate(request: &ResolvedPromptRequest) -> Result<(), PromptError> {
    let invalid = || PromptError::InvalidInput("loopback_invalid_packet".into());
    if request.prompt.len() > crate::runner::MAX_PROMPT_BYTES
        || crate::frozen_context::split_cli(&request.history).1.len() > MAX_PROMPT_HISTORY_ITEMS
        || request.attachments.len() > MAX_PROMPT_ATTACHMENTS
        || request.attachments.iter().any(|a| {
            is_image_attachment(a)
                || a.get("data_url").is_some()
                || a.get("saved_path").and_then(Value::as_str).is_none()
        })
        || request
            .model
            .as_deref()
            .is_some_and(|m| crate::threads::validate_model(m).is_err())
    {
        return Err(invalid());
    }
    let mut bytes = 0usize;
    for text in std::iter::once(&request.prompt).chain(request.history.iter().map(|m| &m.content)) {
        bytes = bytes.saturating_add(text.len());
        if bytes > MAX_REQUEST_MESSAGES_BYTES || text.trim().is_empty() || text.contains('\0') {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(super) fn packet(
    request: &ResolvedPromptRequest,
    endpoint: &LoopbackPromptEndpoint,
) -> Result<(NativeChatRequest, bool), PromptError> {
    let model = endpoint.selected_model(request);
    if is_forbidden_model(model) {
        return Err(PromptError::ForbiddenModel("forbidden model".into()));
    }
    let target = if endpoint.provider == "bonsai" {
        NativeProviderTarget::BonsaiLocal {
            base_url: endpoint.base_url.clone(),
            model: model.into(),
        }
    } else {
        NativeProviderTarget::Qwen4AbliteratedLocal {
            base_url: endpoint.base_url.clone(),
            model: model.into(),
        }
    };
    let local_qwen = qwen::applies(&endpoint.provider, &target, Some(&endpoint.model));
    let mut messages = request.history.clone();
    messages.push(ChatMessage::user(request.prompt.clone()));
    let mut chat =
        NativeChatRequest::new(target, messages).with_max_tokens(qwen::MAX_COMPLETION_TOKENS);
    if local_qwen {
        qwen::prepare(&mut chat).map_err(classify)?;
    }
    if local_qwen
        && !request.effort.as_deref().is_some_and(|e| {
            matches!(
                e.trim().to_ascii_lowercase().as_str(),
                "high" | "xhigh" | "max"
            )
        })
    {
        chat = chat.with_enable_thinking(false);
    }
    Ok((chat, local_qwen))
}

pub(super) fn classify(error: NativeHarnessError) -> PromptError {
    match error {
        NativeHarnessError::ForbiddenModel(_)
        | NativeHarnessError::HttpStatus {
            status: 401 | 403, ..
        } => PromptError::ForbiddenModel("loopback_forbidden".into()),
        NativeHarnessError::HttpStatus { status: 413, .. } => {
            PromptError::InvalidInput("protected_context_too_large".into())
        }
        NativeHarnessError::InvalidConfig(_)
        | NativeHarnessError::HttpStatus {
            status: 400 | 422,
            ..
        } => PromptError::InvalidInput("loopback_invalid_request".into()),
        NativeHarnessError::TransportIo(ref msg) => {
            let lower = msg.to_ascii_lowercase();
            if lower.contains("deadline")
                || lower.contains("timed out")
                || lower.contains("timeout")
            {
                PromptError::Timeout("loopback_timeout".into())
            } else if error.connect_failed() {
                PromptError::Unavailable("upstream_connect_failed".into())
            } else {
                PromptError::Unavailable("loopback_io_failed".into())
            }
        }
        NativeHarnessError::HttpStatus {
            status: 408 | 504, ..
        } => PromptError::Timeout("loopback_timeout".into()),
        NativeHarnessError::HttpStatus {
            status: 429 | 503, ..
        } => PromptError::Unavailable("loopback_unavailable".into()),
        _ => PromptError::Backend("loopback_backend_error".into()),
    }
}

#[cfg(test)]
mod tests;
