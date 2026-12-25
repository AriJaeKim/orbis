//! Opt-in `POST /v1/harness/prompt` service that runs one prompt through
//! [`crate::native_harness`] against an operator-configured loopback inference server
//! (Bonsai `llama-server`, Ollama, LM Studio or any local OpenAI-compatible server).
//!
//! Configuration lives under `native_harness` in the skill's `config.json`:
//!
//! ```json
//! {"daemon_http": {"enabled": true},
//!  "native_harness": {"enabled": true, "request_timeout_s": 120, "max_concurrent": 2,
//!                     "targets": {"bonsai": {"kind": "bonsai_local"}}}}
//! ```
//!
//! Security invariants:
//! - Off unless `native_harness.enabled` is JSON `true`; it is only reachable through the
//!   bearer-authenticated loopback HTTP API, and it refuses to run when that API has no token.
//! - Clients name a configured target; they never supply a URL, so the daemon can only dial
//!   the loopback endpoints the operator listed.
//! - Request bodies are capped at [`MAX_HARNESS_BODY_BYTES`] and parsed with a strict schema.
//! - Responses and SSE events never echo the prompt, the system prompt, provider error text
//!   or credentials. Completion text, model and finish reason pass through [`redact_text`].
#![forbid(unsafe_code)]

use crate::{
    http::{Response, SCHEMA_VERSION, error, json_response},
    native_harness::{
        ChatMessage, ChatRole, DEFAULT_BONSAI_BASE_URL, DEFAULT_BONSAI_MODEL,
        DEFAULT_REQUEST_TIMEOUT, EnvSecretProvider, LoopbackHttpConfig, LoopbackHttpTransport,
        MAX_REQUEST_MESSAGES_BYTES, NativeChatRequest, NativeChatResponse, NativeHarnessError,
        NativeHarnessRunner, NativeProviderTarget, NormalizedTokenUsage,
        qwen, redact_inline_auth_schemes, validate_chat_request,
    },
    runner::{ServiceError, SessionService},
    sse::{EventBus, LiveEvent},
    storage::{invalid, nonce, read, verify_dir_no_reparse},
    threads::{ThreadRecord, validate_id, validate_model},
};
use fw_core::{
    json::{Limits, parse_strict},
    redact::{scrub_for_export, scrub_secrets_only_cow},
    secrets::{REDACTED, has_url_credentials, looks_like_raw_secret, strip_url_credentials},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    fmt, io,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

/// Key in the skill's `config.json` that holds the native harness switch.
pub const HARNESS_CONFIG_KEY: &str = "native_harness";
/// Route served by the loopback HTTP API when the harness is enabled.
pub const HARNESS_PROMPT_PATH: &str = "/v1/harness/prompt";
/// Maximum accepted `POST /v1/harness/prompt` body size.
pub const MAX_HARNESS_BODY_BYTES: usize = 64 * 1024;
/// Name of the built-in target used when `native_harness.targets` is omitted.
pub const DEFAULT_HARNESS_TARGET: &str = "bonsai";
/// Default number of prompts that may run at once.
pub const DEFAULT_MAX_CONCURRENT_PROMPTS: usize = 2;
/// Upper bound for `native_harness.max_concurrent`.
pub const MAX_CONCURRENT_PROMPTS_LIMIT: usize = 16;
/// Upper bound for `native_harness.request_timeout_s`.
pub const MAX_HARNESS_TIMEOUT_S: u64 = 600;
/// Upper bound for the number of configured targets.
pub const MAX_HARNESS_TARGETS: usize = 32;
/// Maximum length of a target name.
pub const MAX_TARGET_NAME_LEN: usize = 64;
/// Maximum length of a harness model name (request override or configured canonical).
pub const MAX_HARNESS_MODEL_LEN: usize = 64;
/// Default byte budget for persisted thread history assembled into a harness prompt.
pub const DEFAULT_THREAD_CONTEXT_BYTES: usize = 32 * 1024;
/// Hard upper bound for `max_context_bytes` on `POST /v1/harness/prompt`.
pub const MAX_THREAD_CONTEXT_BYTES: usize = MAX_REQUEST_MESSAGES_BYTES;
/// SSE `model` label published when a request overrides the target's canonical model,
/// so caller-chosen strings never reach the event stream.
pub const MODEL_OVERRIDE_LABEL: &str = "override";
const REQUEST_ID_PREFIX: &str = "hp-";
const REQUEST_ID_HEX_LEN: usize = 16;
mod config;
mod execution;
pub use config::{HarnessConfig, HarnessTarget, HarnessTargetKind, valid_harness_model};

/// Strict request schema for `POST /v1/harness/prompt`.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PromptBody {
    target: String,
    model: String,
    prompt: String,
    #[serde(default)]
    system: Option<String>,
    #[serde(default)]
    tools: Vec<Value>,
    #[serde(default)]
    max_tokens: Option<u32>,
    #[serde(default)]
    temperature: Option<f64>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    max_context_bytes: Option<usize>,
    task: Option<crate::context_policy::ContextTaskKind>,
    effort: Option<crate::context_policy::ContextEffort>,
    model_max_tokens: Option<u64>,
    used_tokens: Option<u64>,
    #[serde(skip)]
    frozen_tokens: u64,
    #[serde(skip)]
    recorded_web: bool,
    #[serde(skip)]
    interactive_pin: bool,
    #[serde(skip)]
    ml_isolation_override: Option<bool>,
    #[serde(default)]
    task_handoff_complete: bool,
}

