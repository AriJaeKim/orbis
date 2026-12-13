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
    pub(crate) fn orbis_repo(&self) -> Option<&Path> {
        let mut matches = self
            .default_repo
            .as_slice()
            .iter()
            .chain(
                self.allowed_repos
                    .iter()
                    .filter(|_| self.default_repo.is_none()),
            )
            .filter_map(|repo| {
                let mut cmd = super::git::git_command(repo);
                cmd.args(["remote", "get-url", "--all", "origin"]);
                let out =
                    run_git_bounded_with_timeout(cmd, 4096, MAX_STDERR_BYTES, self.git_timeout)
                        .ok()?;
                if !out.status.success() || out.stdout_truncated {
                    return None;
                }
                let url = std::str::from_utf8(&out.stdout)
                    .ok()?
                    .trim()
                    .to_ascii_lowercase();
                let url = url.trim_end_matches('/');
                matches!(
                    url.strip_suffix(".git").unwrap_or(url),
                    "https://github.com/arijaekim/orbis"
                        | "git@github.com:arijaekim/orbis"
                        | "ssh://git@github.com/arijaekim/orbis"
                )
                .then_some(repo.as_path())
            });
        let repo = matches.next()?;
        matches.next().is_none().then_some(repo)
    }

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

    /// Create a new worktree under `self.worktree_root` for an allowlisted repository.
    pub fn create(
        &self,
        worktree_id: &str,
        branch_name: &str,
        base_ref: Option<&str>,
        repo_path: Option<&Path>,
    ) -> Result<WorktreeInfo, WorktreeError> {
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
        let _mutation = DiffCacheMutation::begin(&self.diff_cache);
        create_worktree_with_timeout(
            &resolved_repo,
            &canonical_root,
            worktree_id,
            branch_name,
            base_ref.unwrap_or("HEAD"),
            self.bridge_db.as_deref(),
            self.git_timeout,
        )
    }

    /// Read status and bounded diff for `<worktree_root>/<worktree_id>`.
    ///
    /// Resolves the owning allowed repository and its authoritative `<repo>/.git/worktrees/<name>`
    /// directory instead of trusting `<worktree>/.git`.
    pub fn diff(
        &self,
        worktree_id: &str,
        max_bytes: Option<usize>,
    ) -> Result<WorktreeDiff, WorktreeError> {
        let started = Instant::now();
        let timeout = self.git_timeout;
        let remaining = || {
            timeout
                .checked_sub(started.elapsed())
                .filter(|d| !d.is_zero())
                .ok_or_else(|| git_timed_out(timeout))
        };
        let target = self.resolve_target(worktree_id)?;
        let revision = self
            .diff_cache
            .lock()
            .expect("diff cache poisoned")
            .revision();
        let (owner_repo, resolved_head) = self.find_owning_repo(&target, remaining)?;
        #[cfg(test)]
        if let Some(hook) = BEFORE_DIFF_METADATA_HOOK.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
        // `find_owning_repo` already verified `target` is a registered linked worktree of
        // `owner_repo`; resolve its authoritative metadata directly (matching `verify`).
        let git_dir = registered_worktree_metadata(&owner_repo, &target, remaining()?)?;
        let cap = max_bytes.unwrap_or(self.default_diff_max_bytes);
        if !(1..=MAX_DIFF_MAX_BYTES).contains(&cap) {
            return Err(WorktreeError::InvalidInput(format!(
                "max_bytes must be in 1..={MAX_DIFF_MAX_BYTES}"
            )));
        }
        let metadata = revision
            .filter(|_| !resolved_head.is_empty())
            .and_then(|_| DiffMetadata::read(&git_dir));
        if revision.is_some() {
            remaining()?;
            let mut cache = self.diff_cache.lock().expect("diff cache poisoned");
            if cache.revision() == revision
                && let Some(entry) = cache.entries.get(&target)
            {
                if entry.started.elapsed() < DIFF_CACHE_TTL
                    && entry.git_dir == git_dir
                    && entry.resolved_head == resolved_head
                    && metadata.as_ref() == Some(&entry.metadata)
                    && entry.snapshot.max_bytes == cap
                {
                    return Ok(entry.snapshot.clone());
                }
                cache.entries.remove(&target);
            }
        }

        let snapshot = run_worktree_diff_commands(
            || git_command_with_dirs(&git_dir, &target),
            cap,
            remaining,
        )?;
        if let Some(metadata) = metadata
            && DiffMetadata::read(&git_dir).as_ref() == Some(&metadata)
            && started.elapsed() < DIFF_CACHE_TTL
        {
            let mut cache = self.diff_cache.lock().expect("diff cache poisoned");
            if cache.revision() == revision {
                cache.insert(
                    target,
                    CachedDiff {
                        git_dir,
                        resolved_head,
                        metadata,
                        started,
                        snapshot: snapshot.clone(),
                    },
                );
            }
        }
        Ok(snapshot)
    }

    pub(crate) fn verify(
        &self,
        worktree_id: &str,
        head_sha: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<VerifyReceipt, WorktreeError> {
        if !matches!(head_sha.len(), 40 | 64)
            || !head_sha
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(WorktreeError::InvalidInput(
                "expected a full lowercase Git SHA".into(),
            ));
        }
        let started = Instant::now();
        let timeout = timeout
            .min(self.git_timeout)
            .min(Duration::from_millis(VERIFY_TIMEOUT_MS));
        let remaining = || {
            timeout
                .checked_sub(started.elapsed())
                .filter(|d| !d.is_zero())
                .ok_or_else(|| git_timed_out(timeout))
        };
        let target = self.resolve_target(worktree_id)?;
        let (owner, _) = self.find_owning_repo(&target, remaining)?;
        let git_dir = registered_worktree_metadata(&owner, &target, remaining()?)?;
        let mut head = git_command_with_dirs(&git_dir, &target);
        head.args(["--no-replace-objects", "rev-parse", "--verify", "HEAD"]);
        let bound = run_git_bounded_with_timeout(head, 65, 0, remaining()?)?;
        if !bound.status.success()
            || bound.stdout_truncated
            || String::from_utf8_lossy(&bound.stdout).trim() != head_sha
        {
            return Err(WorktreeError::Conflict(
                "worktree HEAD does not match requested SHA".into(),
            ));
        }

        // Verify the immutable commit by object ID even if HEAD moves during the check.
        let mut check = git_command_with_dirs(&git_dir, &target);
        check.args([
            "--no-replace-objects",
            "diff-tree",
            "--root",
            "-r",
            "-m",
            "--no-commit-id",
            "--check",
            "--no-ext-diff",
            "--no-textconv",
            head_sha,
            "--",
        ]);
        let max_bytes = max_bytes.min(VERIFY_MAX_BYTES);
        let result = run_git_bounded_with_timeout(
            check,
            max_bytes.div_ceil(2),
            max_bytes / 2,
            remaining()?,
        )?;
        remaining()?;
        Ok(VerifyReceipt {
            worktree_id: worktree_id.to_owned(),
            head_sha: head_sha.to_owned(),
            check_id: GIT_PREFLIGHT_CHECK_ID.to_owned(),
            check_scope: GIT_PREFLIGHT_CHECK_SCOPE.to_owned(),
            exit_code: result.status.code(),
            truncated: result.stdout_truncated || result.stderr_truncated,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    fn resolve_target(&self, worktree_id: &str) -> Result<PathBuf, WorktreeError> {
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

        Ok(canonical_target)
    }

    fn registered_worktree(
        &self,
        worktree_id: &str,
        timeout: Duration,
    ) -> Result<(PathBuf, PathBuf, PathBuf), WorktreeError> {
        let target = self.resolve_target(worktree_id)?;
        let (owner_repo, _) = self.find_owning_repo(&target, || Ok(timeout))?;
        let git_dir = resolve_registered_worktree_git_dir(&owner_repo, &target, timeout)?;
        Ok((target, git_dir, owner_repo))
    }

    /// Generate a bounded packet from immutable commits in the authorized repository.
    pub(crate) fn review_diff(
        &self,
        input: &crate::reviews::ReviewRequest,
    ) -> Result<ReviewDiff, WorktreeError> {
        validate_git_ref(&input.base_ref, true, "base_ref")?;
        let cap = input.max_diff_bytes.unwrap_or(self.default_diff_max_bytes);
        if !(1..=MAX_DIFF_MAX_BYTES).contains(&cap) {
            return Err(WorktreeError::InvalidInput("invalid max_diff_bytes".into()));
        }

        let timeout = self.git_timeout.min(DEFAULT_GIT_TIMEOUT);
        let (root, git_dir, owner_repo) = match (&input.worktree_id, &input.repo_ref) {
            (Some(id), None) => self.registered_worktree(id, timeout)?,
            (None, Some(name)) => {
                validate_git_ref(name, true, "repo_ref")?;
                if name.contains('/') {
                    return Err(WorktreeError::InvalidInput("invalid repo_ref".into()));
                }
                let repo = if name == "default" {
                    self.default_repo.as_ref()
                } else {
                    let mut matches = self
                        .allowed_repos
                        .iter()
                        .filter(|p| p.file_name().and_then(|n| n.to_str()) == Some(name.as_str()));
                    let repo = matches.next();
                    if matches.next().is_some() {
                        return Err(WorktreeError::Conflict("ambiguous repo_ref".into()));
                    }
                    repo
                }
                .ok_or_else(|| WorktreeError::NotFound("unknown repo_ref".into()))?;
                let root = validate_repo_path(repo, &self.worktree_root)?;
                if &root != repo {
                    return Err(WorktreeError::ForbiddenPath("repository moved".into()));
                }
                verify_repo_root(&root, timeout)?;
                let git_dir = resolve_repo_git_dir(&root, "--absolute-git-dir", timeout)?;
                (root.clone(), git_dir, root)
            }
            _ => {
                return Err(WorktreeError::InvalidInput(
                    "expected exactly one repo selector".into(),
                ));
            }
        };

        let command = || {
            let mut cmd = git_command_with_dirs(&git_dir, &root);
            cmd.env("GIT_NO_REPLACE_OBJECTS", "1")
                .env("GIT_NO_LAZY_FETCH", "1")
                .env("GIT_ALLOW_PROTOCOL", "");
            cmd
        };
        let resolve = |reference: &str| {
            let mut cmd = command();
            cmd.args([
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{reference}^{{commit}}"),
            ]);
            let out = run_git_bounded_with_timeout(cmd, 66, MAX_STDERR_BYTES, timeout)?;
            let sha = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !out.status.success() || out.stdout_truncated || !crate::reviews::valid_sha(&sha) {
                return Err(WorktreeError::InvalidInput(
                    "unknown commit reference".into(),
                ));
            }
            Ok(sha)
        };

        let head = if input.worktree_id.is_some() {
            resolve("HEAD")?
        } else {
            resolve(&input.head_sha.to_ascii_lowercase())?
        };
        if !head.eq_ignore_ascii_case(&input.head_sha) {
            return Err(WorktreeError::Conflict(
                "head_sha does not identify the requested commit".into(),
            ));
        }
        let base = resolve(&input.base_ref)?;
        let mut cmd = command();
        cmd.args([
            "-c",
            "diff.submodule=short",
            "-c",
            "diff.ignoreSubmodules=dirty",
            "diff",
            "--patch",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--unified=3",
            "--ignore-submodules=dirty",
            "--submodule=short",
            &base,
            &head,
            "--",
        ]);
        let out = run_git_bounded_with_timeout(
            cmd,
            cap + REDACTION_READ_MARGIN_BYTES,
            MAX_STDERR_BYTES,
            timeout,
        )?;
        if !out.status.success() {
            return Err(WorktreeError::GitFailed {
                code: out.status.code(),
                message: "review git diff failed".into(),
            });
        }
        let mut metadata = command();
        metadata.args([
            "diff",
            "--raw",
            "--numstat",
            "-z",
            "--no-abbrev",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=dirty",
            &base,
            &head,
            "--",
        ]);
        let metadata =
            run_git_bounded_with_timeout(metadata, MAX_DIFF_MAX_BYTES, MAX_STDERR_BYTES, timeout)?;
        if !metadata.status.success() {
            return Err(WorktreeError::GitFailed {
                code: metadata.status.code(),
                message: "review git metadata diff failed".into(),
            });
        }
        let parsed = parse_review_metadata(&metadata.stdout, metadata.stdout_truncated);
        let binary_contents_unreviewed = parsed.binary_contents_unreviewed;
        let submodule_contents_unreviewed = parsed.submodule_contents_unreviewed;
        let packet = redact_output_bytes(&out.stdout, out.stdout_truncated);
        let truncated = out.stdout_truncated || packet.len() > cap;
        Ok(ReviewDiff {
            repo_id: self.repo_ids.get(&owner_repo).cloned().ok_or_else(|| {
                WorktreeError::ForbiddenPath("repository is not configured".into())
            })?,
            base_sha: base,
            head_sha: head,
            packet: truncate_utf8_str(&packet, cap).to_owned(),
            binary_contents_unreviewed,
            submodule_contents_unreviewed,
            coverage_metadata_incomplete: parsed.incomplete,
            truncated,
        })
    }

    /// Safely tear down `<worktree_root>/<worktree_id>` via `git worktree remove`.
    pub fn remove(&self, worktree_id: &str, force: bool) -> Result<WorktreeRemoval, WorktreeError> {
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
