impl WorktreeService {
    #[cfg(test)]
    pub(crate) fn start_cleanup(
        self: &Arc<Self>,
        dir: &Path,
        sessions: &Arc<SessionService>,
        shared: bool,
    ) -> io::Result<()> {
        self.start_cleanup_with_budget(dir, sessions, shared, Default::default())
    }

    pub(crate) fn start_cleanup_with_budget(
        self: &Arc<Self>,
        dir: &Path,
        sessions: &Arc<SessionService>,
        shared: bool,
        background: crate::resource_telemetry::Background,
    ) -> io::Result<()> {
        let c = &self.cleanup;
        c.runtime
            .set(Runtime {
                dir: dir.into(),
                sessions: Arc::downgrade(sessions),
                shared,
            })
            .map_err(|_| io::Error::other("cleanup already started"))?;
        *c.last.lock().unwrap() = storage::read(&dir.join(SUMMARY), 65536)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        if !shared && let Err(err) = self.recover_graveyard() {
            eprintln!("worktree graveyard recovery skipped: {err}");
        }
        if c.enabled && !shared {
            let weak = Arc::downgrade(self);
            let interval = c.interval;
            std::thread::Builder::new()
                .name("worktree-prune".into())
                .spawn(move || {
                    loop {
                        let wake = Instant::now() + interval;
                        while Instant::now() < wake {
                            if cancelled() || weak.strong_count() == 0 {
                                return;
                            }
                            std::thread::sleep(
                                Duration::from_millis(200)
                                    .min(wake.saturating_duration_since(Instant::now())),
                            );
                        }
                        if cancelled() {
                            break;
                        }
                        let Some(svc) = weak.upgrade() else { break };
                        if let Some(Err(e)) = svc.periodic_prune(&background) {
                            eprintln!("worktree cleanup skipped: {e}")
                        }
                    }
                })?;
        }
        Ok(())
    }
    fn periodic_prune(
        &self,
        background: &crate::resource_telemetry::Background,
    ) -> Option<Result<Summary, WorktreeError>> {
        let _permit = background.acquire()?;
        Some(self.prune(Request { dry_run: false, min_idle_secs: None }))
    }

    /// Crash-resumable startup sweep: discover interrupted graveyard tickets and pinned
    /// quarantine records left by a prior crash and enqueue them onto `fw-worktree-graveyard`.
    pub(crate) fn recover_graveyard(&self) -> Result<usize, WorktreeError> {
        if self.cleanup.shared() {
            return Ok(0);
        }
        let root = validate_removal_root(self.worktree_root())?;
        if let Some(pool) = CargoTargetPool::for_worktree_root(&root) {
            let _ = pool.reclaim_stale();
        }
        let mut enqueued = self.recover_graveyard_tickets(&root)?;
        let records = self.recovery_records(&root, self.git_timeout())?;
        for (name, (_repo, admin)) in records {
            let hidden = root.join(&name);
            if verify_direct_child(&root, &hidden, &name).is_err() {
                continue;
            }
            let Ok(record) = Record::read(&admin) else {
                continue;
            };
            if !record.is_graveyard() || record.hidden != hidden || record.admin != admin {
                continue;
            }
            let Some(id) = record.original.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if validate_worktree_id(id).is_err()
                || verify_direct_child(&root, &record.original, id).is_err()
                || verify_worktree_absent(&record.original, id).is_err()
                || self
                    .while_idle(&[&record.original, &hidden], || Ok(()))
                    .is_err()
            {
                continue;
            }
            let Some(guard) = QuarantineGuard::acquire(&hidden) else {
                continue;
            };
            release_cargo_target_slot(&root, id, Some(&record.original));
            enqueue_graveyard_ticket(root.clone(), record, None, false, guard);
            enqueued += 1;
        }
        Ok(enqueued)
    }

    fn recover_graveyard_tickets(&self, root: &Path) -> Result<usize, WorktreeError> {
        let mut enqueued = 0usize;
        for (_name, (_repo, ticket)) in self.graveyard_tickets(root, self.git_timeout())? {
            let Ok(record) = Record::read_file(&ticket) else {
                continue;
            };
            let Some(id) = record.original.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(guard) = QuarantineGuard::acquire(&record.hidden) else {
                continue;
            };
            let hidden_present = entry_present(&record.hidden)?;
            let Ok(admin_same) = record.admin_matches_identity() else {
                continue;
            };
            if !hidden_present {
                if !admin_same || entry_present(&record.original)? {
                    let _ = storage::remove_if_present(&ticket);
                    continue;
                }
                if self
                    .while_idle(&[&record.original, &record.hidden], || Ok(()))
                    .is_err()
                {
                    continue;
                }
            } else {
                if record.pin_hidden().is_err() {
                    continue;
                }
                if admin_same
                    && (verify_worktree_absent(&record.original, id).is_err()
                        || self
                            .while_idle(&[&record.original, &record.hidden], || Ok(()))
                            .is_err())
                {
                    continue;
                }
                if !admin_same && self.while_idle(&[&record.hidden], || Ok(())).is_err() {
                    continue;
                }
            }
            if admin_same {
                release_cargo_target_slot(root, id, Some(&record.original));
            }
            enqueue_graveyard_ticket(root.to_path_buf(), record, Some(ticket), !admin_same, guard);
            enqueued += 1;
        }
        Ok(enqueued)
    }