mod context;
use context::assemble_thread_messages;
pub(crate) use context::{Pending, recorded_history, recorded_ml_context, resolve_model_policy};

/// A validated prompt ready to execute. Its `Debug` output carries no prompt text.
pub struct PreparedPrompt {
    request_id: String,
    target: String,
    /// SSE-safe model label from [`HarnessTarget::event_model`]; never the raw request.
    event_model: String,
    request: NativeChatRequest,
    context_action: &'static str,
    pending_lifecycle: Option<context::NativePlan>,
}

impl fmt::Debug for PreparedPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedPrompt")
            .field("request_id", &self.request_id)
            .field("target", &self.target)
            .field("request", &self.request)
            .finish_non_exhaustive()
    }
}

/// Cumulative usage across every prompt this service ran. Unknown token counts are not
/// added, and `*_unknown` counts how many successful prompts left that field unreported.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HarnessUsageTotals {
    pub prompts_ok: u64,
    pub prompts_failed: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub total_tokens_unknown: u64,
}

impl HarnessUsageTotals {
    fn record_ok(&mut self, usage: &NormalizedTokenUsage) {
        self.prompts_ok = self.prompts_ok.saturating_add(1);
        self.prompt_tokens = self
            .prompt_tokens
            .saturating_add(usage.prompt_tokens.unwrap_or_default());
        self.completion_tokens = self
            .completion_tokens
            .saturating_add(usage.completion_tokens.unwrap_or_default());
        match usage.total_tokens {
            Some(t) => self.total_tokens = self.total_tokens.saturating_add(t),
            None => self.total_tokens_unknown = self.total_tokens_unknown.saturating_add(1),
        }
    }
}

/// Holds one of the service's concurrent prompt slots until dropped.
pub struct PromptSlot {
    service: Arc<HarnessService>,
}

impl Drop for PromptSlot {
    fn drop(&mut self) {
        self.service.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Runs prompts for `POST /v1/harness/prompt`.
pub struct HarnessService {
    config: HarnessConfig,
    runner: NativeHarnessRunner,
    events: Option<EventBus>,
    in_flight: AtomicUsize,
    totals: Mutex<HarnessUsageTotals>,
    frozen_context: Option<Arc<crate::frozen_context::Store>>,
}

impl fmt::Debug for HarnessService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HarnessService")
            .field("targets", &self.config.targets.keys().collect::<Vec<_>>())
            .field("request_timeout", &self.config.request_timeout)
            .field("max_concurrent", &self.config.max_concurrent)
            .finish_non_exhaustive()
    }
}

