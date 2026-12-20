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
const LOOPBACK_SCHEME: &str = "http://";
const CONFIG_FILE: &str = "config.json";

/// Kind of loopback inference server a configured target points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessTargetKind {
    /// Bonsai `llama-server` (defaults to [`DEFAULT_BONSAI_BASE_URL`]).
    BonsaiLocal,
    /// Ollama, LM Studio or any other loopback OpenAI-compatible server.
    OpenAiCompatibleLocal,
}

/// One operator-configured loopback target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessTarget {
    pub kind: HarnessTargetKind,
    pub base_url: String,
    /// Operator-configured canonical model name (`targets.<name>.model`), checked with
    /// [`valid_harness_model`]. Bonsai targets fall back to [`DEFAULT_BONSAI_MODEL`].
    pub model: Option<String>,
}

impl HarnessTarget {
    /// The default Bonsai target.
    pub fn bonsai_default() -> Self {
        Self {
            kind: HarnessTargetKind::BonsaiLocal,
            base_url: DEFAULT_BONSAI_BASE_URL.to_owned(),
            model: None,
        }
    }

    /// The operator-side model name for this target, if one is known. Only this name
    /// (never a caller-supplied string) is published on the SSE stream.
    pub fn canonical_model(&self) -> Option<&str> {
        match (&self.model, self.kind) {
            (Some(model), _) => Some(model),
            (None, HarnessTargetKind::BonsaiLocal) => Some(DEFAULT_BONSAI_MODEL),
            (None, HarnessTargetKind::OpenAiCompatibleLocal) => None,
        }
    }

    /// SSE label for a prompt that asked for `requested`: the canonical model when the
    /// request matches it, otherwise the fixed [`MODEL_OVERRIDE_LABEL`].
    pub fn event_model(&self, requested: &str) -> String {
        match self.canonical_model() {
            Some(canonical) if canonical == requested => canonical.to_owned(),
            _ => MODEL_OVERRIDE_LABEL.to_owned(),
        }
    }

    /// Build the [`NativeProviderTarget`] for one request model.
    pub fn provider_target(&self, model: &str) -> NativeProviderTarget {
        match self.kind {
            HarnessTargetKind::BonsaiLocal => NativeProviderTarget::BonsaiLocal {
                base_url: self.base_url.clone(),
                model: model.to_owned(),
            },
            HarnessTargetKind::OpenAiCompatibleLocal => NativeProviderTarget::OllamaLocal {
                base_url: self.base_url.clone(),
                model: model.to_owned(),
            },
        }
    }
}

/// Opt-in switch and settings for `POST /v1/harness/prompt` (`native_harness` in config.json).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessConfig {
    /// Off by default. Only JSON `true` enables the route.
    pub enabled: bool,
    pub targets: BTreeMap<String, HarnessTarget>,
    /// End-to-end deadline for each prompt (connect, write and read).
    pub request_timeout: Duration,
    pub max_concurrent: usize,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            targets: BTreeMap::from([(
                DEFAULT_HARNESS_TARGET.to_owned(),
                HarnessTarget::bonsai_default(),
            )]),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_concurrent: DEFAULT_MAX_CONCURRENT_PROMPTS,
        }
    }
}

fn valid_target_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_TARGET_NAME_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Strict model-name allowlist, equivalent to `^[A-Za-z0-9._:/-]{1,64}$`, for both
/// caller overrides and configured canonical names.
pub fn valid_harness_model(model: &str) -> bool {
    (1..=MAX_HARNESS_MODEL_LEN).contains(&model.len())
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
}

