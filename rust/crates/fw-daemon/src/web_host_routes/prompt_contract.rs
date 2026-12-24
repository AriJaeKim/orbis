//! Prompt execution contracts and sanitized backend errors.

use super::*;

/// How to deliver a prompt when its thread is already running a turn. When the thread
/// is idle, both modes start a normal turn.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PromptDeliveryMode {
    /// Add the text to the running turn, or queue it when the agent cannot read it yet.
    Steer,
    /// Stop the running turn, then start a new one with this prompt.
    Interrupt,
}

/// Raw JSON payload accepted by `POST /v1/prompt`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptRequest {
    #[serde(default)]
    pub target_node: Option<String>,
    #[serde(default, rename = "async")]
    pub asynchronous: bool,
    #[serde(default, deserialize_with = "crate::http::client_request_id")]
    pub client_request_id: Option<String>,
    #[serde(default)]
    pub core_id: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// Claude `--permission-mode` for native `claude -p` turns (`default`, `acceptEdits`,
    /// `dontAsk`, `bypassPermissions`).
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub attachments: Vec<Value>,
    #[serde(default)]
    pub history: Option<Vec<Value>>,
    #[serde(default)]
    pub resolved_model: Option<String>,
    #[serde(default)]
    pub env: Option<String>,
    #[serde(default)]
    pub clarify: Option<bool>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub read_only: Option<bool>,
    #[serde(default)]
    pub prompt_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Create this thread and send the prompt to it. Excludes `thread_id`. A retry
    /// with the same thread id, or the same request id, reuses the thread.
    #[serde(default)]
    pub(crate) create_thread: Option<crate::http::CreateThreadBody>,
    /// Dispatch using the stored thread's settings/history and save the turn there.
    #[serde(default)]
    pub record_in_thread: bool,
    /// Keep the request's own routing but save the prompt and its outcome in the thread.
    #[serde(default)]
    pub log_in_thread: bool,
    #[serde(default)]
    pub touched_paths: Vec<String>,
    #[serde(default)]
    pub touches_ml: Option<bool>,
    #[serde(default)]
    pub prompt_context: Option<String>,
    #[serde(default)]
    pub task_packet: Option<fw_contract::delegation_contract::TaskPacket>,
    #[serde(default)]
    pub ad_hoc: Option<bool>,
    #[serde(default)]
    pub save_to_backlog: Option<bool>,
    #[serde(default)]
    pub rag_auto_inject: Option<bool>,
    #[serde(default)]
    pub device_tier: Option<String>,
    #[serde(default)]
    pub delegate_mode: Option<String>,
    #[serde(default)]
    pub max_agents: Option<String>,
    #[serde(default)]
    pub delivery_mode: Option<PromptDeliveryMode>,
}

/// Permission a provider CLI gets when nobody can answer an approval prompt.
///
/// Every task type and provider starts at full access. A thread or managed limit
/// lowers it, and an explicit Plan or read-only request always wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadlessMode {
    /// Antigravity's own `--mode`, which stays separate from the access level.
    pub(crate) mode: AgyMode,
    pub(crate) access: PermissionMode,
}

impl Default for HeadlessMode {
    /// For requests that never start a provider CLI. It can edit files but not
    /// skip permission checks.
    fn default() -> Self {
        Self::resolve(None, false, Some(RuntimeMode::AutoAcceptEdits))
    }
}

impl HeadlessMode {
    pub(crate) fn resolve(
        requested: Option<&str>,
        read_only: bool,
        ceiling: Option<RuntimeMode>,
    ) -> Self {
        let plan = AgyMode::resolve(requested, read_only, None) == AgyMode::Plan;
        Self {
            mode: AgyMode::resolve(requested, read_only, ceiling),
            access: if plan { PermissionMode::ReadOnly } else { PermissionMode::from_ceiling(ceiling) },
        }
    }