struct Failure {
    status: u16,
    code: &'static str,
    upstream_status: Option<u16>,
}

fn classify(err: &NativeHarnessError, elapsed: Duration, timeout: Duration) -> Failure {
    let f = |status, code| Failure {
        status,
        code,
        upstream_status: None,
    };
    match err {
        NativeHarnessError::InvalidConfig(_) => f(400, "invalid_request"),
        NativeHarnessError::ForbiddenModel(_) => f(403, "forbidden_model"),
        NativeHarnessError::MissingSecret { .. } => f(503, "harness_secret_missing"),
        NativeHarnessError::UnsupportedTransport(_) => f(501, "unsupported_transport"),
        NativeHarnessError::TransportIo(msg) => {
            if msg.contains("deadline exceeded") || elapsed >= timeout {
                f(504, "upstream_timeout")
            } else if err.connect_failed() {
                f(502, "upstream_connect_failed")
            } else {
                f(502, "upstream_unavailable")
            }
        }
        NativeHarnessError::ProtocolError(_) | NativeHarnessError::InvalidResponse(_) => {
            f(502, "upstream_invalid_response")
        }
        NativeHarnessError::ResponseTooLarge { .. } => f(502, "upstream_response_too_large"),
        NativeHarnessError::HttpStatus { status, .. } => Failure {
            status: if *status == 413 { 413 } else { 502 },
            code: if *status == 413 { "protected_context_too_large" } else { "upstream_http_error" },
            upstream_status: Some(*status),
        },
    }
}

/// Redact credentials inside free text, so a completion keeps its readable parts.
///
/// Multi-word shapes (PEM private key blocks, spaced `api_key = value` /
/// `password: value` assignments, auth headers) are scrubbed over the whole text by
/// [`scrub_for_export`] first; mid-string `Bearer`/`Basic` values (quoted or bare) are
/// scrubbed next; then any single word that still looks like a key or a URL with
/// userinfo is replaced by [`REDACTED`].
pub fn redact_text(text: &str) -> String {
    redact_secret_words(&redact_inline_auth_schemes(&scrub_for_export(text, None)))
}

/// Same credential scrubbing as [`redact_text`], but local home-directory paths
/// (`C:\Users\<name>`, `/Users/<name>`, `/home/<name>`) stay as written, so they can be copied
/// and their images resolved. Only for authenticated local display (T3 chat history); exports,
/// telemetry and events keep [`redact_text`].
pub fn redact_secrets_only(text: &str) -> String {
    redact_secret_words(&redact_inline_auth_schemes(&scrub_secrets_only_cow(text)))
}

fn redact_secret_words(scrubbed: &str) -> String {
    let mut out = String::with_capacity(scrubbed.len());
    let mut word_start = None;
    let flush = |out: &mut String, word: &str| {
        if looks_like_raw_secret(word, false) {
            out.push_str(REDACTED);
        } else if has_url_credentials(word) {
            out.push_str(&strip_url_credentials(word));
        } else {
            out.push_str(word);
        }
    };
    for (i, ch) in scrubbed.char_indices() {
        if ch.is_whitespace() {
            if let Some(start) = word_start.take() {
                flush(&mut out, &scrubbed[start..i]);
            }
            out.push(ch);
        } else if word_start.is_none() {
            word_start = Some(i);
        }
    }
    if let Some(start) = word_start {
        flush(&mut out, &scrubbed[start..]);
    }
    out
}

