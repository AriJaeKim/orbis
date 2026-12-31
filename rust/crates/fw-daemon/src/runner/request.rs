use super::{
    AgentProvider, MAX_PROMPT_BYTES, PermissionMode, RunnerError,
};
use crate::threads::{StoreError, validate_model};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Request parameters for starting a delegate via [`super::SessionService`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartDelegateRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub parent_thread_id: String,
    pub provider: String,
    pub model: String,
    pub prompt: String,
    #[serde(default)]
    pub worktree: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default)]
    pub parent_permission_ceiling: Option<PermissionMode>,
    /// JSON Schema the final reply is checked against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<serde_json::Value>,
}

/// Validated `isolation: "worktree"` options for [`super::SessionService::create_delegate_isolated`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeIsolation {
    pub base_branch: Option<String>,
    pub repo_path: Option<String>,
}

/// A worktree provisioned for an isolated delegate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProvisionedWorktree {
    pub id: String,
    pub path: String,
    pub branch: String,
}

/// Worktree manager seam used for delegate isolation (mockable in tests).
pub trait DelegateWorktrees: Send + Sync {
    /// Resolve the repository before admission, including any configured default.
    fn repository(
        &self,
        requested: Option<&str>,
    ) -> Result<Option<std::path::PathBuf>, ServiceError> {
        Ok(requested.map(Into::into))
    }
    fn provision(
        &self,
        worktree_id: &str,
        branch: &str,
        base_ref: Option<&str>,
        repo_path: Option<&str>,
    ) -> Result<ProvisionedWorktree, ServiceError>;
    fn release(&self, worktree_id: &str) -> Result<(), ServiceError>;
}

impl DelegateWorktrees for crate::worktrees::WorktreeService {
    fn repository(
        &self,
        requested: Option<&str>,
    ) -> Result<Option<std::path::PathBuf>, ServiceError> {
        self.resolve_repository(requested.map(std::path::Path::new))
            .map(|(_, repo)| Some(repo))
            .map_err(worktree_service_error)
    }

    fn provision(
        &self,
        worktree_id: &str,
        branch: &str,
        base_ref: Option<&str>,
        repo_path: Option<&str>,
    ) -> Result<ProvisionedWorktree, ServiceError> {
        let info = self
            .create(
                worktree_id,
                branch,
                base_ref,
                repo_path.map(std::path::Path::new),
            )
            .map_err(worktree_service_error)?;
        Ok(ProvisionedWorktree {
            id: info.id,
            path: info.path,
            branch: info.branch,
        })
    }

    fn release(&self, worktree_id: &str) -> Result<(), ServiceError> {
        self.remove(worktree_id, false)
            .map(|_| ())
            .map_err(worktree_service_error)
    }
}

fn worktree_service_error(err: crate::worktrees::WorktreeError) -> ServiceError {
    use crate::worktrees::WorktreeError as W;
    let message = crate::worktrees::redact_multiline(&err.to_string());
    match err {
        W::InvalidInput(_) | W::ForbiddenPath(_) | W::NotFound(_) => {
            ServiceError::InvalidInput(message)
        }
        W::AlreadyExists(_) | W::Conflict(_) => ServiceError::Conflict(message),
        _ => ServiceError::Internal(message),
    }
}

