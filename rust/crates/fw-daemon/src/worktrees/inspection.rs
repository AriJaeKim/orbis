use super::*;

pub(super) fn remove_worktree_locked_with_admin(
    canonical_repo: &Path,
    canonical_root: &Path,
    candidate: &Path,
    worktree_id: &str,
    force: bool,
    timeout: Duration,
    known_admin: Option<PathBuf>,
) -> Result<WorktreeRemoval, WorktreeError> {
    use crate::worktrees::cleanup::verify_registration;
    use crate::worktrees::git::{
        collect_filter_drivers, git_command, neutralize_filter_drivers, removal_command,
    };
    use crate::worktrees::lifecycle::{
        Directory, check_admin_markers, check_ignored_untracked, entry_present,
        execute_quarantine_removal, inventory, repo_has_regular_dot_git_dir,
    };
    use crate::worktrees::{MAX_COMMAND_STDOUT_BYTES, MAX_REMOVE_WALK_DEPTH, MAX_REMOVE_WALK_ENTRIES};

    let fast_repo = known_admin.is_some() || repo_has_regular_dot_git_dir(canonical_repo);
    if !fast_repo {
        verify_repo_root(canonical_repo, timeout)?;
    }

    let sym_meta = match fs::symlink_metadata(candidate) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound(format!("worktree '{worktree_id}' does not exist")));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };
    if is_reparse_or_symlink(&sym_meta) {
        return Err(WorktreeError::ForbiddenPath(
            "worktree target is a symlink or reparse point".into(),
        ));
    }
    if !sym_meta.is_dir() {
        return Err(WorktreeError::InvalidInput("worktree target is not a directory".into()));
    }
    let identity = if known_admin.is_some() {
        Directory::capture_verified(candidate)?
    } else {
        Directory::capture(candidate)?
    };
    let canonical_target = if known_admin.is_some() {
        candidate.to_path_buf()
    } else {
        fs::canonicalize(candidate)?
    };
    verify_direct_child(canonical_root, &canonical_target, worktree_id)?;
    if canonical_target == canonical_repo {
        return Err(WorktreeError::ForbiddenPath("refusing to remove primary repository".into()));
    }
    let dot_git_meta = match fs::symlink_metadata(canonical_target.join(".git")) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound(
                "target directory is not a linked git worktree".into(),
            ));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };
    if is_reparse_or_symlink(&dot_git_meta) || !dot_git_meta.is_file() {
        return Err(WorktreeError::ForbiddenPath(
            "target directory does not contain a regular linked-worktree .git file".into(),
        ));
    }

    let wt_git_dir = match known_admin {
        Some(dir) => dir,
        None if fast_repo => {
            registered_worktree_metadata(canonical_repo, &canonical_target, timeout)?
        }
        None => resolve_registered_worktree_git_dir(canonical_repo, &canonical_target, timeout)?,
    };
    verify_registration(&canonical_target, &wt_git_dir)?;

    if force {
        verify_tree_no_reparse_fast(
            &canonical_target, MAX_REMOVE_WALK_ENTRIES, MAX_REMOVE_WALK_DEPTH, true, Some(16),
        )?;
    } else {
        crate::worktrees::validation::verify_tree_no_reparse_bounded(
            &canonical_target, MAX_REMOVE_WALK_ENTRIES, MAX_REMOVE_WALK_DEPTH, false,
        )?;
    }
    if entry_present(&canonical_target.join(".gitmodules"))? {
        return Err(WorktreeError::Conflict("submodule worktree".into()));
    }
    let contents = if !force {
        check_admin_markers(&wt_git_dir)?;
        let mut drivers = std::collections::BTreeSet::new();
        collect_filter_drivers(git_command(canonical_repo), &mut drivers, timeout)?;
        collect_filter_drivers(
            removal_command(&wt_git_dir, &canonical_target), &mut drivers, timeout,
        )?;
        check_ignored_untracked(&wt_git_dir, &canonical_target, timeout)?;
        let inv = inventory(&canonical_target)?;
        check_ignored_untracked(&wt_git_dir, &canonical_target, timeout)?;
        crate::worktrees::git::check_removal_index(
            &wt_git_dir, &canonical_target, &drivers, timeout,
        )?;
        let mut status = removal_command(&wt_git_dir, &canonical_target);
        neutralize_filter_drivers(&mut status, &drivers);
        status.args([
            "status", "--porcelain", "--untracked-files=all", "--ignore-submodules=none",
        ]);
        let out = run_git_bounded_with_timeout(
            status, MAX_COMMAND_STDOUT_BYTES, MAX_STDERR_BYTES, timeout,
        )?;
        if !out.status.success() || out.stdout_truncated || !out.stdout.is_empty() {
            return Err(WorktreeError::Conflict("dirty or unreadable worktree".into()));
        }
        verify_registration(&canonical_target, &wt_git_dir)?;
        Some(inv)
    } else {
        None
    };
    execute_quarantine_removal(
        canonical_repo, canonical_root, &canonical_target, worktree_id, wt_git_dir, contents,
        &identity,
    )
}