impl HarnessService {
    /// Build a service over the zero-dependency [`LoopbackHttpTransport`], bounded by the
    /// configured request timeout.
    pub fn from_config(config: HarnessConfig) -> Self {
        let transport = LoopbackHttpTransport::new(LoopbackHttpConfig {
            read_timeout: config.request_timeout,
            ..LoopbackHttpConfig::default()
        });
        let runner = NativeHarnessRunner::new(Arc::new(transport), Arc::new(EnvSecretProvider))
            .with_request_timeout(config.request_timeout);
        Self::new(config, runner)
    }

    /// Build a service over an explicit runner (tests and embedders).
    pub fn new(config: HarnessConfig, runner: NativeHarnessRunner) -> Self {
        Self {
            config,
            runner,
            events: None,
            in_flight: AtomicUsize::new(0),
            totals: Mutex::new(HarnessUsageTotals::default()),
            frozen_context: None,
        }
    }

    pub(crate) fn with_frozen_context(mut self, store: Arc<crate::frozen_context::Store>) -> Self {
        self.frozen_context = Some(store);
        self
    }

    /// Publish redacted `harness_prompt_started` / `harness_prompt_finished` events here.
    pub fn with_events(mut self, events: EventBus) -> Self {
        self.events = Some(events);
        self
    }

    pub fn config(&self) -> &HarnessConfig {
        &self.config
    }