    /// Lower this to `limit`. It can never raise access.
    pub(crate) fn limit(self, limit: PermissionMode) -> Self {
        let access = self.access.min(limit);
        let ceiling = Some(access.dispatch_modes().runtime_mode);
        Self { mode: AgyMode::resolve(Some(self.mode.as_str()), false, ceiling), access }
    }

    /// Apply managed policy as it reads at launch.
    pub(super) fn clamp(self, ceiling: Option<RuntimeMode>) -> Self {
        self.limit(PermissionMode::from_ceiling(ceiling))
    }

    pub(crate) fn skip_permissions(self) -> bool {
        self.access == PermissionMode::FullAccess && self.mode != AgyMode::Plan
    }
}

/// Validated, provider-resolved prompt request passed to [`PromptExecutor`].
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPromptRequest {
    pub prompt: String,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub project: Option<String>,
    pub attachments: Vec<Value>,
    pub history: Vec<ChatMessage>,
    pub prompt_id: Option<String>,
    /// Extra limit for Claude only, from the request or [`CLAUDE_PERMISSION_MODE_ENV`].
    /// It is kept across fallbacks and can lower [`Self::agy_mode`] but not raise it.
    pub permission_mode: Option<ClaudePermissionMode>,
    /// Permission for whichever provider runs, including after a fallback. The field
    /// keeps its original name although it now covers every provider.
    pub agy_mode: HeadlessMode,
}

/// Result returned by a [`PromptExecutor`] implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptExecutionOutput {
    pub reply: String,
    pub provider: String,
    pub model: String,
    /// Optional executor-measured latency; when `None`, the route measures wall time.
    pub latency_ms: Option<u64>,
}

/// Structured allowlisted error code returned when an explicit local or Colab slot is busy.
pub const PROVIDER_BUSY_ERROR_CODE: &str = "provider_busy";
/// Maximum number of provider/model attempts in a single Auto-mode prompt dispatch.
pub const MAX_AUTO_FALLBACK_CANDIDATES: usize = 3;
/// Default `Retry-After` header value (in seconds) returned with HTTP 429 `provider_busy`.
pub const PROVIDER_BUSY_RETRY_AFTER_SECS: u64 = 5;
pub(super) const LOCAL_PROVIDER_BUSY_MESSAGE: &str =
    "Local LLM provider is busy with another task; retry shortly or use Auto.";
pub(super) const COLAB_PROVIDER_BUSY_MESSAGE: &str =
    "Colab provider is busy with another task; retry shortly or use Auto.";
pub(super) const GENERIC_PROVIDER_BUSY_MESSAGE: &str =
    "Local/Colab provider is busy with another task; retry shortly or use Auto.";

/// Error returned by a [`PromptExecutor`] implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptError {
    InvalidInput(String),
    ForbiddenModel(String),
    QuotaExhausted(String),
    Busy(String),
    Unavailable(String),
    Timeout(String),
    /// The provider answered with an HTTP 5xx/529 or reported that it is overloaded.
    ProviderOutage(String),
    Backend(String),
}

