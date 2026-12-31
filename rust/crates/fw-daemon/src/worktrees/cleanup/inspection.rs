impl WorktreeService {
    fn inspect(
        &self,
        root: &Path,
        id: &str,
        ttl: Duration,
        s: &mut Summary,
    ) -> Result<(), WorktreeError> {
        let target = root.join(id);
        verify_direct_child(root, &target, id)?;
        let identity = Directory::capture(&target)?;
        let target_key = key(&target).ok_or_else(conflict)?;
        let mut owner = None;
        for repo in self.project_paths() {
            verify_repo_root(repo, self.git_timeout())?;
            let registry = read_worktree_registry(repo, self.git_timeout())?;
            if registry.stdout_truncated {
                return Err(conflict());
            }
            for (idx, (path, _, _)) in parse_worktree_list_z(&registry.stdout, false)
                .into_iter()
                .enumerate()
            {
                if key(&path).ok_or_else(conflict)? == target_key {
                    if idx == 0 || owner.is_some() {
                        return Err(conflict());
                    }
                    owner = Some(repo);
                }
            }
        }
        let repo = owner
            .or_else(|| self.project_paths().first())
            .ok_or_else(conflict)?;
        with_lifecycle_workspace(repo, &target, self.bridge_db.as_deref(), || {
            let mut metadata = None;
            let mut drivers = BTreeSet::new();
            if validate_worktree_root(root)? != root
                || !idle(&target, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES })
            {
                return Ok(());
            }
            verify_direct_child(root, &fs::canonicalize(&target)?, id)?;
            if owner.is_none() {
                if fs::read_dir(&target)?.next().is_some() {
                    s.skipped_dirty += 1;
                    return Ok(());
                }
            } else {
                let timeout = self.git_timeout();
                let dir = resolve_registered_worktree_git_dir(repo, &target, timeout)?;
                verify_registration(&target, &dir)?;
                if !idle(&dir, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES }) {
                    return Err(conflict());
                }
                collect_filter_drivers(removal_command(&dir, &target), &mut drivers, timeout)?;
                let git = |args: &[&str]| removal_probe(&dir, &target, &drivers, timeout, args);
                let read_head = || fw_core::git_read::Repository::from_git_dir(&dir)
                    .and_then(|repo| repo.head()).ok_or_else(conflict);
                let head = read_head()?;
                check_removal_index(&dir, &target, &drivers, timeout)?;
                check_admin_markers(&dir)?;
                if entry_present(&target.join(".gitmodules"))? {
                    return Err(conflict());
                }
                if !git(&[
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ])?
                .is_empty()
                    || check_ignored_untracked(&dir, &target, timeout).is_err()
                {
                    s.skipped_dirty += 1;
                    return Ok(());
                }
                let upstream = git(&[
                    "for-each-ref",
                    "--format=%(if)%(HEAD)%(then)%(upstream)%(end)",
                    "refs/heads",
                ])?;
                let pushed = if upstream.trim().starts_with("refs/remotes/") {
                    git(&["rev-parse", "--symbolic-full-name", "@{u}"])?
                        .trim()
                        .starts_with("refs/remotes/")
                        && git(&["rev-list", "--count", "@{u}..HEAD"])?.trim() == "0"
                } else {
                    git(&["branch", "-r", "--contains", "HEAD", "--format=%(refname)"])?
                        .lines()
                        .any(|r| r.starts_with("refs/remotes/"))
                };
                if !pushed {
                    s.skipped_unpushed += 1;
                    return Ok(());
                }
                if read_head()? != head {
                    return Err(conflict());
                }
                let inv = inventory(&target)?;
                metadata = Some((dir, inv));
            }
            if !idle(&target, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES })
                || metadata
                    .as_ref()
                    .is_some_and(|(d, _)| !idle(d, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES }))
            {
                return Err(conflict());
            }
            if s.dry_run {
                self.while_idle(&[&target], || remaining(ttl))?;
            } else {
                let _mutation = diff::DiffCacheMutation::begin(&self.diff_cache);
                let pending = self.while_idle(&[&target], || {
                    remaining(ttl)?;
                    if let Some((admin, _)) = &metadata {
                        verify_registration(&target, admin)?;
                    }
                    quarantine(root, &target, id, metadata, &identity)
                })?;
                // Keep the quarantine guard and workspace leases through unregister,
                // but let unrelated sessions use the store during the file walk.
                if let Some((record, _guard)) = pending {
                    release_cargo_target_slot(root, id, Some(&target));
                    resume_quarantine(root, &record)?;
                }
                s.removed_count += 1;
            }
            s.candidates.push(id.into());
            Ok(())
        })
    }
    fn while_idle<T>(
        &self,
        targets: &[&Path],
        action: impl FnOnce() -> Result<T, WorktreeError>,
    ) -> Result<T, WorktreeError> {
        let runtime = self.cleanup.runtime.get();
        let sessions = runtime
            .map(|r| r.sessions.upgrade().ok_or_else(conflict))
            .transpose()?;
        let store = sessions.as_ref().map(|s| s.thread_store());
        let guard = store
            .as_ref()
            .map(|s| s.try_lock().map_err(|_| conflict()))
            .transpose()?;
        if let Some(store) = guard.as_ref()
            && !store
                .all_delegates(
                    || remaining(Duration::from_secs(1)).is_ok(),
                    |d| {
                        let pending_handover = d.state == crate::threads::DelegateState::Continued
                            && (store.delivery_pending(&d.id).unwrap_or(true)
                                || d.checkpoint
                                    .as_ref()
                                    .and_then(|c| c.relaunched_as.as_deref())
                                    .is_some_and(|next| store.get_delegate(next).is_err()));
                        (d.state.is_terminal() && !pending_handover)
                            || !d
                                .worktree
                                .as_deref()
                                .is_some_and(|w| targets.iter().any(|target| overlaps(target, w)))
                    },
                )
                .map_err(|_| conflict())?
        {
            return Err(conflict());
        }
        if self.cleanup.shared() {
            return Err(conflict());
        }
        if sessions
            .as_ref()
            .is_some_and(|s| s.has_live_or_unknown_delegates())
        {
            return Err(conflict());
        }
        for &target in targets {
            if let Some(db) = &self.bridge_db {
                crate::t3_integration::check_idle(db, target, "", &["worktree"])
                    .map_err(|_| conflict())?;
            }
            if runtime.is_some_and(|r| claimed(&r.dir, target)) {
                return Err(conflict());
            }
        }
        action()
    }
}