    /// Prompts currently running.
    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }

    pub fn usage_totals(&self) -> HarnessUsageTotals {
        *self.totals.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reserve a concurrent prompt slot, or `None` when `max_concurrent` are running.
    pub fn try_acquire(self: &Arc<Self>) -> Option<PromptSlot> {
        let max = self.config.max_concurrent;
        let mut current = self.in_flight.load(Ordering::Acquire);
        loop {
            if current >= max {
                return None;
            }
            match self.in_flight.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(PromptSlot {
                        service: Arc::clone(self),
                    });
                }
                Err(seen) => current = seen,
            }
        }
    }

    /// Validate a request body without any network I/O. Error responses are fixed
    /// strings and never echo request bytes.
    pub fn prepare(&self, body: &[u8]) -> Result<PreparedPrompt, Response> {
        self.prepare_with_sessions(body, None)
    }

    /// Validate a request body and, when `thread_id` is supplied, assemble bounded
    /// conversation history from the persisted thread in `sessions`.
    pub fn prepare_with_sessions(
        &self,
        body: &[u8],
        sessions: Option<&SessionService>,
    ) -> Result<PreparedPrompt, Response> {
        if body.is_empty() {
            return Err(error(400, "empty_body"));
        }
        if body.len() > MAX_HARNESS_BODY_BYTES {
            return Err(error(413, "payload_too_large"));
        }
        let limits = Limits {
            max_bytes: MAX_HARNESS_BODY_BYTES,
            ..Limits::default()
        };
        let value = parse_strict(body, limits).map_err(|_| error(400, "invalid_json"))?;
        let input: PromptBody =
            serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))?;
        let target = self
            .config
            .targets
            .get(&input.target)
            .ok_or_else(|| error(400, "unknown_target"))?;
        crate::managed::check(&input.target).map_err(|(status, code)| error(status, code))?;
        if !valid_harness_model(&input.model) || validate_model(&input.model).is_err() {
            return Err(error(400, "invalid_model"));
        }
        if input.prompt.trim().is_empty() {
            return Err(error(400, "empty_prompt"));
        }
        if input.system.as_deref().is_some_and(|s| s.trim().is_empty()) {
            return Err(error(400, "invalid_request"));
        }
        if let Some(max_ctx) = input.max_context_bytes
            && (max_ctx == 0 || max_ctx > MAX_THREAD_CONTEXT_BYTES)
        {
            return Err(error(400, "invalid_request"));
        }
        let provider = target.provider_target(&input.model);
        if let Err(err) = provider.validate() {
            let failure = classify(&err, Duration::ZERO, self.config.request_timeout);
            return Err(error(failure.status, failure.code));
        }
        if qwen::applies(&input.target, &provider, target.canonical_model())
            && (!input.tools.is_empty()
                || input.max_tokens.is_some_and(|n| n > qwen::MAX_COMPLETION_TOKENS)
                || input.system.as_deref().is_some_and(crate::frozen_context::reserved))
        {
            return Err(error(400, "invalid_request"));
        }
        // Stateless callers that omit `thread_id` never see any thread history; the Main
        // Console is only loaded when explicitly named.
        let target_thread_id = input.thread_id.as_deref();
        let mut window = None;
        let mut context_action = "hold";
        let mut pending_lifecycle = None;
        let messages = match target_thread_id {
            None => {
                let mut messages = Vec::with_capacity(2);
                if let Some(system) = input.system {
                    messages.push(ChatMessage::system(system));
                }
                messages.push(ChatMessage::user(input.prompt));
                messages
            }
            Some(thread_id) => {
                if validate_id(thread_id).is_err() {
                    return Err(error(400, "invalid_request"));
                }
                let Some(sessions) = sessions else {
                    return Err(error(503, "sessions_disabled"));
                };
                let thread = match sessions.get_thread(thread_id) {
                    Ok(t) => t,
                    Err(ServiceError::NotFound(_)) => return Err(error(404, "not_found")),
                    Err(ServiceError::InvalidInput(_)) => {
                        return Err(error(400, "invalid_request"));
                    }
                    Err(_) => return Err(error(500, "internal_error")),
                };
                window = Some(format!(
                    "{thread_id}:{}:{}",
                    thread.created_at,
                    thread
                        .clear_events
                        .last()
                        .map_or("", |e| e.cleared_at.as_str())
                ));
                let budget = input
                    .max_context_bytes
                    .unwrap_or(DEFAULT_THREAD_CONTEXT_BYTES);
                let ctx = context::thread_system(self, &thread, &input, budget)?;
                let store = sessions.thread_store();
                let source = store.lock().map_err(|_| error(500, "internal_error"))?.clone();
                let policy = source.context_policy().map_err(|_| error(500, "context_policy_unavailable"))?;
                let mut assembly = assemble_thread_messages(
                    &thread,
                    ctx.system,
                    input.prompt.clone(),
                    budget.saturating_sub(ctx.volatile_tail.len()),
                    &input,
                    &policy,
                    &source,
                    chrono::Utc::now(),
                )?;
                if !ctx.volatile_tail.is_empty()
                    && let Some(last) = assembly.messages.last_mut()
                {
                    crate::web_host_routes::routine::insert_before_rag_tail(
                        &mut last.content,
                        &ctx.volatile_tail,
                    );
                }
                context_action = assembly.action;
                if let Some(plan) = assembly.clear {
                    if let Some(prev_window) = window.as_deref() {
                        qwen::rotate_generation_nonce(prev_window);
                    }
                    window = Some(format!("{thread_id}:{}:{}", thread.created_at, plan.at.to_rfc3339()));
                    pending_lifecycle = Some(context::NativePlan(store, thread.id, Pending::Clear(Box::new(plan))));
                } else if let Some(pending) = assembly.projection {
                    pending_lifecycle = Some(context::NativePlan(store, thread.id, pending));
                }
                assembly.messages
            }
        };
        let mut request = NativeChatRequest::new(provider, messages);
        request.prompt_window = window;
        request.tools = input.tools;
        request.max_tokens = input.max_tokens;
        request.temperature = input.temperature;
        // Sampling ranges and NUL bytes are checked here, before a slot, a worker thread
        // or any SSE event exists for this request.
        validate_chat_request(&request).map_err(|_| error(400, "invalid_request"))?;
        let id = nonce().map_err(|_| error(500, "internal_error"))?;
        Ok(PreparedPrompt {
            request_id: format!("{REQUEST_ID_PREFIX}{}", &id[..REQUEST_ID_HEX_LEN]),
            event_model: target.event_model(&input.model),
            target: input.target,
            request,
            context_action,
            pending_lifecycle,
        })
    }
}

#[cfg(test)]
mod tests;
