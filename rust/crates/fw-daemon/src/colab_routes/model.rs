use super::*;

const MAX_COLAB_ERROR_DETAIL_CHARS: usize = 240;

/// Live lifecycle state of a Colab GPU runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColabRuntimeState {
    Running,
    Stopped,
    Starting,
    /// A stop runner is in flight; teardown is not yet verified.
    Stopping,
    Unknown,
}

/// Supported Colab GPU hardware tiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuTier {
    T4,
    L4,
    A100,
    G4,
    H100,
}

impl GpuTier {
    /// A100 and G4 retain the previous 50 CU fallback alongside H100.
    pub const fn runtime_cap(self) -> f64 {
        match self {
            Self::T4 => crate::colab_pacing::DEFAULT_T4_CAP_CU,
            Self::L4 => 25.0,
            Self::A100 | Self::G4 | Self::H100 => 50.0,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::T4 => "t4",
            Self::L4 => "l4",
            Self::A100 => "a100",
            Self::G4 => "g4",
            Self::H100 => "h100",
        }
    }
}

/// Live Colab runtime status returned by `/v1/colab/*` endpoints.
///
/// Unknown CU readings (`settled_cu`, `cap_cu`) are represented as `None`
/// (JSON `null`) and are never coerced to `0`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColabStatus {
    #[serde(default)]
    pub lock_held: bool,
    #[serde(default)]
    pub per_runtime_cu_cap: Option<f64>,
    #[serde(default)]
    pub fleet: Option<RuntimeFleet>,
    pub status: ColabRuntimeState,
    pub gpu_tier: Option<GpuTier>,
    pub model: Option<String>,
    pub settled_cu: Option<f64>,
    #[serde(default)]
    pub daily_settled_cu: Option<f64>,
    pub cap_cu: Option<f64>,
    pub daily_cu_cap: Option<f64>,
    pub idle_timeout_s: Option<u64>,
    pub always_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl ColabStatus {
    /// Fail-safe unknown status. Leaves CU fields `None` (never `0.0`).
    pub const fn unknown() -> Self {
        Self {
            lock_held: false,
            per_runtime_cu_cap: None,
            fleet: None,
            status: ColabRuntimeState::Unknown,
            gpu_tier: None,
            model: None,
            settled_cu: None,
            daily_settled_cu: None,
            cap_cu: None,
            daily_cu_cap: None,
            idle_timeout_s: None,
            always_active: false,
            last_error: None,
        }
    }

    /// Normalize non-finite or invalid CU values to `None` (unknown) rather
    /// than coercing them to `0.0`.
    pub fn sanitized(mut self) -> Self {
        self.settled_cu = sanitize_cu(self.settled_cu);
        self.daily_settled_cu = sanitize_cu(self.daily_settled_cu);
        self.cap_cu = sanitize_cu(self.cap_cu);
        self.daily_cu_cap = sanitize_positive_cu(self.daily_cu_cap);
        self.last_error = self
            .last_error
            .as_deref()
            .and_then(sanitize_colab_error_detail);
        self
    }
}

pub(super) fn sanitize_colab_error_detail(raw: &str) -> Option<String> {
    let scrubbed = crate::colab_redact::scrub_colab_text(raw);
    let raw = scrubbed.as_str();
    let mut out = String::new();
    let mut prev_ws = false;
    let mut count = 0usize;
    for ch in raw.chars() {
        let normalized = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if normalized == ' ' {
            if out.is_empty() || prev_ws {
                continue;
            }
            prev_ws = true;
        } else {
            prev_ws = false;
        }
        if count >= MAX_COLAB_ERROR_DETAIL_CHARS {
            break;
        }
        out.push(normalized);
        count += 1;
    }
    let trimmed = out.trim_end();
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == out.len() {
        Some(out)
    } else {
        Some(trimmed.to_owned())
    }
}

pub(super) fn summarize_colab_error(err: &ColabError) -> String {
    match err {
        ColabError::Unavailable(detail)
        | ColabError::InvalidRequest(detail)
        | ColabError::Conflict(detail)
        | ColabError::Internal(detail) => {
            sanitize_colab_error_detail(detail).unwrap_or_else(|| "colab runner failed".to_owned())
        }
        ColabError::CuCapReached { settled_cu, cap_cu } => {
            format!("cu cap reached ({settled_cu:.2}/{cap_cu:.2})")
        }
        ColabError::CuBudgetUnknown => "cu budget unknown".to_owned(),
        ColabError::CuBalanceExhausted => "Colab CU balance exhausted".to_owned(),
    }
}