impl fmt::Display for PromptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg)
            | Self::ForbiddenModel(msg)
            | Self::QuotaExhausted(msg)
            | Self::Busy(msg)
            | Self::Unavailable(msg)
            | Self::Timeout(msg)
            | Self::ProviderOutage(msg)
            | Self::Backend(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for PromptError {}

/// Fixed, prompt-free text for retry trace events (never raw provider stderr).
pub(super) fn retry_trace_detail(err: &PromptError) -> String {
    match err {
        PromptError::InvalidInput(msg) if msg == "protected_context_too_large" => msg.clone(),
        PromptError::InvalidInput(msg)
            if msg == crate::custom_harnesses::CUSTOM_HARNESS_PERMISSION_ERROR =>
        {
            "custom_harness_requires_full_access: Custom harnesses cannot enforce permission limits below full_access or plan mode.".to_owned()
        }
        PromptError::InvalidInput(msg) if msg == "prompt_interrupted" => {
            "prompt_interrupted: The prompt was interrupted.".to_owned()
        }
        PromptError::ForbiddenModel(_) => "forbidden_model: The provider rejected the model.".to_owned(),
        PromptError::Backend(raw) => {
            if let Some(exit) = CliExit::parse(raw)
                && let Some(msg) = exit.actionable_message()
            {
                return format!("cli_failed: {msg}");
            }
            if cli_runner_io::known_agy_status(raw) {
                return raw.clone();
            }
            let f = BackendFailure::classify(raw);
            format!("{}: {}", f.reason(), f.message())
        }
        PromptError::Unavailable(msg) if msg == VISION_UNAVAILABLE_DETAIL => msg.clone(),
        PromptError::Unavailable(_) => "unavailable: The provider is unavailable.".to_owned(),
        PromptError::QuotaExhausted(_) => {
            "quota_exhausted: The provider quota is exhausted.".to_owned()
        }
        PromptError::Busy(_) => "busy: The provider is busy.".to_owned(),
        PromptError::Timeout(_) => "timeout: The provider timed out.".to_owned(),
        PromptError::ProviderOutage(_) => {
            "provider_outage: The provider is temporarily unavailable.".to_owned()
        }
        _ => "error: The provider returned an error.".to_owned(),
    }
}

impl PromptError {
    pub(super) fn permits_loopback_retry(&self, primary_is_cloud: bool, is_auto: bool) -> bool {
        match self {
            Self::Unavailable(_) => true,
            Self::Busy(_) => is_auto,
            Self::Timeout(_) | Self::ProviderOutage(_) => primary_is_cloud,
            Self::Backend(reason) => {
                primary_is_cloud
                    && BackendFailure::classify(reason).permits_cloud_to_loopback_retry()
            }
            _ => false,
        }
    }
}

pub(super) const AGY_NEEDS_PERMISSION: &str = "agy_status_needs_permission";

/// Stable, user-safe classification of a [`PromptError::Backend`] message.
///
/// Backend messages can carry redacted provider stderr, so the HTTP layer never echoes them.
/// Instead it reports this fixed `reason` code and a static human-readable `message`, which lets
/// clients (including the mobile chat) explain *why* a prompt failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BackendFailure {
    /// Replaying the initial request would discard an acknowledged mid-turn correction.
    SteeredTurnFailed,
    /// The provider finished but produced no reply text.
    EmptyReply,
    /// The cloud CLI exited unsuccessfully (non-zero exit or error on stderr).
    CliFailed,
    /// The daemon lost its pipes to the cloud CLI process.
    CliIo,
    /// The cloud CLI reported an error result in its output stream.
    CliError,
    /// The cloud CLI produced more output than the daemon accepts.
    OutputTooLarge,
    /// A headless tool call needed interactive approval.
    AgyNeedsPermission,
    /// The Antigravity CLI returned malformed JSON or an error status.
    AgyError,
    /// The local model returned an error.
    LocalModel,
    /// The model harness returned a malformed response.
    HarnessResponse,
    /// Anything not recognised above.
    Unknown,
}

