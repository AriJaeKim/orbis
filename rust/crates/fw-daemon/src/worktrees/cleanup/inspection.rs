#[cfg(test)]
type PruneCandidateHook = Box<dyn FnMut(&str)>;

#[cfg(test)]
thread_local! {
    /// Test-only hook invoked after each inspected candidate in `WorktreeService::prune`.
    static AFTER_PRUNE_CANDIDATE_HOOK: std::cell::RefCell<Option<PruneCandidateHook>> =
        const { std::cell::RefCell::new(None) };
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RegistryOwner {
    Unique(PathBuf),
    Ambiguous,
}

#[derive(Debug)]
struct BatchRegistrySnapshot {
    revision: u64,
    entries: std::collections::HashMap<PathBuf, RegistryOwner>,
}

/// Per-batch worktree registry cache scoped to a single `prune()` sweep.
///
/// Tracks `DiffCache::revision()` alongside local self-mutations so self-quarantines
/// keep the cache warm across a `BATCH = 64` sweep while any concurrent external
/// `create`/`remove` invalidates and reloads the registry cleanly.
#[derive(Default, Debug)]
struct BatchRegistryCache {
    snapshot: Option<BatchRegistrySnapshot>,
}

impl BatchRegistryCache {
    fn owner_for(
        &mut self,
        service: &WorktreeService,
        target_key: &Path,
    ) -> Result<Option<PathBuf>, WorktreeError> {
        let current_rev = service.diff_cache_revision();
        if let Some(snapshot) = self
            .snapshot
            .as_ref()
            .filter(|snapshot| current_rev == Some(snapshot.revision))
        {
            return Self::lookup(&snapshot.entries, target_key);
        }

        self.snapshot = None;
        let (entries, stable_rev) = service.load_registry_snapshot()?;
        let outcome = Self::lookup(&entries, target_key);
        if let Some(revision) = stable_rev {
            self.snapshot = Some(BatchRegistrySnapshot { revision, entries });
        }
        outcome
    }

    fn lookup(
        entries: &std::collections::HashMap<PathBuf, RegistryOwner>,
        target_key: &Path,
    ) -> Result<Option<PathBuf>, WorktreeError> {
        match entries.get(target_key) {
            Some(RegistryOwner::Unique(repo)) => Ok(Some(repo.clone())),
            Some(RegistryOwner::Ambiguous) => Err(conflict()),
            None => Ok(None),
        }
    }

    fn note_self_mutation_unchanged(&mut self) {
        if let Some(snapshot) = &mut self.snapshot {
            snapshot.revision = snapshot.revision.wrapping_add(1);
        }
    }

    fn note_self_removed(&mut self, removed_key: &Path) {
        let Some(snapshot) = &mut self.snapshot else {
            return;
        };
        match snapshot.entries.get(removed_key) {
            Some(RegistryOwner::Ambiguous) => {
                self.snapshot = None;
            }
            Some(RegistryOwner::Unique(_)) => {
                snapshot.entries.remove(removed_key);
                snapshot.revision = snapshot.revision.wrapping_add(1);
            }
            None => {
                snapshot.revision = snapshot.revision.wrapping_add(1);
            }
        }
    }

    fn invalidate(&mut self) {
        self.snapshot = None;
    }
}

impl WorktreeService {
    fn diff_cache_revision(&self) -> Option<u64> {
        self.diff_cache
            .lock()
            .ok()
            .and_then(|cache| cache.revision())
    }

    fn load_registry_snapshot(
        &self,
    ) -> Result<(std::collections::HashMap<PathBuf, RegistryOwner>, Option<u64>), WorktreeError>
    {
        let rev_before = self.diff_cache_revision();
        let mut entries = std::collections::HashMap::new();
        for repo in self.project_paths() {
            let timeout = remaining(self.git_timeout())?;
            verify_repo_root(repo, timeout)?;
            let timeout = remaining(self.git_timeout())?;
            let registry = read_worktree_registry(repo, timeout)?;
            if registry.stdout_truncated {
                return Err(conflict());
            }
            for (idx, (path, _, _)) in parse_worktree_list_z(&registry.stdout, false)
                .into_iter()
                .enumerate()
            {
                let entry_key = key(&path).ok_or_else(conflict)?;
                if idx == 0 {
                    entries.insert(entry_key, RegistryOwner::Ambiguous);
                } else {
                    entries
                        .entry(entry_key)
                        .and_modify(|existing| *existing = RegistryOwner::Ambiguous)
                        .or_insert_with(|| RegistryOwner::Unique(repo.clone()));
                }
            }
        }
        let rev_after = self.diff_cache_revision();
        let stable_rev = rev_before.filter(|&before| rev_after == Some(before));
        Ok((entries, stable_rev))
    }

    fn inspect(
        &self,
        root: &Path,
        id: &str,
        ttl: Duration,
        s: &mut Summary,
        batch_registry: &mut BatchRegistryCache,
    ) -> Result<(), WorktreeError> {
        let target = root.join(id);
        verify_direct_child(root, &target, id)?;
        let identity = Directory::capture(&target)?;
        let target_key = key(&target).ok_or_else(conflict)?;
        let owner = batch_registry.owner_for(self, &target_key)?;
        let repo = owner
            .as_deref()
            .or_else(|| self.project_paths().first().map(PathBuf::as_path))
            .ok_or_else(conflict)?;
        with_lifecycle_workspace(repo, &target, self.bridge_db.as_deref(), || {
            let mut metadata = None;
            let mut drivers = BTreeSet::new();
            if validate_worktree_root(root)? != root
                || !idle(&target, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES })
            {
                return Ok(());
            }
            let canonical_target = fs::canonicalize(&target)?;
            verify_direct_child(root, &canonical_target, id)?;
            if owner.is_none() {
                if fs::read_dir(&target)?.next().is_some() {
                    s.skipped_dirty += 1;
                    return Ok(());
                }
            } else {
                let timeout = self.git_timeout();
                if canonical_target == repo {
                    return Err(conflict());
                }
                let dir = match registered_worktree_metadata(repo, &canonical_target, timeout) {
                    Ok(dir) => dir,
                    Err(err) => {
                        if matches!(err, WorktreeError::NotFound(_)) {
                            batch_registry.invalidate();
                        }
                        return Err(err);
                    }
                };
                verify_registration(&target, &dir)?;
                if !idle(&dir, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES }) {
                    return Err(conflict());
                }
                collect_filter_drivers_in_context(&target, Some(&dir), &mut drivers, timeout)?;
                let git = |args: &[&str]| removal_probe(&dir, &target, &drivers, timeout, args);
                let read_head = || fw_core::git_read::Repository::from_git_dir(&dir)
                    .and_then(|repo| repo.head()).ok_or_else(conflict);
                let head = read_head()?;
                check_removal_index(&dir, &target, &drivers, timeout)?;
                check_admin_markers(&dir)?;
                if entry_present(&target.join(".gitmodules"))? {
                    return Err(conflict());
                }
                if !is_worktree_clean_or_git(&dir, &target, &drivers, timeout, || {
                    WorktreeError::LimitExceeded("removal probe incomplete".into())
                })?
                    || check_ignored_untracked(&dir, &target, timeout).is_err()
                {
                    s.skipped_dirty += 1;
                    return Ok(());
                }
                let gix_pushed = drivers
                    .is_empty()
                    .then(|| {
                        fw_core::git_read::Repository::from_git_dir_with_worktree(&dir, &target)
                            .and_then(|repo| repo.is_head_pushed(Instant::now() + timeout))
                    })
                    .flatten();
                let pushed = match gix_pushed {
                    Some(pushed) => pushed,
                    None => {
                        let upstream = git(&[
                            "for-each-ref",
                            "--format=%(if)%(HEAD)%(then)%(upstream)%(end)",
                            "refs/heads",
                        ])?;
                        if upstream.trim().starts_with("refs/remotes/") {
                            git(&["rev-parse", "--symbolic-full-name", "@{u}"])?
                                .trim()
                                .starts_with("refs/remotes/")
                                && git(&["rev-list", "--count", "@{u}..HEAD"])?.trim() == "0"
                        } else {
                            git(&["branch", "-r", "--contains", "HEAD", "--format=%(refname)"])?
                                .lines()
                                .any(|r| r.starts_with("refs/remotes/"))
                        }
                    }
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
                let mut mutate_or_tamper = false;
                let _mutation = diff::DiffCacheMutation::begin(&self.diff_cache);
                let pending = match self.while_idle(&[&target], || {
                    remaining(ttl)?;
                    if let Some((admin, _)) = &metadata
                        && let Err(err) = verify_registration(&target, admin)
                    {
                        mutate_or_tamper = true;
                        return Err(err);
                    }
                    mutate_or_tamper = true;
                    quarantine(root, &target, id, metadata, &identity)
                }) {
                    Ok(pending) => pending,
                    Err(err) => {
                        if mutate_or_tamper {
                            batch_registry.invalidate();
                        } else {
                            batch_registry.note_self_mutation_unchanged();
                        }
                        return Err(err);
                    }
                };
                // Keep the quarantine guard and workspace leases through unregister,
                // but let unrelated sessions use the store during the file walk.
                if let Some((record, _guard)) = pending {
                    release_cargo_target_slot(root, id, Some(&target));
                    if let Err(err) = resume_quarantine(root, &record) {
                        batch_registry.invalidate();
                        return Err(err);
                    }
                }
                batch_registry.note_self_removed(&target_key);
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
