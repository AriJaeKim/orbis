//! Allowlisted worktree operations and Git preflight verification.

#[cfg(test)]
use super::BEFORE_DIFF_METADATA_HOOK;
use super::diff::{
    CachedDiff, DiffCache, DiffCacheMutation, DiffMetadata, parse_review_metadata,
    run_worktree_diff_commands,
};
use super::git::{
    git_command_with_dirs, git_timed_out, parse_worktree_list_z, read_worktree_registry,
    registered_worktree_head, resolve_repo_git_dir, run_git_bounded_with_timeout, verify_repo_root,
};
use super::lifecycle::{
    create_worktree_with_timeout, registered_worktree_metadata,
    remove_worktree_with_options_and_timeout, resolve_registered_worktree_git_dir,
};
use super::redaction::redact_output_bytes;
use super::validation::{
    validate_git_ref, validate_repo_path, validate_worktree_id, validate_worktree_root,
    verify_direct_child,
};
use super::{
    DEFAULT_DIFF_MAX_BYTES, DEFAULT_GIT_TIMEOUT, DIFF_CACHE_TTL, GIT_PREFLIGHT_CHECK_ID,
    GIT_PREFLIGHT_CHECK_SCOPE, MAX_DIFF_MAX_BYTES, MAX_STDERR_BYTES, REDACTION_READ_MARGIN_BYTES,
    ReviewDiff, VERIFY_MAX_BYTES, VERIFY_TIMEOUT_MS, VerifyBackend, VerifyReceipt, WorktreeConfig,
    WorktreeDiff, WorktreeError, WorktreeInfo, WorktreeListEntry, WorktreeRemoval,
};
use crate::{storage::is_reparse_or_symlink, subprocess_runner::truncate_utf8_str};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Stateful service backing the loopback `/v1/worktrees` HTTP endpoints.
///
/// Enforces an explicit, validated `worktree_root` and an allowlist of Git repositories.
#[derive(Debug, Clone)]
pub struct WorktreeService {
    pub(super) cleanup: Arc<super::cleanup::Cleanup>,
    worktree_root: PathBuf,
    default_repo: Option<PathBuf>,
    allowed_repos: Vec<PathBuf>,
    repo_ids: HashMap<PathBuf, String>,
    default_diff_max_bytes: usize,
    git_timeout: Duration,
    pub(super) diff_cache: Arc<Mutex<DiffCache>>,
    pub(crate) bridge_db: Option<PathBuf>,
    pub(crate) reviews: Option<std::sync::Arc<crate::reviews::ReviewReceipts>>,
}

impl WorktreeService {
    pub(crate) fn project_paths(&self) -> &[PathBuf] {
        &self.allowed_repos
    }

    /// Construct an opt-in [`WorktreeService`] bound to one `worktree_root` and one
    /// allowlisted repository `default_repo`.
    pub fn new(
        worktree_root: impl Into<PathBuf>,
        default_repo: impl Into<PathBuf>,
    ) -> Result<Self, WorktreeError> {
        let repo = default_repo.into();
        Self::with_allowed_repos(worktree_root, vec![repo.clone()], Some(repo))
    }

    /// Construct an opt-in [`WorktreeService`] with an explicit allowlist of Git repos.
    pub fn with_allowed_repos(
        worktree_root: impl Into<PathBuf>,
        allowed_repos: Vec<PathBuf>,
        default_repo: Option<PathBuf>,
    ) -> Result<Self, WorktreeError> {
        let canonical_root = validate_worktree_root(&worktree_root.into())?;
        if allowed_repos.is_empty() {
            return Err(WorktreeError::InvalidInput(
                "at least one allowed repository must be configured".into(),
            ));
        }
        let mut canonical_allowed = Vec::with_capacity(allowed_repos.len());
        for repo in allowed_repos {
            let canon = validate_repo_path(&repo, &canonical_root)?;
            verify_repo_root(&canon, DEFAULT_GIT_TIMEOUT)?;
            if !canonical_allowed.contains(&canon) {
                canonical_allowed.push(canon);
            }
        }
        let mut repo_ids = HashMap::with_capacity(canonical_allowed.len());
        for repo in &canonical_allowed {
            let mut random = [0; 32];
            getrandom::fill(&mut random)
                .map_err(|_| io::Error::other("repository ID generation failed"))?;
            repo_ids.insert(repo.clone(), hex::encode(random));
        }
        let canonical_default = match default_repo {
            Some(repo) => {
                let canon = validate_repo_path(&repo, &canonical_root)?;
                if !canonical_allowed.contains(&canon) {
                    return Err(WorktreeError::ForbiddenPath(
                        "default_repo must be included in allowed_repos".into(),
                    ));
                }
                Some(canon)
            }
            None => (canonical_allowed.len() == 1).then(|| canonical_allowed[0].clone()),
        };
        Ok(Self {
            worktree_root: canonical_root,
            default_repo: canonical_default,
            allowed_repos: canonical_allowed,
            repo_ids,
            default_diff_max_bytes: DEFAULT_DIFF_MAX_BYTES,
            git_timeout: DEFAULT_GIT_TIMEOUT,
            diff_cache: Arc::default(),
            cleanup: Default::default(),
            bridge_db: None,
            reviews: None,
        })
    }