impl BackendFailure {
    pub(super) fn classify(msg: &str) -> Self {
        match msg {
            CLI_EMPTY_OUTPUT | AGY_EMPTY_OUTPUT | AGY_EMPTY_REPLY => Self::EmptyReply,
            "steered_turn_failed" => Self::SteeredTurnFailed,
            "cli_output_too_large" => Self::OutputTooLarge,
            "cli_wait_failed"
            | "cli_stdout_unavailable"
            | "cli_stderr_unavailable"
            | "cli_stdout_read_failed" => Self::CliIo,
            "cli_result_error" => Self::CliError,
            "loopback_backend_error" => Self::LocalModel,
            "missing content in harness response" => Self::HarnessResponse,
            m if m.starts_with("cli_failed") => Self::CliFailed,
            m if m.starts_with("cli_status_") || m.starts_with("cli_error") => Self::CliError,
            AGY_NEEDS_PERMISSION => Self::AgyNeedsPermission,
            m if m.starts_with("agy_") => Self::AgyError,
            m if m.starts_with("invalid harness response") => Self::HarnessResponse,
            _ => Self::Unknown,
        }
    }

    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::SteeredTurnFailed => "steered_turn_failed",
            Self::EmptyReply => "empty_reply",
            Self::CliFailed => "cli_failed",
            Self::CliIo => "cli_io_error",
            Self::CliError => "cli_error",
            Self::OutputTooLarge => "output_too_large",
            Self::AgyNeedsPermission => AGY_NEEDS_PERMISSION,
            Self::AgyError => "agy_error",
            Self::LocalModel => "local_model_error",
            Self::HarnessResponse => "harness_bad_response",
            Self::Unknown => "unknown",
        }
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::SteeredTurnFailed => {
                "The turn failed after accepting your correction. Check the thread before retrying. The original prompt was not resent."
            }
            Self::EmptyReply => {
                "The model finished without a reply. Try again or pick another model."
            }
            Self::CliFailed => {
                "The provider's command-line tool failed (it may be updating or signed out). Try again or pick another model."
            }
            Self::CliIo => {
                "Fleet Watch lost contact with the provider's command-line tool. Try again."
            }
            Self::CliError => {
                "The provider reported an error for this prompt. Try again or pick another model."
            }
            Self::OutputTooLarge => "The reply was too large to return. Ask for a shorter answer.",
            Self::AgyNeedsPermission => {
                "Antigravity blocked a tool because it could not ask for permission in this session. Try again in an interactive session."
            }
            Self::AgyError => {
                "The Antigravity provider returned an error. Try again or pick another model."
            }
            Self::LocalModel => {
                "The local model returned an error. Check that it is running, or pick a cloud model."
            }
            Self::HarnessResponse => {
                "The model returned a response Fleet Watch could not read. Try again."
            }
            Self::Unknown => {
                "The model backend returned an error. Try again or pick another model."
            }
        }
    }

    /// Whether an Auto prompt whose cloud primary failed this way should retry on the local tier.
    /// Transient CLI failures (crash, update in progress, broken pipe, error status) are worth a
    /// local retry; oversized output and local/harness failures are not.
    pub(super) fn permits_cloud_to_loopback_retry(self) -> bool {
        matches!(
            self,
            Self::EmptyReply | Self::CliFailed | Self::CliIo | Self::CliError | Self::AgyError
        )
    }
}

/// 502 body for a [`PromptError::Backend`]: fixed `code`, plus a sanitized `reason` and `message`.
pub(super) fn prompt_backend_error_response(raw: &str) -> Response {
    let failure = BackendFailure::classify(raw);
    let mut error = json!({
        "code": "prompt_backend_error", "reason": failure.reason(), "message": failure.message(),
    });
    if cli_runner_io::known_agy_status(raw) {
        error["detail"] = json!(raw);
    }
    if matches!(failure, BackendFailure::CliFailed)
        && let Some((_, detail)) = raw.strip_suffix(')').and_then(|s| s.rsplit_once(", "))
        && is_cli_failure_detail(detail)
    {
        error["detail"] = json!(detail);
    }
    cli_error_response(502, error, raw)
}

pub(super) fn cli_error_response(status: u16, mut error: Value, raw: &str) -> Response {
    if let Some(exit) = CliExit::parse(raw) {
        if status == 502 {
            error["detail"] = json!(exit.failure_category);
            if let Some(msg) = exit.actionable_message() {
                error["message"] = json!(msg);
            }
        }
        if let (Some(fields), Value::Object(receipt)) = (error.as_object_mut(), json!(exit)) {
            fields.extend(receipt);
        }
    }
    json_response(status, &json!({"schema_version": SCHEMA_VERSION, "error": error}))
}