    pub(crate) fn last_prune(&self) -> Option<Summary> {
        self.cleanup.last.lock().ok()?.clone()
    }
    pub(crate) fn prune(&self, req: Request) -> Result<Summary, WorktreeError> {
        let c = &self.cleanup;
        let mut cursor = c.cursor.try_lock().map_err(|_| conflict())?;
        let ttl = Duration::from_secs(valid_idle(req.min_idle_secs.unwrap_or(c.ttl))?);
        END.set(Some(Instant::now() + Duration::from_secs(60)));
        let _budget = Budget;
        let root = validate_removal_root(self.worktree_root())?;
        if !req.dry_run
            && let Some(pool) = CargoTargetPool::for_worktree_root(&root)
        {
            let _ = pool.reclaim_stale();
        }
        let mut result = Summary {
            dry_run: req.dry_run,
            ..Default::default()
        };
        let mut ids = Vec::new();
        for (i, e) in fs::read_dir(&root)?.enumerate() {
            remaining(ttl)?;
            if i >= MAX_REMOVE_WALK_ENTRIES {
                return Err(conflict());
            }
            if let Ok(id) = e?.file_name().into_string()
                && (id.starts_with(QUARANTINE_PREFIX) || validate_worktree_id(&id).is_ok())
            {
                ids.push(id)
            }
        }
        // A crash or transient background failure can leave a record or graveyard ticket.
        let records = self.recovery_records(&root, ttl)?;
        let tickets = self.graveyard_tickets(&root, ttl)?;
        ids.extend(records.keys().cloned());
        ids.extend(tickets.keys().cloned());
        ids.sort();
        ids.dedup();
        let offset = ids.partition_point(|id| id <= &*cursor);
        ids.rotate_left(offset);

        let mut batch_registry = BatchRegistryCache::default();
        for id in ids.into_iter().take(BATCH) {
            if remaining(ttl).is_err() {
                break;
            }
            if !req.dry_run {
                cursor.clone_from(&id)
            }
            // The cursor mutex covers both fresh and interrupted deletions.
            if id.starts_with(QUARANTINE_PREFIX) {
                let outcome = if let Some((repo, ticket)) = tickets.get(&id) {
                    self.recover_ticket(
                        &root,
                        &id,
                        repo,
                        ticket,
                        ttl,
                        req.dry_run,
                        &mut batch_registry,
                    )
                } else {
                    self.recover(
                        &root,
                        &id,
                        records.get(&id),
                        ttl,
                        req.dry_run,
                        &mut batch_registry,
                    )
                };
                match outcome {
                    Ok(true) => {
                        result.candidates.push(id);
                        if !req.dry_run {
                            result.removed_count += 1;
                        }
                    }
                    Ok(false) => {}
                    Err(WorktreeError::Conflict(_)) => result.skipped_active += 1,
                    Err(_) => result.skipped_unknown += 1,
                }
                continue;
            }
            let target = root.join(&id);
            if !idle(&target, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES }) {
                continue;
            }
            let outcome = self.inspect(&root, &id, ttl, &mut result, &mut batch_registry);
            match outcome {
                Err(WorktreeError::Conflict(_)) => result.skipped_active += 1,
                Err(_) => result.skipped_unknown += 1,
                Ok(()) => {}
            }
            #[cfg(test)]
            AFTER_PRUNE_CANDIDATE_HOOK.with(|slot| {
                if let Some(hook) = slot.borrow_mut().as_mut() {
                    hook(&id);
                }
            });
        }
        result.last_run_ms = chrono::Utc::now().timestamp_millis();
        if let Some(rt) = c.runtime.get().filter(|rt| !rt.shared) {
            storage::atomic(
                &rt.dir.join(SUMMARY),
                &serde_json::to_vec(&result).map_err(io::Error::other)?,
                None,
            )?;
        }
        *c.last.lock().map_err(|_| conflict())? = Some(result.clone());
        Ok(result)
    }
    fn recovery_records(
        &self,
        root: &Path,
        ttl: Duration,
    ) -> Result<BTreeMap<String, (&Path, PathBuf)>, WorktreeError> {
        let mut records = BTreeMap::new();
        if self.cleanup.shared() {
            return Ok(records);
        }
        let timeout = self.git_timeout();
        for repo in self.project_paths() {
            verify_repo_root(repo, timeout)?;
            let registrations = resolve_repo_common_git_dir(repo, timeout)?.join("worktrees");
            storage::verify_dir_no_reparse(&registrations)?;
            if !entry_present(&registrations)? {
                continue;
            }
            for (i, entry) in fs::read_dir(registrations)?.enumerate() {
                remaining(ttl)?;
                if i >= MAX_REMOVE_WALK_ENTRIES {
                    return Err(conflict());
                }
                let admin = entry?.path();
                if !matches!(fs::symlink_metadata(&admin), Ok(m) if m.is_dir() && !storage::is_reparse_or_symlink(&m))
                    || !matches!(
                        storage::regular_exists_no_follow(&admin.join(RECORD)),
                        Ok(true)
                    )
                {
                    continue;
                }
                let Ok(record) = Record::read(&admin) else {
                    continue;
                };
                let Some(name) = record.hidden.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if record.admin != admin
                    || !name.starts_with(QUARANTINE_PREFIX)
                    || record.hidden != root.join(name)
                {
                    continue;
                }
                if records.len() >= MAX_REMOVE_WALK_ENTRIES
                    || records
                        .insert(name.to_owned(), (repo.as_path(), admin))
                        .is_some()
                {
                    return Err(conflict());
                }
            }
        }
        Ok(records)
    }
    fn graveyard_tickets(
        &self,
        root: &Path,
        ttl: Duration,
    ) -> Result<BTreeMap<String, (&Path, PathBuf)>, WorktreeError> {
        let mut tickets = BTreeMap::new();
        if self.cleanup.shared() {
            return Ok(tickets);
        }
        let timeout = self.git_timeout();
        for repo in self.project_paths() {
            verify_repo_root(repo, timeout)?;
            let common = resolve_repo_common_git_dir_fast(repo, timeout)?;
            let graveyard = common.join(GRAVEYARD_DIR);
            storage::verify_dir_no_reparse(&graveyard)?;
            if !entry_present(&graveyard)? {
                continue;
            }
            let registrations = common.join("worktrees");
            for (i, entry) in fs::read_dir(&graveyard)?.enumerate() {
                remaining(ttl)?;
                if i >= MAX_REMOVE_WALK_ENTRIES {
                    return Err(conflict());
                }
                let ticket = entry?.path();
                if ticket.extension().and_then(|e| e.to_str()) != Some("json")
                    || !matches!(storage::regular_exists_no_follow(&ticket), Ok(true))
                {
                    continue;
                }
                let Ok(record) = Record::read_file(&ticket) else {
                    continue;
                };
                let Some(name) = record.hidden.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let Some(id) = record.original.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !name.starts_with(QUARANTINE_PREFIX)
                    || record.hidden != root.join(name)
                    || validate_worktree_id(id).is_err()
                    || verify_direct_child(root, &record.original, id).is_err()
                    || record.admin.parent() != Some(registrations.as_path())
                {
                    continue;
                }
                if tickets.len() >= MAX_REMOVE_WALK_ENTRIES
                    || tickets
                        .insert(name.to_owned(), (repo.as_path(), ticket))
                        .is_some()
                {
                    return Err(conflict());
                }
            }
        }
        Ok(tickets)
    }
    #[allow(
        clippy::too_many_arguments,
        reason = "batch registry cache threaded through ticket recovery"
    )]
    fn recover_ticket(
        &self,
        root: &Path,
        name: &str,
        repo: &Path,
        ticket: &Path,
        ttl: Duration,
        dry_run: bool,
        batch_registry: &mut BatchRegistryCache,
    ) -> Result<bool, WorktreeError> {
        use crate::workspace_lease::{GLOBAL_COORDINATOR, ReservationKind};
        if self.cleanup.shared() {
            return Err(conflict());
        }
        let hidden = root.join(name);
        verify_direct_child(root, &hidden, name)?;
        let Some(_guard) = QuarantineGuard::acquire(&hidden) else {
            return Ok(false);
        };
        let record = Record::read_file(ticket)?;
        let id = record
            .original
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(conflict)?;
        if record.hidden != hidden {
            return Err(conflict());
        }
        validate_worktree_id(id)?;
        verify_direct_child(root, &record.original, id)?;
        let hidden_present = entry_present(&hidden)?;
        let admin_same = record.admin_matches_identity()?;
        if !hidden_present && (!admin_same || entry_present(&record.original)?) {
            if !dry_run {
                let _ = storage::remove_if_present(ticket);
            }
            return Ok(false);
        }
        let mut finish = || -> Result<bool, WorktreeError> {
            let _h = GLOBAL_COORDINATOR
                .reserve_paths(&[&hidden], ReservationKind::Restore, true)
                .ok_or_else(conflict)?;
            let _lease = GLOBAL_COORDINATOR
                .try_acquire_lease(&hidden)
                .ok_or_else(conflict)?;
            if admin_same {
                verify_worktree_absent(&record.original, id)?;
                self.while_idle(&[&record.original, &hidden], || remaining(ttl))?;
            } else {
                self.while_idle(&[&hidden], || remaining(ttl))?;
            }
            if dry_run {
                record.preflight_hidden()?;
                if admin_same {
                    storage::verify_dir_no_reparse(&record.admin)?;
                    check_admin_markers(&record.admin)?;
                }
                return Ok(true);
            }
            if hidden_present {
                let _pin = record.pin_hidden()?;
            }
            let _mutation = admin_same.then(|| diff::DiffCacheMutation::begin(&self.diff_cache));
            let drained = drain_graveyard_ticket(root, &record, ticket, !admin_same);
            if admin_same {
                match &drained {
                    Ok(()) => {
                        if let Some(removed_key) = key(&record.original) {
                            batch_registry.note_self_removed(&removed_key);
                        } else {
                            batch_registry.invalidate();
                        }
                    }
                    Err(_) => batch_registry.invalidate(),
                }
            }
            drained?;
            if admin_same {
                release_cargo_target_slot(root, id, Some(&record.original));
            }
            Ok(true)
        };
        if admin_same {
            with_lifecycle_workspace(repo, &record.original, self.bridge_db.as_deref(), finish)
        } else {
            finish()
        }
    }
    fn recover(
        &self,
        root: &Path,
        name: &str,
        registration: Option<&(&Path, PathBuf)>,
        ttl: Duration,
        dry_run: bool,
        batch_registry: &mut BatchRegistryCache,
    ) -> Result<bool, WorktreeError> {
        if self.cleanup.shared() {
            return Err(conflict());
        }
        let hidden = root.join(name);
        verify_direct_child(root, &hidden, name)?;
        let Some(_guard) = QuarantineGuard::acquire(&hidden) else {
            return Ok(false);
        };
        let (repo, admin) = registration
            .ok_or_else(|| WorktreeError::NotFound("unrecognized quarantine".into()))?;
        let record = Record::read(admin)?;
        if record.hidden != hidden || record.admin != *admin {
            return Err(conflict());
        }
        let original = &record.original;
        let id = original
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(conflict)?;
        validate_worktree_id(id)?;
        verify_direct_child(root, original, id)?;
        with_lifecycle_workspace(repo, original, self.bridge_db.as_deref(), || {
            use crate::workspace_lease::{GLOBAL_COORDINATOR, ReservationKind};
            let _hidden = GLOBAL_COORDINATOR
                .reserve_paths(&[&hidden], ReservationKind::Restore, true)
                .ok_or_else(conflict)?;
            let _lease = GLOBAL_COORDINATOR
                .try_acquire_lease(&hidden)
                .ok_or_else(conflict)?;
            verify_worktree_absent(original, id)?;
            if !idle(admin, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES }) {
                return Err(conflict());
            }
            if entry_present(&hidden)? {
                let _pin = record.pin_hidden()?;
                if !idle(&hidden, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES }) {
                    return Err(conflict());
                }
            }
            self.while_idle(&[original, &hidden], || remaining(ttl))?;
            if dry_run {
                record.preflight()?;
            } else {
                let _mutation = diff::DiffCacheMutation::begin(&self.diff_cache);
                release_cargo_target_slot(root, id, Some(original));
                match resume_quarantine(root, &record) {
                    Ok(()) => {
                        if let Some(removed_key) = key(original) {
                            batch_registry.note_self_removed(&removed_key);
                        } else {
                            batch_registry.invalidate();
                        }
                    }
                    Err(err) => {
                        batch_registry.invalidate();
                        return Err(err);
                    }
                }
            }
            Ok(true)
        })
    }
}

#[cfg(test)]
#[test]
fn w24_background_periodic_prune_defers_but_manual_prune_remains_available() {
    let f = crate::worktrees::tests::TempGitFixture::new("pressure-prune");
    let service = WorktreeService::new(&f.worktree_root, &f.repo).unwrap();
    let budget = crate::resource_telemetry::Background::default();
    let busy = budget.acquire().unwrap();
    assert!(service.periodic_prune(&budget).is_none());
    assert!(service.last_prune().is_none());
    let manual = service
        .prune(Request {
            dry_run: true,
            min_idle_secs: None,
        })
        .unwrap();
    assert!(manual.dry_run);
    drop(busy);
    assert!(!service.periodic_prune(&budget).unwrap().unwrap().dry_run);
    assert!(budget.acquire().is_some());
}