/// Validate the `isolation`, `base_branch` and `repo_path` delegate request fields.
/// Returns `Some` only for `isolation: "worktree"`.
pub fn validate_isolation(
    isolation: Option<&str>,
    base_branch: Option<&str>,
    repo_path: Option<&str>,
    explicit_worktree: bool,
) -> Result<Option<WorktreeIsolation>, ServiceError> {
    match isolation {
        None | Some("none") => {
            if base_branch.is_some() || repo_path.is_some() {
                return Err(ServiceError::InvalidInput(
                    "base_branch and repo_path require isolation=worktree".into(),
                ));
            }
            Ok(None)
        }
        Some("worktree") => {
            if explicit_worktree {
                return Err(ServiceError::InvalidInput(
                    "worktree and isolation=worktree are mutually exclusive".into(),
                ));
            }
            if let Some(base) = base_branch {
                crate::worktrees::validate_base_ref(base)
                    .map_err(|e| ServiceError::InvalidInput(e.to_string()))?;
            }
            if let Some(repo) = repo_path
                && (repo.trim().is_empty()
                    || repo.len() > 4096
                    || repo.chars().any(char::is_control))
            {
                return Err(ServiceError::InvalidInput(
                    "repo_path must be 1..=4096 bytes without control characters".into(),
                ));
            }
            Ok(Some(WorktreeIsolation {
                base_branch: base_branch.map(str::to_owned),
                repo_path: repo_path.map(str::to_owned),
            }))
        }
        Some(_) => Err(ServiceError::InvalidInput(
            "isolation must be \"none\" or \"worktree\"".into(),
        )),
    }
}

/// Unified service error mapped cleanly onto HTTP status codes.
#[derive(Debug)]
pub enum ServiceError {
    InvalidInput(String),
    NotFound(String),
    Conflict(String),
    RunnerUnconfigured,
    RuntimeModeCeiling,
    ManagedProviderDenied,
    Runner(RunnerError),
    Internal(String),
    /// A requested optional capability (such as worktree isolation) is not configured.
    Unavailable(&'static str),
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::Conflict(msg) => write!(f, "conflict: {msg}"),
            Self::RunnerUnconfigured => write!(f, "no delegate runner configured"),
            Self::ManagedProviderDenied => f.write_str(crate::managed::DENIED),
            Self::RuntimeModeCeiling => f.write_str("managed runtime mode ceiling exceeded"),
            Self::Runner(err) => write!(f, "runner error: {err}"),
            Self::Internal(msg) => write!(f, "internal error: {msg}"),
            Self::Unavailable(code) => write!(f, "unavailable: {code}"),
        }
    }
}

impl std::error::Error for ServiceError {}

impl From<StoreError> for ServiceError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::InvalidInput(m) => Self::InvalidInput(m),
            StoreError::NotFound(m) => Self::NotFound(m),
            StoreError::AlreadyExists(m) => Self::Conflict(m),
            StoreError::HistoryChanged => Self::Conflict(err.to_string()),
            StoreError::InvalidTransition { from, to } => {
                Self::Conflict(format!("invalid transition {from} -> {to}"))
            }
            StoreError::Corrupt(m) => Self::Internal(m),
            StoreError::Io(e) => Self::Internal(e.to_string()),
        }
    }
}

pub(crate) fn delegate_provider(provider: &str) -> Result<AgentProvider, ServiceError> {
    let provider =
        AgentProvider::parse(provider).map_err(|e| ServiceError::InvalidInput(e.to_string()))?;
    if matches!(provider, AgentProvider::Bonsai | AgentProvider::Freehand) {
        return Err(ServiceError::InvalidInput(format!(
            "{} CLI permission enforcement is unverified; refusing delegated execution",
            provider.as_str()
        )));
    }
    Ok(provider)
}

pub(crate) fn validate_delegate_fields(
    provider: &str,
    model: &str,
    prompt: &str,
    ml_isolation: bool,
) -> Result<AgentProvider, ServiceError> {
    let provider = delegate_provider(provider)?;
    if ml_isolation
        && super::targets::ml_work(prompt, &[])
        && !super::targets::ml_target(provider.as_str(), model)
    {
        return Err(ServiceError::InvalidInput("ml_provider_excluded".into()));
    }
    validate_model(model)?;
    if prompt.trim().is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return Err(ServiceError::InvalidInput(
            "prompt must be 1..=131072 bytes and non-blank".into(),
        ));
    }
    if prompt.bytes().any(|b| b == 0) {
        return Err(ServiceError::InvalidInput(
            "prompt must not contain NUL bytes".into(),
        ));
    }
    Ok(provider)
}