fn sanitize_cu(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite() && *v >= 0.0)
}

fn sanitize_positive_cu(value: Option<f64>) -> Option<f64> {
    value.filter(|v| validate_daily_cu_cap(*v))
}

/// Validate an adjustable daily Colab CU cap (strictly finite and `> 0.0`).
pub fn validate_daily_cu_cap(cap: f64) -> bool {
    cap.is_finite() && cap > 0.0
}

/// Optional request payload for `POST /v1/colab/start`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColabStartRequest {
    #[serde(default)]
    pub tier: Option<GpuTier>,
    #[serde(default)]
    pub project: Option<String>,
}

/// Request payload for `PATCH /v1/colab/settings`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColabSettingsRequest {
    #[serde(
        default,
        deserialize_with = "crate::toggles::deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub per_runtime_cu_cap: Option<Option<f64>>,
    #[serde(default)]
    pub max_concurrent_runtimes: Option<u8>,
    #[serde(default)]
    pub always_active: Option<bool>,
    #[serde(default)]
    pub daily_cu_cap: Option<f64>,
}

/// Validate a [`ColabSettingsRequest`] fail-closed.
///
/// Requires at least one setting to be present and enforces `daily_cu_cap`
/// to be strictly finite and `> 0.0` when supplied.
pub fn validate_settings_request(req: &ColabSettingsRequest) -> Result<(), &'static str> {
    if req
        .max_concurrent_runtimes
        .is_some_and(|n| !(1..=5).contains(&n))
    {
        return Err("invalid_max_concurrent_runtimes");
    }
    if req
        .per_runtime_cu_cap
        .flatten()
        .is_some_and(|n| !validate_local_daily_cu_cap(n))
    {
        return Err("invalid_per_runtime_cu_cap");
    }
    if req.always_active.is_none()
        && req.per_runtime_cu_cap.is_none()
        && req.daily_cu_cap.is_none()
        && req.max_concurrent_runtimes.is_none()
    {
        return Err("invalid_request");
    }
    if let Some(cap) = req.daily_cu_cap
        && !validate_daily_cu_cap(cap)
    {
        return Err("invalid_daily_cu_cap");
    }
    Ok(())
}

/// Errors produced by [`ColabController`] implementations or fail-closed guards.
#[derive(Clone, Debug, PartialEq)]
pub enum ColabError {
    /// Controller or backing Colab runtime is unreachable or unconfigured.
    Unavailable(String),
    /// Settled CU usage has reached or exceeded the configured CU cap.
    CuCapReached { settled_cu: f64, cap_cu: f64 },
    /// CU usage or cap is unknown; refusing startup fail-closed.
    CuBudgetUnknown,
    /// Verified provider balance is zero, even if a local ledger has headroom.
    CuBalanceExhausted,
    /// Caller supplied an invalid control request.
    InvalidRequest(String),
    /// State transition conflict (e.g., runtime busy).
    Conflict(String),
    /// Unexpected internal controller error.
    Internal(String),
}

/// Injectable controller backing the `/v1/colab/*` control routes.
pub trait ColabController: Send + Sync {
    /// Daemon state for ESTOP when the controller is the only configured service.
    fn state_dir(&self) -> Option<&Path> {
        None
    }
    /// Fetch the live Colab runtime status.
    fn status(&self) -> Result<ColabStatus, ColabError>;
    /// Check the same budget sources at HTTP preflight and under the start lock.
    fn check_start_budget(&self, status: &ColabStatus) -> Result<(), ColabError> {
        check_cu_cap(status)
    }
    /// Trigger Colab runtime startup with validated optional parameters.
    fn start(&self, req: &ColabStartRequest) -> Result<ColabStatus, ColabError>;
    /// Success requires a fresh empty provider roster, zero assignments and zero rate.
    fn verify_idle(&self) -> Result<(), ColabError> {
        Err(ColabError::Unavailable("idle probe unavailable".into()))
    }
    /// Trigger clean Colab runtime shutdown.
    fn stop(&self) -> Result<ColabStatus, ColabError>;
    fn stop_runtime(&self, _id: &str, _lease: &str) -> Result<ColabStatus, ColabError> {
        Err(ColabError::Conflict("targeted stop unavailable".into()))
    }
    /// Update persistent Colab runtime settings (e.g. `always_active`).
    fn update_settings(&self, req: &ColabSettingsRequest) -> Result<ColabStatus, ColabError>;
    /// Clear a stale admission/teardown lock and `last_error`; `Conflict` while a runner is live.
    fn clear_lock(&self, _req: &ColabClearLockRequest) -> Result<ColabStatus, ColabError> {
        Err(ColabError::Unavailable(
            "clear lock is not supported by this colab controller".into(),
        ))
    }
}