fn parse_target(name: &str, value: &Value) -> io::Result<HarnessTarget> {
    let Value::Object(map) = value else {
        return Err(invalid(format!(
            "native_harness.targets.{name} must be an object"
        )));
    };
    if map
        .keys()
        .any(|k| !matches!(k.as_str(), "kind" | "base_url" | "model"))
    {
        return Err(invalid(format!(
            "native_harness.targets.{name} accepts only kind, base_url and model"
        )));
    }
    let model = match map.get("model") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if valid_harness_model(s) && validate_model(s).is_ok() => {
            Some(s.clone())
        }
        _ => {
            return Err(invalid(format!(
                "native_harness.targets.{name}.model must be 1..={MAX_HARNESS_MODEL_LEN} of \
                 [A-Za-z0-9._:/-]"
            )));
        }
    };
    let kind = match map.get("kind").and_then(Value::as_str) {
        Some("bonsai_local") => HarnessTargetKind::BonsaiLocal,
        Some("ollama_local" | "openai_compatible_local") => {
            HarnessTargetKind::OpenAiCompatibleLocal
        }
        Some("open_ai_api_key" | "gemini_vertex_byok") => {
            return Err(invalid(format!(
                "native_harness.targets.{name}: cloud BYOK targets need a TLS transport; \
                 only loopback targets are served"
            )));
        }
        _ => {
            return Err(invalid(format!(
                "native_harness.targets.{name}.kind must be bonsai_local, ollama_local or \
                 openai_compatible_local"
            )));
        }
    };
    let base_url = match (map.get("base_url"), kind) {
        (None | Some(Value::Null), HarnessTargetKind::BonsaiLocal) => {
            DEFAULT_BONSAI_BASE_URL.to_owned()
        }
        (Some(Value::String(s)), _) => s.clone(),
        _ => {
            return Err(invalid(format!(
                "native_harness.targets.{name}.base_url must be a string"
            )));
        }
    };
    let target = HarnessTarget {
        kind,
        base_url,
        model,
    };
    // The URL is never echoed: it may carry pasted credentials. Only plain http:// is
    // accepted because the zero-dependency transport has no TLS.
    let plain_http = target
        .base_url
        .get(..LOOPBACK_SCHEME.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(LOOPBACK_SCHEME));
    if !plain_http
        || target
            .provider_target(DEFAULT_BONSAI_MODEL)
            .validate()
            .is_err()
    {
        return Err(invalid(format!(
            "native_harness.targets.{name}.base_url must be an http:// loopback URL"
        )));
    }
    Ok(target)
}

impl HarnessConfig {
    /// Read the switch from a parsed config.json. Disabled unless `enabled` is JSON `true`;
    /// when enabled, every malformed field fails closed with an error.
    pub fn from_config(config: &Value) -> io::Result<Self> {
        let section = &config[HARNESS_CONFIG_KEY];
        if section["enabled"] != Value::Bool(true) {
            return Ok(Self::default());
        }
        let mut out = Self {
            enabled: true,
            ..Self::default()
        };
        match &section["request_timeout_s"] {
            Value::Null => {}
            v => {
                let secs = v
                    .as_u64()
                    .filter(|s| (1..=MAX_HARNESS_TIMEOUT_S).contains(s))
                    .ok_or_else(|| {
                        invalid(format!(
                            "native_harness.request_timeout_s must be an integer in 1..={MAX_HARNESS_TIMEOUT_S}"
                        ))
                    })?;
                out.request_timeout = Duration::from_secs(secs);
            }
        }
        match &section["max_concurrent"] {
            Value::Null => {}
            v => {
                out.max_concurrent = v
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|n| (1..=MAX_CONCURRENT_PROMPTS_LIMIT).contains(n))
                    .ok_or_else(|| {
                        invalid(format!(
                            "native_harness.max_concurrent must be an integer in 1..={MAX_CONCURRENT_PROMPTS_LIMIT}"
                        ))
                    })?;
            }
        }
        match &section["targets"] {
            Value::Null => {}
            Value::Object(map) => {
                if map.is_empty() || map.len() > MAX_HARNESS_TARGETS {
                    return Err(invalid(format!(
                        "native_harness.targets must list 1..={MAX_HARNESS_TARGETS} targets"
                    )));
                }
                let mut targets = BTreeMap::new();
                for (name, value) in map {
                    if !valid_target_name(name) {
                        return Err(invalid(
                            "native_harness.targets names must be 1..=64 of [a-z0-9_-]",
                        ));
                    }
                    targets.insert(name.clone(), parse_target(name, value)?);
                }
                out.targets = targets;
            }
            _ => return Err(invalid("native_harness.targets must be an object")),
        }
        Ok(out)
    }

    /// Load from `<skill_dir>/config.json`. A missing or unreadable file leaves it off.
    pub fn load(skill_dir: &Path) -> io::Result<Self> {
        let limits = Limits::default();
        let parsed = verify_dir_no_reparse(skill_dir)
            .and_then(|()| read(&skill_dir.join(CONFIG_FILE), limits.max_bytes))
            .ok()
            .and_then(|b| parse_strict(&b, limits).ok());
        match parsed {
            Some(config) => Self::from_config(&config),
            None => Ok(Self::default()),
        }
    }
}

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
    deferred_placement: bool,
    #[serde(default)]
    task_handoff_complete: bool,
}