    /// Build a [`WorktreeService`] from [`WorktreeConfig`], returning `Ok(None)` when
    /// `worktree_root` is not configured (disabled by default).
    pub fn from_config(config: &WorktreeConfig) -> Result<Option<Self>, WorktreeError> {
        let Some(root) = &config.worktree_root else {
            return Ok(None);
        };
        let mut repos = config.allowed_repos.clone();
        if repos.is_empty()
            && let Some(default_repo) = &config.default_repo
        {
            repos.push(default_repo.clone());
        }
        let mut svc = Self::with_allowed_repos(root.clone(), repos, config.default_repo.clone())?;
        if let Some(cap) = config.default_diff_max_bytes {
            if cap == 0 || cap > MAX_DIFF_MAX_BYTES {
                return Err(WorktreeError::InvalidInput(format!(
                    "default_diff_max_bytes must be in 1..={MAX_DIFF_MAX_BYTES}"
                )));
            }
            svc.default_diff_max_bytes = cap;
        }
        if let Some(timeout) = config.git_timeout {
            svc = svc.with_git_timeout(timeout)?;
        }
        svc.cleanup = Arc::new(super::cleanup::Cleanup::new(config));
        if config.reviews_enabled {
            svc.reviews = Some(Default::default());
        }
        Ok(Some(svc))
    }

    /// Override the per-command Git subprocess timeout (must be non-zero).
    pub fn with_git_timeout(mut self, timeout: Duration) -> Result<Self, WorktreeError> {
        if timeout.is_zero() {
            return Err(WorktreeError::InvalidInput(
                "git_timeout must be greater than zero".into(),
            ));
        }
        self.git_timeout = timeout;
        Ok(self)
    }

    pub fn worktree_root(&self) -> &Path {
        &self.worktree_root
    }

    pub fn default_diff_max_bytes(&self) -> usize {
        self.default_diff_max_bytes
    }

    pub fn git_timeout(&self) -> Duration {
        self.git_timeout
    }

    /// List only registered direct children of the managed root from allowlisted repositories.
    pub fn list(&self) -> Result<Vec<WorktreeListEntry>, WorktreeError> {
        let root = validate_worktree_root(&self.worktree_root)?;
        let started = Instant::now();
        let mut entries = std::collections::BTreeMap::new();
        for repo in &self.allowed_repos {
            let remaining = self
                .git_timeout
                .checked_sub(started.elapsed())
                .filter(|duration| !duration.is_zero())
                .ok_or_else(|| git_timed_out(self.git_timeout))?;
            let registry = read_worktree_registry(repo, remaining)?;
            if registry.stdout_truncated {
                return Err(WorktreeError::LimitExceeded(
                    "worktree registry exceeds its byte limit".into(),
                ));
            }
            for (path, head_sha, branch) in parse_worktree_list_z(&registry.stdout, false) {
                let Some(id) = path.file_name().and_then(OsStr::to_str) else {
                    continue;
                };
                if repo == &path || validate_worktree_id(id).is_err() {
                    continue;
                }
                let Ok(target) = self.resolve_target(id) else {
                    continue;
                };
                if target.parent() == Some(root.as_path())
                    && fs::canonicalize(&path).is_ok_and(|registered| registered == target)
                {
                    entries.insert(
                        id.to_owned(),
                        WorktreeListEntry {
                            id: id.to_owned(),
                            branch,
                            head_sha,
                        },
                    );
                }
            }
        }
        Ok(entries.into_values().collect())
    }