fn is_valid_git_sha(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Resolve a worktree's `HEAD` commit SHA purely from filesystem metadata without
/// spawning `git`. Returns `None` on any ambiguity, redirect, or unsupported ref format
/// so callers fall back cleanly to `git worktree list`.
fn resolve_head_fast(git_dir: &Path) -> Option<String> {
    crate::storage::verify_dir_no_reparse(git_dir).ok()?;
    let head_bytes = crate::storage::read(&git_dir.join("HEAD"), 512).ok()?;
    let head = std::str::from_utf8(&head_bytes).ok()?.trim();
    if let Some(ref_name) = head.strip_prefix("ref:") {
        let ref_name = ref_name.trim();
        if !ref_name.starts_with("refs/")
            || ref_name.contains("..")
            || ref_name.contains('\\')
            || ref_name.bytes().any(|b| b < 0x20 || b == 0x7f)
        {
            return None;
        }
        let is_per_worktree_ref = ref_name.starts_with("refs/worktree/")
            || ref_name.starts_with("refs/bisect/")
            || ref_name.starts_with("refs/rewritten/");
        if is_per_worktree_ref {
            let loose = git_dir.join(ref_name);
            if crate::storage::regular_exists_no_follow(&loose).ok()? {
                let val = crate::storage::read(&loose, 128).ok()?;
                let sha = std::str::from_utf8(&val).ok()?.trim();
                return is_valid_git_sha(sha).then(|| sha.to_owned());
            }
            return None;
        }
        let common_bytes = crate::storage::read(
            &git_dir.join("commondir"),
            crate::worktrees::MAX_REV_PARSE_PATH_BYTES,
        )
        .ok()?;
        let common_raw = std::str::from_utf8(&common_bytes).ok()?.trim();
        if common_raw.is_empty() {
            return None;
        }
        let common_dir = {
            let p = Path::new(common_raw);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                git_dir.join(p)
            }
        };
        crate::storage::verify_dir_no_reparse(&common_dir).ok()?;
        let loose = common_dir.join(ref_name);
        if crate::storage::regular_exists_no_follow(&loose).ok()? {
            let val = crate::storage::read(&loose, 128).ok()?;
            let sha = std::str::from_utf8(&val).ok()?.trim();
            return is_valid_git_sha(sha).then(|| sha.to_owned());
        }
        let packed = common_dir.join("packed-refs");
        if crate::storage::regular_exists_no_follow(&packed).ok()? {
            let bytes = crate::storage::read(&packed, 512 * 1024).ok()?;
            let text = std::str::from_utf8(&bytes).ok()?;
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
                    continue;
                }
                if let Some((sha, name)) = line.split_once(' ')
                    && name == ref_name
                    && is_valid_git_sha(sha)
                {
                    return Some(sha.to_owned());
                }
            }
        }
        None
    } else {
        is_valid_git_sha(head).then(|| head.to_owned())
    }
}