mod context;
use context::assemble_thread_messages;
pub(crate) use context::{Pending, recorded_history, recorded_ml_context};

/// A validated prompt ready to execute. Its `Debug` output carries no prompt text.
pub struct PreparedPrompt {
    request_id: String,
    target: String,
    /// SSE-safe model label from [`HarnessTarget::event_model`]; never the raw request.
    event_model: String,
    request: NativeChatRequest,
    context_action: &'static str,
    pending_lifecycle: Option<(Arc<Mutex<crate::threads::ThreadStore>>, context::Pending)>,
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
            status: 502,
            code: "upstream_http_error",
            upstream_status: Some(*status),
        },
    }
}

fn elapsed_ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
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

fn usage_json(usage: &NormalizedTokenUsage) -> Value {
    json!({
        "prompt_tokens": usage.prompt_tokens,
        "completion_tokens": usage.completion_tokens,
        "total_tokens": usage.total_tokens,
    })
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
                let system = context::thread_system(self, &thread, &input, budget)?;
                let store = sessions.thread_store();
                let source = store.lock().map_err(|_| error(500, "internal_error"))?.clone();
                let policy = source.context_policy().map_err(|_| error(500, "context_policy_unavailable"))?;
                let assembly = assemble_thread_messages(
                    &thread, system, input.prompt.clone(), budget, &input, &policy, &source, chrono::Utc::now(),
                )?;
                context_action = assembly.action;
                if let Some(plan) = assembly.clear {
                    window = Some(format!("{thread_id}:{}:{}", thread.created_at, plan.at.to_rfc3339()));
                    pending_lifecycle = Some((store, context::Pending::Clear(Box::new(plan))));
                } else if let Some(pending) = assembly.projection {
                    pending_lifecycle = Some((store, pending));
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

    fn publish(&self, event: LiveEvent) {
        if let Some(bus) = &self.events {
            bus.publish(event);
        }
    }

    /// Run a prepared prompt and build the response. Emits one started and one finished
    /// event; neither carries prompt or completion text.
    pub fn execute(&self, prompt: PreparedPrompt) -> Response {
        self.execute_cancellable(prompt, &|| false, &mut || {})
    }

    fn execute_cancellable(
        &self,
        mut prompt: PreparedPrompt,
        cancelled: &dyn Fn() -> bool,
        handoff: &mut dyn FnMut(),
    ) -> Response {
        let configured = self.config.targets.get(&prompt.target).and_then(HarnessTarget::canonical_model);
        let local_qwen = qwen::applies(&prompt.target, &prompt.request.target, configured);
        if local_qwen && let Err(err) = qwen::prepare(&mut prompt.request) {
            let failure = classify(&err, Duration::ZERO, self.config.request_timeout);
            return error(failure.status, failure.code);
        }
        if cancelled() {
            return error(409, "prompt_interrupted");
        }
        let PreparedPrompt {
            request_id,
            target,
            event_model: model,
            request,
            context_action,
            pending_lifecycle,
        } = prompt;
        if let Some((store, plan)) = pending_lifecycle {
            let Ok(store) = store.lock() else { return error(500, "threads_unavailable") };
            if let Err(response) = plan.commit(&store) { return response }
        }
        self.publish(LiveEvent::HarnessPromptStarted {
            request_id: request_id.clone(),
            target: target.clone(),
            model: model.clone(),
        });
        let started = Instant::now();
        let result = self.runner.deadline().and_then(|deadline| {
            self.runner.complete_until(&request, deadline, cancelled, handoff)
        }).and_then(|response| {
            if local_qwen {
                qwen::check_reply(&response, local_qwen)?;
            }
            Ok(response)
        });
        drop(request);
        let elapsed = started.elapsed();
        let ms = elapsed_ms(elapsed);
        match result {
            Ok(NativeChatResponse {
                model: served_model,
                content,
                finish_reason,
                usage,
                ..
            }) => {
                self.totals
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .record_ok(&usage);
                self.publish(LiveEvent::HarnessPromptFinished {
                    request_id: request_id.clone(),
                    target: target.clone(),
                    model: model.clone(),
                    outcome: "ok".into(),
                    elapsed_ms: ms,
                    upstream_status: None,
                    prompt_tokens: usage.prompt_tokens,
                    completion_tokens: usage.completion_tokens,
                    total_tokens: usage.total_tokens,
                });
                json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "request_id": request_id,
                        "target": target,
                        "model": redact_text(&served_model),
                        "content": redact_text(&content),
                        "finish_reason": finish_reason.as_deref().map(redact_text),
                        "usage": usage_json(&usage),
                        "context_action": context_action,
                        "elapsed_ms": ms,
                    }),
                )
            }
            Err(err) => {
                let failure = if cancelled() {
                    Failure { status: 409, code: "prompt_interrupted", upstream_status: None }
                } else {
                    classify(&err, elapsed, self.config.request_timeout)
                };
                {
                    let mut totals = self.totals.lock().unwrap_or_else(|e| e.into_inner());
                    totals.prompts_failed = totals.prompts_failed.saturating_add(1);
                }
                self.publish(LiveEvent::HarnessPromptFinished {
                    request_id: request_id.clone(),
                    target,
                    model,
                    outcome: failure.code.into(),
                    elapsed_ms: ms,
                    upstream_status: failure.upstream_status,
                    prompt_tokens: None,
                    completion_tokens: None,
                    total_tokens: None,
                });
                let mut err_obj = Map::new();
                err_obj.insert("code".into(), json!(failure.code));
                if let Some(status) = failure.upstream_status {
                    err_obj.insert("upstream_status".into(), json!(status));
                }
                json_response(
                    failure.status,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "error": Value::Object(err_obj),
                        "request_id": request_id,
                        "elapsed_ms": ms,
                    }),
                )
            }
        }
    }

    /// Validate, reserve a slot, and run one request synchronously.
    pub fn handle(self: &Arc<Self>, body: &[u8]) -> Response {
        self.handle_with_history(body, &[], &|| false, &mut || {})
    }

    pub(crate) fn handle_with_history(
        self: &Arc<Self>, body: &[u8], history: &[ChatMessage], cancelled: &dyn Fn() -> bool,
        handoff: &mut dyn FnMut(),
    ) -> Response {
        let mut prepared = match self.prepare(body) {
            Ok(p) => p,
            Err(r) => return r,
        };
        if !history.is_empty() {
            prepared.request.messages.splice(..0, history.iter().cloned());
            if validate_chat_request(&prepared.request).is_err() {
                return error(400, "invalid_request");
            }
        }
        let Some(_slot) = self.try_acquire() else {
            return error(429, "harness_busy");
        };
        self.execute_cancellable(prepared, cancelled, handoff)
    }
}

#[cfg(test)]
mod tests;