/// Lifecycle action passed to [`ColabProcessRunner`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColabAction {
    Start,
    Stop,
}

impl ColabAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
}

/// Validated, allowlisted command invocation for a Colab warm-server profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColabCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub action: ColabAction,
    pub profile: &'static str,
    pub tier: GpuTier,
}

/// Captured bounded output from a [`ColabProcessRunner`] invocation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColabCommandOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Injectable subprocess runner for [`LocalColabController::start`] / `stop`.
pub trait ColabProcessRunner: Send + Sync {
    /// Unknown remote state must never authorize clearing a managed lease.
    fn idle_balance(&self, _python: &str) -> Option<f64> {
        None
    }

    /// Explicit cap the runner enforces when initializing a ledger in this profile root.
    /// Runners without a matching budget contract cannot bootstrap from balance alone.
    fn first_start_cap(&self, _fw_dir: &Path) -> Option<f64> {
        None
    }

    /// The controller supplies the daily ceiling from its locked admission snapshot
    /// on start only. Runners that can allocate must enforce it before spending.
    /// Keep the seven allowlisted spec arguments independent of transport details.
    fn run_multi(
        &self,
        spec: &ColabCommandSpec,
        cap: f64,
        limit: u8,
        runtime_cap: f64,
        job: Option<&str>,
    ) -> Result<ColabCommandOutput, ColabError> {
        if limit == 1 && spec.action == ColabAction::Start {
            return self.run_with_daily_cap(spec, Some(cap));
        }
        let _ = (runtime_cap, job);
        Err(ColabError::Unavailable(
            "runner lacks managed runtime support".into(),
        ))
    }

    fn run_with_daily_cap(
        &self,
        spec: &ColabCommandSpec,
        _expected_daily_cap: Option<f64>,
    ) -> Result<ColabCommandOutput, ColabError> {
        self.run(spec)
    }

    fn run(&self, spec: &ColabCommandSpec) -> Result<ColabCommandOutput, ColabError>;
}

/// Validate a Colab `daily_cu_cap` persisted in `toggles.json` (`1.0..=3000.0`).
#[must_use]
pub fn validate_local_daily_cu_cap(cap: f64) -> bool {
    cap.is_finite() && (MIN_COLAB_DAILY_CU_CAP..=MAX_COLAB_DAILY_CU_CAP).contains(&cap)
}

/// Validate that a `project` string is a safe, non-empty identifier without
/// control characters or path traversal segments.
pub fn validate_project_name(project: &str) -> bool {
    if project.is_empty() || project.len() > MAX_PROJECT_LEN {
        return false;
    }
    if project.contains("..") || project.starts_with('/') || project.ends_with('/') {
        return false;
    }
    project
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
}

/// Fail-closed CU cap check before starting a Colab GPU runtime.
///
/// Refuses startup when either `settled_cu` or `cap_cu` is unknown (`None`,
/// non-finite, or negative) so unknown CU is never coerced to `0`, and refuses
/// when `settled_cu >= cap_cu` or `cap_cu <= 0.0`.
pub fn check_cu_cap(status: &ColabStatus) -> Result<(), ColabError> {
    let settled_cu = sanitize_cu(status.settled_cu).ok_or(ColabError::CuBudgetUnknown)?;
    let cap_cu = sanitize_cu(status.cap_cu).ok_or(ColabError::CuBudgetUnknown)?;
    if cap_cu <= 0.0 {
        return Err(ColabError::CuCapReached { settled_cu, cap_cu });
    }
    let cap_is_daily_mirror = status
        .daily_cu_cap
        .is_some_and(|daily| (cap_cu - daily).abs() <= f64::EPSILON);
    if !cap_is_daily_mirror && settled_cu >= cap_cu {
        return Err(ColabError::CuCapReached { settled_cu, cap_cu });
    }
    if let Some(daily_cap) = status.daily_cu_cap {
        if !validate_daily_cu_cap(daily_cap) {
            return Err(ColabError::CuCapReached { settled_cu, cap_cu });
        }
        let daily_settled =
            sanitize_cu(status.daily_settled_cu).ok_or(ColabError::CuBudgetUnknown)?;
        if daily_settled >= daily_cap {
            return Err(ColabError::CuCapReached {
                settled_cu: daily_settled,
                cap_cu: daily_cap,
            });
        }
    }
    Ok(())
}