pub(crate) fn is_backend_failure_reason(reason: &str) -> bool {
    use BackendFailure::*;
    [
        SteeredTurnFailed,
        EmptyReply,
        CliFailed,
        CliIo,
        CliError,
        OutputTooLarge,
        AgyNeedsPermission,
        AgyError,
        LocalModel,
        HarnessResponse,
        Unknown,
    ]
    .into_iter()
    .any(|failure| failure.reason() == reason)
}

pub(crate) fn is_cli_failure_detail(detail: &str) -> bool {
    matches!(
        detail,
        "permission_denied"
            | "authentication"
            | "auth_error"
            | "ambiguous_output"
            | "invalid_arguments"
            | "terminated"
            | "process_error"
    )
}

/// Injectable backend that executes validated prompts for `POST /v1/prompt`.
pub trait PromptExecutor: Send + Sync {
    /// Concrete target used when an explicit local request omits its model.
    fn loopback_default(&self, _provider: &str) -> Option<(&str, &str)> {
        None
    }

    /// Only argv-based prompt transports need the CLI handoff preflight.
    fn uses_cli_arguments(&self, _request: &ResolvedPromptRequest, _task_routed: bool) -> bool {
        false
    }

    /// Byte budget for history formatted by `format_history_with_budget`. `None`
    /// means the transport sends the request's own history messages.
    fn history_limit(&self, request: &ResolvedPromptRequest, task_routed: bool) -> Option<usize> {
        self.uses_cli_arguments(request, task_routed).then(|| cli_history_limit(&request.prompt))
    }

    /// Apply once before policy evaluation so retries use the same rule snapshot.
    fn append_project_rules(&self, _project: Option<&str>, _prompt: &mut String) {}

    fn execute(
        &self,
        request: &ResolvedPromptRequest,
    ) -> Result<PromptExecutionOutput, PromptError>;

    /// Execute a validated prompt while optionally emitting real-time [`PromptTraceEvent`]
    /// entries into `trace_store` when `request.prompt_id` is set.
    fn execute_with_trace(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let _ = trace_store;
        self.execute(request)
    }

    /// Execute a validated `"auto"` prompt honoring [`AutoRoutePolicy`] constraints.
    /// Defaults to [`PromptExecutor::execute_with_trace`] for custom/mock executors.
    fn execute_auto_with_context(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
        auto_policy: &AutoRoutePolicy,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let _ = auto_policy;
        self.execute_with_trace(request, trace_store)
    }

    /// Report submission only after local admission. Opaque executors are treated
    /// conservatively: once called, a transport failure may have followed delivery.
    fn execute_with_handoff(
        &self,
        request: &ResolvedPromptRequest,
        trace: Option<&PromptTraceStore>,
        policy: Option<&AutoRoutePolicy>,
        handoff: &mut dyn FnMut(),
    ) -> Result<PromptExecutionOutput, PromptError> {
        handoff();
        match policy {
            Some(policy) => self.execute_auto_with_context(request, trace, policy),
            None => self.execute_with_trace(request, trace),
        }
    }

    /// Whether this executor supports direct `"auto"` loopback fallback when cloud
    /// quota evaluation yields no eligible cloud provider (e.g. unconfigured or all
    /// cloud providers capped/held). Defaults to `false` so generic/cloud executors
    /// fail closed with `503 no_eligible_provider`.
    fn supports_local_auto_fallback(&self) -> bool {
        false
    }

    /// Probe only after a failed Auto attempt.
    fn loopback_retry_available(&self, _policy: &AutoRoutePolicy, _model: Option<&str>) -> bool {
        self.supports_local_auto_fallback()
    }

    /// Whether this executor can dispatch an image to the selected cloud provider.
    fn vision_provider_available(&self, provider: &str) -> bool {
        is_vision_provider(provider)
    }

    /// Optional live snapshot of per-provider work-slot occupancy for `/v1/status` diagnostics.
    fn provider_slot_snapshot(&self) -> Option<ProviderSlotSnapshot> {
        None
    }
}