impl WorktreeService {
    /// Return the external 2-slot `CARGO_TARGET_DIR` leased to `worktree_id`, if any.
    pub fn cargo_target_dir(&self, worktree_id: &str) -> Option<PathBuf> {
        validate_worktree_id(worktree_id).ok()?;
        let target = self.worktree_root.join(worktree_id);
        let pool =
            crate::worktrees::lifecycle::CargoTargetPool::for_worktree_root(&self.worktree_root)?;
        pool.lookup(worktree_id, Some(&target))
            .map(|lease| lease.target_dir)
    }

    /// Sub-15ms quarantine removal that resolves owning allowlisted repository directly
    /// from `.git/worktrees/<name>` metadata (without spawning `git worktree list`) and
    /// drains the quarantined tree asynchronously on the bounded graveyard pool.
    pub fn remove_fast(
        &self,
        worktree_id: &str,
        force: bool,
    ) -> Result<WorktreeRemoval, WorktreeError> {
        if self.cleanup.shared() {
            return Err(WorktreeError::Conflict(
                "only the primary daemon can remove worktrees".into(),
            ));
        }
        validate_worktree_id(worktree_id)?;
        // `self.worktree_root` was already canonicalized and forbidden-checked at construction;
        // re-verify locality and zero reparse points without re-canonicalizing 6 system roots.
        crate::worktrees::cleanup::local(&self.worktree_root)?;
        crate::storage::verify_dir_no_reparse(&self.worktree_root).map_err(|err| {
            if err.kind() == io::ErrorKind::InvalidData {
                WorktreeError::ForbiddenPath(format!("worktree_root is redirected: {err}"))
            } else {
                WorktreeError::Io(err)
            }
        })?;
        let canonical_root = &self.worktree_root;
        let candidate = canonical_root.join(worktree_id);
        verify_direct_child(canonical_root, &candidate, worktree_id)?;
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
        verify_direct_child(canonical_root, &canonical_target, worktree_id)?;

        let mut found = None;
        for repo in &self.allowed_repos {
            let dot_git = repo.join(".git");
            if let Ok(m) = fs::symlink_metadata(&dot_git)
                && !is_reparse_or_symlink(&m)
                && m.is_dir()
            {
                let meta_dir = dot_git.join("worktrees");
                let direct = meta_dir.join(worktree_id);
                if let Ok(dm) = fs::symlink_metadata(&meta_dir)
                    && !is_reparse_or_symlink(&dm)
                    && dm.is_dir()
                    && let Ok(em) = fs::symlink_metadata(&direct)
                    && !is_reparse_or_symlink(&em)
                    && em.is_dir()
                    && let Ok(canon_direct) = fs::canonicalize(&direct)
                    && crate::worktrees::cleanup::verify_backlink(&canonical_target, &canon_direct)
                        .is_ok()
                {
                    found = Some((repo.clone(), Some(canon_direct)));
                    break;
                }
            }
            if let Ok(admin) =
                registered_worktree_metadata(repo, &canonical_target, self.git_timeout)
            {
                found = Some((repo.clone(), Some(admin)));
                break;
            }
        }
        let (owner_repo, known_admin) = match found {
            Some(pair) => pair,
            None => {
                let (repo, _) =
                    self.find_owning_repo(&canonical_target, || Ok(self.git_timeout))?;
                (repo, None)
            }
        };
        let _mutation = DiffCacheMutation::begin(&self.diff_cache);
        crate::worktrees::lifecycle::with_lifecycle_workspace(
            &owner_repo,
            &canonical_target,
            self.bridge_db.as_deref(),
            || {
                remove_worktree_locked_with_admin(
                    &owner_repo,
                    canonical_root,
                    &canonical_target,
                    worktree_id,
                    force,
                    self.git_timeout,
                    known_admin,
                )
            },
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
        let cap = max_bytes.unwrap_or(self.default_diff_max_bytes);
        if !(1..=MAX_DIFF_MAX_BYTES).contains(&cap) {
            return Err(WorktreeError::InvalidInput(format!(
                "max_bytes must be in 1..={MAX_DIFF_MAX_BYTES}"
            )));
        }
        let target = self.resolve_target(worktree_id)?;
        let revision = self
            .diff_cache
            .lock()
            .expect("diff cache poisoned")
            .revision();

        // Check DiffCache BEFORE spawning `git worktree list` so cache hits avoid subprocesses.
        #[cfg(test)]
        let bypass_fast_cache =
            BEFORE_DIFF_METADATA_HOOK.with(|slot| slot.borrow().is_some());
        #[cfg(not(test))]
        let bypass_fast_cache = false;

        if !bypass_fast_cache && revision.is_some() {
            let candidate = {
                let mut cache = self.diff_cache.lock().expect("diff cache poisoned");
                if cache.revision() == revision
                    && let Some(entry) = cache.entries.get(&target)
                {
                    if entry.started.elapsed() < DIFF_CACHE_TTL && entry.snapshot.max_bytes == cap {
                        Some((
                            entry.git_dir.clone(),
                            entry.resolved_head.clone(),
                            entry.snapshot.clone(),
                        ))
                    } else {
                        cache.entries.remove(&target);
                        None
                    }
                } else {
                    None
                }
            };
            if let Some((git_dir, resolved_head, snapshot)) = candidate {
                let current_meta = (!resolved_head.is_empty()
                    && crate::worktrees::cleanup::verify_backlink(&target, &git_dir).is_ok()
                    && resolve_head_fast(&git_dir).as_deref() == Some(resolved_head.as_str()))
                .then(|| DiffMetadata::read(&git_dir))
                .flatten();
                let mut cache = self.diff_cache.lock().expect("diff cache poisoned");
                if cache.revision() == revision {
                    let hit = current_meta.as_ref().is_some_and(|meta| {
                        cache.entries.get(&target).is_some_and(|entry| {
                            entry.started.elapsed() < DIFF_CACHE_TTL
                                && entry.git_dir == git_dir
                                && entry.resolved_head == resolved_head
                                && entry.metadata == *meta
                                && entry.snapshot.max_bytes == cap
                        })
                    });
                    if hit {
                        return Ok(snapshot);
                    }
                    cache.entries.remove(&target);
                }
            }
        }

        let (owner_repo, resolved_head) = self.find_owning_repo(&target, remaining)?;
        #[cfg(test)]
        if let Some(hook) = BEFORE_DIFF_METADATA_HOOK.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
        // `find_owning_repo` already verified `target` is a registered linked worktree of
        // `owner_repo`; resolve its authoritative metadata directly (matching `verify`).
        let git_dir = registered_worktree_metadata(&owner_repo, &target, remaining()?)?;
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

    pub(crate) fn reserve_verification(
        &self,
        id: &str,
    ) -> Result<crate::workspace_lease::WorkspaceReservationGuard<'static>, WorktreeError> {
        use crate::workspace_lease::{GLOBAL_COORDINATOR, ReservationKind};
        validate_worktree_id(id)?;
        GLOBAL_COORDINATOR
            .reserve_paths(
                &[&self.worktree_root.join(id)],
                ReservationKind::Delegate,
                true,
            )
            .ok_or_else(|| WorktreeError::Conflict("workspace busy".into()))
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
        let _reservation = self.reserve_verification(worktree_id)?;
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

    pub(super) fn resolve_target(&self, worktree_id: &str) -> Result<PathBuf, WorktreeError> {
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
            "core.quotepath=false",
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
}
