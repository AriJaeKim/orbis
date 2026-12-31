impl RepoUpdater {
    /// Create a [`RepoUpdater`] rooted at `state_dir` using [`CurlGitHubTransport`].
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self::with_transport(state_dir, Arc::new(CurlGitHubTransport::default()))
    }

    /// Create a [`RepoUpdater`] with an injectable [`GitHubReleaseTransport`].
    #[must_use]
    pub fn with_transport(
        state_dir: impl Into<PathBuf>,
        transport: Arc<dyn GitHubReleaseTransport>,
    ) -> Self {
        let state_dir = state_dir.into();
        let initially_disabled = match read_tombstone_at(&state_dir) {
            Ok(Some(t)) => t.removed,
            Ok(None) => false,
            // Fail closed on corrupt/redirected tombstone or state dir.
            Err(_) => true,
        };
        Self {
            state_dir,
            install_dir: None,
            repo: DEFAULT_UPDATER_REPO.to_owned(),
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            channel: ReleaseChannel::Stable,
            transport,
            lock: Mutex::new(()),
            background_disabled: AtomicBool::new(initially_disabled),
            policy_path: fw_core::managed_policy::managed_policy_path(
                fw_core::managed_policy::PolicyPlatform::current(),
            ),
        }
    }

    /// Configure an explicit install directory for reading `.fw-update-pending.json`
    /// binary rollback hashes (`rollback_binary_sha256`).
    #[must_use]
    pub fn with_install_dir(mut self, install_dir: impl Into<PathBuf>) -> Self {
        self.install_dir = Some(install_dir.into());
        self
    }

    /// Override repository slug and current version (useful in tests or custom builds).
    #[must_use]
    pub fn with_repo_and_version(
        mut self,
        repo: impl Into<String>,
        current_version: impl Into<String>,
    ) -> Self {
        self.repo = repo.into();
        self.current_version = current_version.into();
        self
    }

    /// Select an explicit release channel (defaults to [`ReleaseChannel::Stable`]).
    #[must_use]
    pub fn with_channel(mut self, channel: ReleaseChannel) -> Self {
        self.channel = channel;
        self
    }

    fn notice_cache_key(&self) -> String {
        release_channel::cache_key(&self.releases_latest_url(), self.channel)
    }

    fn eligible_cached_notice(
        &self,
        state: &PersistedUpdaterState,
        notices: &PersistedChannelNotices,
    ) -> (Option<String>, Option<String>, Option<String>) {
        let key = self.notice_cache_key();
        let (raw_version, checked_at, url) = if let Some(entry) = notices.notices.get(&key) {
            (
                entry.latest_version.as_deref(),
                entry.last_checked_at.clone(),
                entry.release_url.clone(),
            )
        } else if self.channel == ReleaseChannel::Stable && self.repo == DEFAULT_UPDATER_REPO {
            // Backward-compatible read of legacy top-level stable notice fields.
            (
                state.latest_version.as_deref(),
                state.last_checked_at.clone(),
                state.release_url.clone(),
            )
        } else {
            (None, None, None)
        };
        match raw_version.filter(|v| release_channel::eligible_version(self.channel, v).is_ok()) {
            Some(ver) => (Some(ver.to_owned()), checked_at, url),
            None => (None, None, None),
        }
    }

    /// Path to `<state_dir>/updater-removed.json`.
    #[must_use]
    pub fn tombstone_path(&self) -> PathBuf {
        self.state_dir.join(UPDATER_TOMBSTONE_FILE_NAME)
    }

    /// Path to `<state_dir>/updater-state.json`.
    #[must_use]
    pub fn state_path(&self) -> PathBuf {
        self.state_dir.join(UPDATER_STATE_FILE_NAME)
    }

    /// Path to `<state_dir>/updater-channel-notices.json`.
    #[must_use]
    pub fn channel_notices_path(&self) -> PathBuf {
        self.state_dir.join(UPDATER_CHANNEL_NOTICES_FILE_NAME)
    }

    /// Canonical GitHub API URL used by `POST /v1/updater/check`.
    #[must_use]
    pub fn releases_latest_url(&self) -> String {
        format!(
            "{GITHUB_API_REPOS_PREFIX}{}{GITHUB_RELEASES_LATEST_SUFFIX}",
            self.repo
        )
    }

    /// Fail-closed check: returns `true` when the updater has been removed or when
    /// the tombstone cannot be proven absent (corrupt/redirected).
    #[must_use]
    pub fn is_removed(&self) -> bool {
        if self.background_disabled.load(Ordering::Acquire) {
            return true;
        }
        match read_tombstone_at(&self.state_dir) {
            Ok(Some(t)) if t.removed => {
                self.background_disabled.store(true, Ordering::Release);
                true
            }
            Ok(Some(_)) | Ok(None) => false,
            Err(_) => {
                self.background_disabled.store(true, Ordering::Release);
                true
            }
        }
    }

    /// Return `true` only when background update checks are explicitly allowed.
    #[must_use]
    pub fn background_checks_enabled(&self) -> bool {
        !self.is_removed() && self.ensure_managed_updates().is_ok()
    }

    fn ensure_managed_updates(&self) -> Result<(), RepoUpdaterError> {
        let policy = fw_core::managed_policy::read_managed_policy_file(&self.policy_path)
            .map_err(|_| RepoUpdaterError::StoreUnavailable(crate::managed::UNAVAILABLE.into()))?;
        // This transport supports only the configured GitHub latest-release feed.
        if let Some(policy) = policy
            && (policy.updates_denial().is_some()
                || policy
                    .limits
                    .updates
                    .as_ref()
                    .and_then(|u| u.feed_url.as_ref())
                    .is_some_and(|url| *url != self.releases_latest_url()))
        {
            return Err(RepoUpdaterError::Managed);
        }
        Ok(())
    }

    /// Read current status without making any network calls.
    pub fn status(&self) -> Result<UpdaterStatus, RepoUpdaterError> {
        let _guard = self.lock_guard();
        let tombstone = read_tombstone_at(&self.state_dir)?;
        let removed = tombstone.as_ref().is_some_and(|t| t.removed);
        self.background_disabled.store(removed, Ordering::Release);
        let state = read_state_at(&self.state_dir)?;
        let notices = read_channel_notices_at(&self.state_dir)?;
        Ok(self.build_status(tombstone.as_ref(), &state, &notices))
    }

    /// Perform an explicit GitHub latest-release check.
    ///
    /// Fails closed with [`RepoUpdaterError::Removed`] (`410 Gone`) and **zero**
    /// transport invocations if the tombstone is present (or [`RepoUpdaterError::StoreUnavailable`]
    /// if the tombstone/state dir is corrupt or redirected).
    ///
    /// Releases `self.lock` across the blocking transport call and re-checks the
    /// tombstone under the lock before persisting state so concurrent `remove()`
    /// never blocks behind a slow network call.
    pub fn check(&self, now: DateTime<Utc>) -> Result<UpdaterStatus, RepoUpdaterError> {
        let url = {
            let _guard = self.lock_guard();
            self.ensure_not_removed_locked()?;
            self.ensure_managed_updates()?;
            let url = self.releases_latest_url();
            if !validate_github_release_url(&url) {
                return Err(RepoUpdaterError::InvalidInput(
                    "invalid repository slug".into(),
                ));
            }
            url
        };

        let response = self
            .transport
            .get_latest_release(&url)
            .map_err(RepoUpdaterError::UpstreamUnavailable)?;
        match response.status {
            HTTP_STATUS_OK => {}
            HTTP_STATUS_NOT_FOUND => return Err(RepoUpdaterError::ReleaseNotFound),
            HTTP_STATUS_TOO_MANY_REQUESTS => return Err(RepoUpdaterError::RateLimited),
            other => {
                return Err(RepoUpdaterError::UpstreamUnavailable(format!(
                    "unexpected GitHub HTTP status {other}"
                )));
            }
        }

        let parsed = parse_github_release_for_channel(&response.body, self.channel)?;
        let _guard = self.lock_guard();
        self.ensure_not_removed_locked()?;
        let mut state = read_state_at(&self.state_dir)?;
        let mut notices = read_channel_notices_at(&self.state_dir)?;
        let checked_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let key = self.notice_cache_key();
        notices.notices.insert(
            key,
            CachedChannelNotice {
                latest_version: Some(parsed.version.clone()),
                last_checked_at: Some(checked_at.clone()),
                release_url: parsed.html_url.clone(),
            },
        );
        write_channel_notices_at(&self.state_dir, &notices)?;
        // Only the default stable feed updates legacy top-level notice fields in
        // updater-state.json, keeping the v1 file rollback-safe and isolated from dev/alt feeds.
        if self.channel == ReleaseChannel::Stable && self.repo == DEFAULT_UPDATER_REPO {
            state.latest_version = Some(parsed.version);
            state.last_checked_at = Some(checked_at);
            state.release_url = parsed.html_url;
            write_state_at(&self.state_dir, &state)?;
        }
        Ok(self.build_status(None, &state, &notices))
    }

    fn ensure_not_removed_locked(&self) -> Result<(), RepoUpdaterError> {
        let tombstone = match read_tombstone_at(&self.state_dir) {
            Ok(t) => t,
            Err(err) => {
                self.background_disabled.store(true, Ordering::Release);
                return Err(err);
            }
        };
        if tombstone.as_ref().is_some_and(|t| t.removed) {
            self.background_disabled.store(true, Ordering::Release);
            return Err(RepoUpdaterError::Removed);
        }
        if self.background_disabled.load(Ordering::Acquire) {
            return Err(RepoUpdaterError::Removed);
        }
        Ok(())
    }

    /// Execute a background update check only if the updater has not been removed.
    ///
    /// Returns `Ok(None)` with **zero** network calls whenever the updater is removed
    /// (including after restart or when the tombstone is corrupt/redirected).
    pub fn background_check(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Option<UpdaterStatus>, RepoUpdaterError> {
        if self.is_removed() {
            return Ok(None);
        }
        match self.check(now) {
            Ok(status) => Ok(Some(status)),
            Err(RepoUpdaterError::Removed | RepoUpdaterError::Managed) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// 1-button complete removal:
    /// 1. Atomically writes `<state_dir>/updater-removed.json` (`removed: true`, `removed_at`).
    /// 2. Clears any persisted update schedule entry from live or persisted `schedules.json`.
    /// 3. Permanently disables all background update checks until explicit [`Self::restore`].
    pub fn remove(
        &self,
        schedules: Option<&ScheduleAccess>,
        now: DateTime<Utc>,
    ) -> Result<UpdaterRemoveResult, RepoUpdaterError> {
        // Disable background checks immediately before acquiring the lock so
        // concurrent checks fail closed and removal is never blocked behind curl.
        self.background_disabled.store(true, Ordering::Release);
        let _guard = self.lock_guard();
        ensure_dir_no_reparse(&self.state_dir)
            .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;

        let tombstone_path = self.tombstone_path();
        // Fail closed if the tombstone path itself is a symlink/reparse point or directory.
        let _ = regular_exists_no_follow(&tombstone_path)
            .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;

        let removed_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let tombstone = UpdaterTombstone {
            removed: true,
            removed_at: removed_at.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&tombstone)
            .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
        atomic(&tombstone_path, &bytes, None)
            .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;

        let deleted_schedule_ids = clear_updater_schedules(&self.state_dir, schedules)?;
        let state = read_state_at(&self.state_dir).unwrap_or_default();
        let notices = read_channel_notices_at(&self.state_dir).unwrap_or_default();
        let (latest_version, last_checked_at, _) = self.eligible_cached_notice(&state, &notices);
        let rollback_sha = effective_rollback_sha(&state);
        let rollback_binary_sha256 = read_rollback_binary_sha256(self.install_dir.as_deref());

        Ok(UpdaterRemoveResult {
            schema_version: SCHEMA_VERSION,
            ok: true,
            enabled: false,
            removed: true,
            removed_at,
            cleared_schedules: deleted_schedule_ids.len(),
            deleted_schedule_ids,
            repo: self.repo.clone(),
            current_version: self.current_version.clone(),
            latest_version,
            last_checked_at,
            rollback_sha,
            rollback_binary_sha256,
        })
    }

    /// Explicit opt-in restore: removes `<state_dir>/updater-removed.json` and
    /// allows checks subject to managed policy. Performs zero network calls itself.
    pub fn restore(&self) -> Result<UpdaterRestoreResult, RepoUpdaterError> {
        let _guard = self.lock_guard();
        verify_dir_no_reparse(&self.state_dir)
            .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
        let tombstone_path = self.tombstone_path();
        if regular_exists_no_follow(&tombstone_path)
            .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?
        {
            remove_if_present(&tombstone_path)
                .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
        }
        self.background_disabled.store(false, Ordering::Release);

        let state = read_state_at(&self.state_dir)?;
        let notices = read_channel_notices_at(&self.state_dir)?;
        let (latest_version, last_checked_at, _) = self.eligible_cached_notice(&state, &notices);
        let rollback_sha = effective_rollback_sha(&state);
        let rollback_binary_sha256 = read_rollback_binary_sha256(self.install_dir.as_deref());

        Ok(UpdaterRestoreResult {
            schema_version: SCHEMA_VERSION,
            ok: true,
            enabled: self.background_checks_enabled(),
            removed: false,
            repo: self.repo.clone(),
            current_version: self.current_version.clone(),
            latest_version,
            last_checked_at,
            rollback_sha,
            rollback_binary_sha256,
        })
    }

    /// Persist or clear the recorded rollback SHA in `<state_dir>/updater-state.json`.
    pub fn set_rollback_sha(&self, sha: Option<&str>) -> Result<(), RepoUpdaterError> {
        let normalized = match sha {
            None => None,
            Some(raw) => {
                let trimmed = raw.trim();
                if !validate_rollback_sha(trimmed) {
                    return Err(RepoUpdaterError::InvalidInput(
                        "invalid rollback_sha".into(),
                    ));
                }
                Some(trimmed.to_owned())
            }
        };
        let _guard = self.lock_guard();
        let mut state = read_state_at(&self.state_dir)?;
        state.rollback_sha = normalized;
        write_state_at(&self.state_dir, &state)
    }

    fn lock_guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn build_status(
        &self,
        tombstone: Option<&UpdaterTombstone>,
        state: &PersistedUpdaterState,
        notices: &PersistedChannelNotices,
    ) -> UpdaterStatus {
        let removed = tombstone.is_some_and(|t| t.removed);
        let removed_at = if removed {
            tombstone.map(|t| t.removed_at.clone())
        } else {
            None
        };
        let (latest_version, last_checked_at, release_url) =
            self.eligible_cached_notice(state, notices);
        let update_available = latest_version
            .as_deref()
            .and_then(|latest| compute_update_available(&self.current_version, latest));
        UpdaterStatus {
            schema_version: SCHEMA_VERSION,
            enabled: !removed && self.ensure_managed_updates().is_ok(),
            removed,
            repo: self.repo.clone(),
            current_version: self.current_version.clone(),
            latest_version,
            last_checked_at,
            rollback_sha: effective_rollback_sha(state),
            rollback_binary_sha256: read_rollback_binary_sha256(self.install_dir.as_deref()),
            removed_at,
            update_available,
            release_url,
        }
    }
}

fn read_tombstone_at(state_dir: &Path) -> Result<Option<UpdaterTombstone>, RepoUpdaterError> {
    verify_dir_no_reparse(state_dir)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    let path = state_dir.join(UPDATER_TOMBSTONE_FILE_NAME);
    let exists = regular_exists_no_follow(&path)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    if !exists {
        return Ok(None);
    }
    let bytes = storage_read(&path, MAX_TOMBSTONE_FILE_BYTES)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    let limits = Limits {
        max_bytes: MAX_TOMBSTONE_FILE_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(&bytes, limits)
        .map_err(|_| RepoUpdaterError::StoreUnavailable("corrupt updater tombstone".into()))?;
    let tombstone: UpdaterTombstone = serde_json::from_value(value).map_err(|_| {
        RepoUpdaterError::StoreUnavailable("invalid updater tombstone schema".into())
    })?;
    Ok(Some(tombstone))
}

fn read_state_at(state_dir: &Path) -> Result<PersistedUpdaterState, RepoUpdaterError> {
    verify_dir_no_reparse(state_dir)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    let path = state_dir.join(UPDATER_STATE_FILE_NAME);
    let exists = regular_exists_no_follow(&path)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    if !exists {
        return Ok(PersistedUpdaterState::default());
    }
    let bytes = storage_read(&path, MAX_UPDATER_STATE_FILE_BYTES)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    let limits = Limits {
        max_bytes: MAX_UPDATER_STATE_FILE_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(&bytes, limits)
        .map_err(|_| RepoUpdaterError::StoreUnavailable("corrupt updater state".into()))?;
    let state: PersistedUpdaterState = serde_json::from_value(value)
        .map_err(|_| RepoUpdaterError::StoreUnavailable("invalid updater state schema".into()))?;
    if state.schema_version != UPDATER_STATE_SCHEMA_VERSION {
        return Err(RepoUpdaterError::StoreUnavailable(
            "unsupported updater state schema_version".into(),
        ));
    }
    Ok(state)
}

fn write_state_at(state_dir: &Path, state: &PersistedUpdaterState) -> Result<(), RepoUpdaterError> {
    ensure_dir_no_reparse(state_dir)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    atomic(&state_dir.join(UPDATER_STATE_FILE_NAME), &bytes, None)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))
}

fn read_channel_notices_at(state_dir: &Path) -> Result<PersistedChannelNotices, RepoUpdaterError> {
    verify_dir_no_reparse(state_dir)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    let path = state_dir.join(UPDATER_CHANNEL_NOTICES_FILE_NAME);
    let exists = regular_exists_no_follow(&path)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    if !exists {
        return Ok(PersistedChannelNotices::default());
    }
    let bytes = storage_read(&path, MAX_UPDATER_CHANNEL_NOTICES_FILE_BYTES)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    let limits = Limits {
        max_bytes: MAX_UPDATER_CHANNEL_NOTICES_FILE_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(&bytes, limits)
        .map_err(|_| RepoUpdaterError::StoreUnavailable("corrupt updater channel notices".into()))?;
    let notices: PersistedChannelNotices = serde_json::from_value(value).map_err(|_| {
        RepoUpdaterError::StoreUnavailable("invalid updater channel notices schema".into())
    })?;
    if notices.schema_version != UPDATER_STATE_SCHEMA_VERSION {
        return Err(RepoUpdaterError::StoreUnavailable(
            "unsupported updater channel notices schema_version".into(),
        ));
    }
    Ok(notices)
}

fn write_channel_notices_at(
    state_dir: &Path,
    notices: &PersistedChannelNotices,
) -> Result<(), RepoUpdaterError> {
    ensure_dir_no_reparse(state_dir)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    let bytes = serde_json::to_vec_pretty(notices)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    atomic(
        &state_dir.join(UPDATER_CHANNEL_NOTICES_FILE_NAME),
        &bytes,
        None,
    )
    .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))
}

fn effective_rollback_sha(state: &PersistedUpdaterState) -> Option<String> {
    state
        .rollback_sha
        .as_deref()
        .filter(|sha| validate_rollback_sha(sha))
        .map(ToOwned::to_owned)
}

fn read_rollback_binary_sha256(install_dir: Option<&Path>) -> Option<String> {
    let install_dir = install_dir?;
    verify_dir_no_reparse(install_dir).ok()?;
    let journal_path = install_dir.join(UPDATER_PENDING_JOURNAL_FILE_NAME);
    if !regular_exists_no_follow(&journal_path).ok()? {
        return None;
    }
    let bytes = storage_read(&journal_path, UPDATER_PENDING_JOURNAL_LIMIT_BYTES).ok()?;
    let value = parse_strict(
        &bytes,
        Limits {
            max_bytes: UPDATER_PENDING_JOURNAL_LIMIT_BYTES,
            ..Limits::default()
        },
    )
    .ok()?;
    value
        .get("original_sha256")
        .and_then(Value::as_str)
        .filter(|sha| validate_rollback_sha(sha))
        .map(ToOwned::to_owned)
}

fn delete_updater_schedules_in_store(
    store: &ScheduleStore,
) -> Result<Vec<String>, RepoUpdaterError> {
    let records = store
        .list()
        .map_err(|e| RepoUpdaterError::ScheduleCleanupFailed(e.to_string()))?;
    let mut deleted_ids = Vec::new();
    for record in records {
        if is_updater_schedule(&record) {
            store
                .delete(&record.id)
                .map_err(|e| RepoUpdaterError::ScheduleCleanupFailed(e.to_string()))?;
            deleted_ids.push(record.id);
        }
    }
    Ok(deleted_ids)
}

fn clear_updater_schedules(
    state_dir: &Path,
    schedules: Option<&ScheduleAccess>,
) -> Result<Vec<String>, RepoUpdaterError> {
    if let Some(ScheduleAccess::Ready(service)) = schedules {
        return delete_updater_schedules_in_store(service.store());
    }
    let schedules_path = state_dir.join(SCHEDULES_FILE_NAME);
    let exists = regular_exists_no_follow(&schedules_path)
        .map_err(|e| RepoUpdaterError::ScheduleCleanupFailed(e.to_string()))?;
    if !exists {
        return Ok(Vec::new());
    }
    let store = ScheduleStore::open(&schedules_path)
        .map_err(|e| RepoUpdaterError::ScheduleCleanupFailed(e.to_string()))?;
    delete_updater_schedules_in_store(&store)
}

/// Which `/v1/updater/*` endpoint is being handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdaterRoute {
    Status,
    Check,
    Remove,
    Restore,
}