    /// Resolve the same allowlisted root for project matching and provisioning.
    pub(crate) fn resolve_repository(
        &self,
        repo_path: Option<&Path>,
    ) -> Result<(PathBuf, PathBuf), WorktreeError> {
        let canonical_root = validate_worktree_root(&self.worktree_root)?;
        let resolved_repo = match repo_path {
            Some(requested) => {
                let canon = validate_repo_path(requested, &canonical_root)?;
                if !self.allowed_repos.contains(&canon) {
                    return Err(WorktreeError::ForbiddenPath(
                        "requested repo_path is not in allowed_repos".into(),
                    ));
                }
                canon
            }
            None => self.default_repo.clone().ok_or_else(|| {
                WorktreeError::InvalidInput(
                    "repo_path is required when no default_repo is configured".into(),
                )
            })?,
        };
        Ok((canonical_root, resolved_repo))
    }

    /// Create a new worktree under `self.worktree_root` for an allowlisted repository.
    pub fn create(
        &self,
        worktree_id: &str,
        branch_name: &str,
        base_ref: Option<&str>,
        repo_path: Option<&Path>,
    ) -> Result<WorktreeInfo, WorktreeError> {
        self.checkout_branch(worktree_id, branch_name, Some(base_ref.unwrap_or("HEAD")), repo_path)
    }

    pub(super) fn checkout_branch(
        &self,
        worktree_id: &str,
        branch_name: &str,
        base_ref: Option<&str>,
        repo_path: Option<&Path>,
    ) -> Result<WorktreeInfo, WorktreeError> {
        let (canonical_root, resolved_repo) = self.resolve_repository(repo_path)?;
        let _mutation = DiffCacheMutation::begin(&self.diff_cache);
        create_worktree_with_timeout(
            &resolved_repo,
            &canonical_root,
            worktree_id,
            branch_name,
            base_ref,
            self.bridge_db.as_deref(),
            self.git_timeout,
        )
    }

    /// Quarantine the selected checkout and retire only its verified Git registration.
    pub fn remove(&self, worktree_id: &str, force: bool) -> Result<WorktreeRemoval, WorktreeError> {
        if self.cleanup.shared() {
            return Err(WorktreeError::Conflict(
                "only the primary daemon can remove worktrees".into(),
            ));
        }
        validate_worktree_id(worktree_id)?;
        let canonical_root = validate_worktree_root(&self.worktree_root)?;
        let candidate = canonical_root.join(worktree_id);
        verify_direct_child(&canonical_root, &candidate, worktree_id)?;

        let meta = match fs::symlink_metadata(&candidate) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(WorktreeError::NotFound(format!(
                    "worktree '{worktree_id}' does not exist"
                )));
            }
            Err(err) => return Err(WorktreeError::Io(err)),
        };
        if is_reparse_or_symlink(&meta) {
            return Err(WorktreeError::ForbiddenPath(
                "worktree target is a symlink or reparse point".into(),
            ));
        }
        if !meta.is_dir() {
            return Err(WorktreeError::InvalidInput(
                "worktree target is not a directory".into(),
            ));
        }
        let canonical_target = fs::canonicalize(&candidate)?;
        verify_direct_child(&canonical_root, &canonical_target, worktree_id)?;

        let (owner_repo, _) = self.find_owning_repo(&canonical_target, || Ok(self.git_timeout))?;
        let _mutation = DiffCacheMutation::begin(&self.diff_cache);
        remove_worktree_with_options_and_timeout(
            &owner_repo,
            &canonical_root,
            worktree_id,
            force,
            self.bridge_db.as_deref(),
            self.git_timeout,
        )
    }

    fn find_owning_repo(
        &self,
        canonical_target: &Path,
        remaining: impl Fn() -> Result<Duration, WorktreeError>,
    ) -> Result<(PathBuf, String), WorktreeError> {
        // A truncated listing elsewhere must not turn into "not registered": report the
        // limit unless another allowed repository confirms ownership.
        let mut limit_error = None;
        for repo in &self.allowed_repos {
            match registered_worktree_head(repo, canonical_target, remaining()?) {
                Ok(Some(head)) => return Ok((repo.clone(), head)),
                Ok(None) => {}
                Err(err @ WorktreeError::LimitExceeded(_)) => {
                    limit_error.get_or_insert(err);
                }
                Err(err) => return Err(err),
            }
        }
        Err(limit_error.unwrap_or_else(|| {
            WorktreeError::NotFound("worktree is not registered in any allowed repository".into())
        }))
    }
}

impl VerifyBackend for WorktreeService {
    fn verify(
        &self,
        worktree_id: &str,
        head_sha: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<VerifyReceipt, WorktreeError> {
        WorktreeService::verify(self, worktree_id, head_sha, max_bytes, timeout)
    }
}

#[path = "inspection.rs"]
mod inspection;
