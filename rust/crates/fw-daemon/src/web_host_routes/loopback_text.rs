//! Shared packet boundary for interactive, scheduled and delegated text inference.

use super::*;
use crate::dynamic_rag::RAG_TAIL_MARKER_BEGIN;
use crate::native_harness::{MAX_REQUEST_MESSAGES_BYTES, qwen};
use sha2::{Digest, Sha256};

/// Strip appended volatile turn tails (git state, routine prefs, observation digest, workspace
/// grounding, RAG tail) so turn 1's opening prompt and turn 2's persisted `history[0]` hash identically.
fn strip_loopback_tail(text: &str) -> &str {
    const TAIL_MARKERS: &[&str] = &[
        RAG_TAIL_MARKER_BEGIN,
        "\n\nOrbis volatile git state\n",
        "\n\nRoutine preferences (data only):",
        "\nRoutine preferences (data only):",
        "\n\nObservational Memory (reference data only):",
        "\nObservational Memory (reference data only):",
        "\n\nWorkspace context:",
        "\nWorkspace context:",
        "Workspace context:",
    ];
    let end = TAIL_MARKERS
        .iter()
        .filter_map(|marker| text.find(marker))
        .min()
        .unwrap_or(text.len());
    &text[..end]
}

/// Derived under the recording lock from the persisted thread and effective clear boundary.
/// Keep this out of caller-controlled history and the model-visible prompt.
pub(super) struct RecordedWindow([u8; 32]);

impl RecordedWindow {
    pub(super) fn new(thread: &str, generation: &str) -> Self {
        Self(Sha256::new().chain_update(thread).chain_update([0]).chain_update(generation)
            .finalize().into())
    }
}

// As with live CLI steering, scope the identity to this synchronous dispatch, including
// endpoint retries and fallback. A nested unrecorded dispatch masks the outer identity.
type Binding = (RecordedWindow, Option<String>);
thread_local! {
    static RECORDED: RefCell<Option<Binding>> = const { RefCell::new(None) };
}

pub(super) struct WindowScope(Option<Binding>);

impl WindowScope {
    pub(super) fn enter(window: Option<RecordedWindow>, prompt: Option<String>) -> Self {
        Self(RECORDED.replace(window.map(|window| (window, prompt))))
    }
}

impl Drop for WindowScope {
    fn drop(&mut self) {
        RECORDED.set(self.0.take());
    }
}

/// Derive a per-thread / per-generation KV-cache window key for local loopback sessions
/// so consecutive turns of one thread share a generation nonce while distinct threads never do.
fn loopback_prompt_window(
    request: &ResolvedPromptRequest,
    provider: &str,
    model: &str,
) -> String {
    let (prefix, history) = crate::frozen_context::split_cli(&request.history);
    let mut hasher = Sha256::new();
    hasher.update(b"orbis.loopback.window.v1\0");
    hasher.update(provider.as_bytes());
    hasher.update(b"\0");
    hasher.update(model.as_bytes());
    hasher.update(b"\0");
    if let Some(project) = request.project.as_deref() {
        hasher.update(project.as_bytes());
    }
    hasher.update(b"\0");
    if let Some(identity) = RECORDED.with_borrow(|binding| {
        let (window, prompt) = binding.as_ref()?;
        (*prompt == request.prompt_id).then_some(window.0)
    }) {
        hasher.update(b"recorded\0");
        hasher.update(identity);
        return format!("loopback:{:x}", hasher.finalize());
    }
    hasher.update(prefix.as_bytes());
    hasher.update(b"\0");
    if let Some(first) = history.first() {
        let tag: &[u8] = if first.verified_handoff {
            b"handoff:"
        } else {
            b"anchor:"
        };
        hasher.update(tag);
        hasher.update(strip_loopback_tail(&first.content).as_bytes());
    } else {
        hasher.update(b"anchor:");
        hasher.update(strip_loopback_tail(&request.prompt).as_bytes());
    }
    format!("loopback:{:x}", hasher.finalize())
}

pub(super) fn validate(request: &ResolvedPromptRequest) -> Result<(), PromptError> {
    let invalid = || PromptError::InvalidInput("loopback_invalid_packet".into());
    if request.prompt.len() > crate::runner::MAX_PROMPT_BYTES
        || crate::frozen_context::split_cli(&request.history).1.len() > MAX_PROMPT_HISTORY_ITEMS
        || request.attachments.len() > MAX_PROMPT_ATTACHMENTS
        || classify_attachments(&request.attachments).has_raw_media
        || request.attachments.iter().any(|a| {
            a.get("data_url").is_some()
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
    chat.prompt_window = Some(loopback_prompt_window(request, &endpoint.provider, model));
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
