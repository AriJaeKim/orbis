use super::*;

mod process;
mod status;

pub use process::StdColabProcessRunner;
#[cfg(test)]
pub(super) use process::runner_failure_message;
use process::validate_colab_command_spec;
pub(crate) use status::read_strict_json_object;

pub(crate) fn warm_dirs(fw_dir: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    COLAB_PROFILE_SPECS
        .iter()
        .map(|spec| fw_dir.join(spec.dir_name))
}

#[derive(Clone, Copy)]
struct ColabProfileSpec {
    dir_name: &'static str,
    profile_name: &'static str,
    tier: GpuTier,
    priority: u8,
}

const COLAB_PROFILE_SPECS: [ColabProfileSpec; 11] = [
    ColabProfileSpec {
        dir_name: "qwen4-abliterated-colab-a100-warm",
        profile_name: "a100-abliterated",
        tier: GpuTier::A100,
        priority: 0,
    },
    ColabProfileSpec {
        dir_name: "qwen4-abliterated-colab-l4-warm",
        profile_name: "l4-abliterated",
        tier: GpuTier::L4,
        priority: 0,
    },
    ColabProfileSpec {
        dir_name: "qwen4-abliterated-colab-t4-warm",
        profile_name: "t4-qwen4-abliterated",
        tier: GpuTier::T4,
        priority: 0,
    },
    ColabProfileSpec {
        dir_name: "qwen4-abliterated-colab-h100-warm",
        profile_name: "h100-abliterated",
        tier: GpuTier::H100,
        priority: 0,
    },
    ColabProfileSpec {
        dir_name: "qwen4-abliterated-colab-g4-warm",
        profile_name: "g4-abliterated",
        tier: GpuTier::G4,
        priority: 0,
    },
    ColabProfileSpec {
        dir_name: "qwen4-colab-a100-warm",
        profile_name: "a100",
        tier: GpuTier::A100,
        priority: 1,
    },
    ColabProfileSpec {
        dir_name: "qwen4-colab-warm",
        profile_name: "l4",
        tier: GpuTier::L4,
        priority: 1,
    },
    ColabProfileSpec {
        dir_name: "qwen4-colab-t4-warm",
        profile_name: "t4-qwen4",
        tier: GpuTier::T4,
        priority: 1,
    },
    ColabProfileSpec {
        dir_name: "qwen4-colab-h100-warm",
        profile_name: "h100",
        tier: GpuTier::H100,
        priority: 1,
    },
    ColabProfileSpec {
        dir_name: "qwen4-colab-g4-warm",
        profile_name: "g4",
        tier: GpuTier::G4,
        priority: 1,
    },
    ColabProfileSpec {
        dir_name: "qwen-colab-t4-warm",
        profile_name: "t4",
        tier: GpuTier::T4,
        priority: 2,
    },
];

const fn abliterated_profile_for_tier(tier: GpuTier) -> &'static str {
    match tier {
        GpuTier::A100 => "a100-abliterated",
        GpuTier::L4 => "l4-abliterated",
        GpuTier::T4 => "t4-qwen4-abliterated",
        GpuTier::H100 => "h100-abliterated",
        GpuTier::G4 => "g4-abliterated",
    }
}

#[derive(Clone, Debug, Default)]
struct InFlightState {
    action: Option<ColabAction>,
    tier: Option<GpuTier>,
    last_error: Option<String>,
    unverified: bool,
}

struct InFlightGuard {
    in_flight: Arc<Mutex<InFlightState>>,
    completed: bool,
    root: PathBuf,
}

fn mark_unverified(root: &Path, state: &mut InFlightState) -> ColabError {
    state.unverified = true;
    let marker = root.join(crate::colab_clear_lock::TEARDOWN_MARKER);
    if regular_exists_no_follow(&marker)
        .and_then(|present| {
            if present {
                Ok(())
            } else {
                crate::storage::atomic(&marker, br#"{"status":"unverified"}"#, None)
            }
        })
        .is_err()
    {
        return ColabError::Unavailable("failed to persist Colab teardown lock".into());
    }
    ColabError::Unavailable("account idle unverified".into())
}

fn idle_verified(runner: &dyn ColabProcessRunner, python: &str) -> bool {
    runner
        .idle_balance(python)
        .is_some_and(|balance| balance.is_finite() && balance >= 0.0)
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if !self.completed {
            let mut state = self
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.action == Some(ColabAction::Stop) {
                mark_unverified(&self.root, &mut state);
            }
            state.action = None;
            state.tier = None;
            if state.last_error.is_none() {
                state.last_error = Some("colab runner panicked".to_owned());
            }
        }
    }
}

/// Concrete [`ColabController`] backed by local `~/.fleet-watch/qwen4-*` warm-server
/// profile directories and `toggles.json` (`provider_pacing.colab`).
pub struct LocalColabController {
    fw_dir: PathBuf,
    toggles_path: PathBuf,
    python_exe: String,
    runner: Arc<dyn ColabProcessRunner>,
    lock: Mutex<()>,
    in_flight: Arc<Mutex<InFlightState>>,
    admission_lock_path: Option<PathBuf>,
}

impl std::fmt::Debug for LocalColabController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalColabController")
            .field("fw_dir", &self.fw_dir)
            .field("toggles_path", &self.toggles_path)
            .field("python_exe", &self.python_exe)
            .finish_non_exhaustive()
    }
}

impl LocalColabController {
    /// Construct a [`LocalColabController`] with explicit directories and process runner.
    #[must_use]
    pub fn new(
        fw_dir: impl Into<PathBuf>,
        toggles_path: impl Into<PathBuf>,
        runner: Arc<dyn ColabProcessRunner>,
    ) -> Self {
        Self {
            fw_dir: fw_dir.into(),
            toggles_path: toggles_path.into(),
            python_exe: if cfg!(windows) {
                "python".to_owned()
            } else {
                "python3".to_owned()
            },
            runner,
            lock: Mutex::new(()),
            in_flight: Arc::new(Mutex::new(InFlightState::default())),
            admission_lock_path: crate::colab_clear_lock::default_admission_lock_path(),
        }
    }

    /// Override the shared Colab admission lock path cleared by `POST /v1/colab/clear-lock`.
    #[must_use]
    pub fn with_admission_lock_path(mut self, path: Option<PathBuf>) -> Self {
        self.admission_lock_path = path;
        self
    }

    /// Construct a controller using `<fw_dir>/daemon/toggles.json` and the default
    /// [`StdColabProcessRunner`].
    #[must_use]
    pub fn with_fw_dir(fw_dir: impl Into<PathBuf>) -> Self {
        let fw_dir = fw_dir.into();
        let toggles_path =
            ToggleStore::new(fw_dir.join(fw_core::skill_dir::DAEMON_STATE_SUBDIR)).path();
        Self::new(fw_dir, toggles_path, Arc::new(StdColabProcessRunner))
    }

    /// Construct a controller rooted at `~/.fleet-watch`, returning `None` if no home
    /// directory environment variable is set.
    #[must_use]
    pub fn from_home() -> Option<Self> {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .or_else(|| std::env::var_os("HOME"))?;
        Some(Self::new(
            PathBuf::from(home).join(".fleet-watch"),
            ToggleStore::new(fw_core::skill_dir::default_daemon_state_dir()?).path(),
            Arc::new(StdColabProcessRunner),
        ))
    }

    /// Override the allowlisted Python executable name or path passed to [`ColabProcessRunner`].
    #[must_use]
    pub fn with_python_exe(mut self, exe: impl Into<String>) -> Self {
        self.python_exe = exe.into();
        self
    }

    #[must_use]
    pub fn fw_dir(&self) -> &Path {
        &self.fw_dir
    }

    #[must_use]
    pub fn toggles_path(&self) -> &Path {
        &self.toggles_path
    }

    fn toggle_store(&self) -> Result<ToggleStore, ColabError> {
        let invalid = || ColabError::Unavailable("invalid toggles path".into());
        let dir = self
            .toggles_path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .ok_or_else(invalid)?;
        let store = ToggleStore::new(dir);
        if store.path() != self.toggles_path {
            return Err(invalid());
        }
        Ok(store)
    }

    fn build_command_spec(
        &self,
        action: ColabAction,
        tier: GpuTier,
        profile: &'static str,
    ) -> Result<ColabCommandSpec, ColabError> {
        verify_dir_no_reparse(&self.fw_dir)
            .map_err(|_| ColabError::Unavailable("fleet-watch directory unavailable".into()))?;
        let script_path = self.fw_dir.join(COLAB_WARM_SCRIPT_REL);
        verify_parent_no_reparse(&script_path)
            .map_err(|_| ColabError::Unavailable("colab tools directory redirected".into()))?;
        let script_str = script_path
            .to_str()
            .ok_or_else(|| ColabError::Internal("non-UTF8 colab script path".into()))?
            .to_owned();
        let spec = ColabCommandSpec {
            program: self.python_exe.clone(),
            args: vec![
                "-I".to_owned(),
                "-X".to_owned(),
                "utf8".to_owned(),
                script_str,
                action.as_str().to_owned(),
                "--profile".to_owned(),
                profile.to_owned(),
            ],
            action,
            profile,
            tier,
        };
        validate_colab_command_spec(&spec)?;
        Ok(spec)
    }

    fn stop_target(&self, target: Option<(&str, &str)>) -> Result<ColabStatus, ColabError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (current, spec, managed) = {
            let (current, _) = self.scan_status_unlocked();
            let fleet = current.fleet.as_ref().ok_or(ColabError::CuBudgetUnknown)?;
            let (tier, profile, managed) = if let Some((id, lease)) = target {
                let r = fleet.target(id, lease)?;
                let profile = abliterated_profile_for_tier(r.tier);
                if profile != id {
                    return Err(ColabError::Conflict("not a managed runtime".into()));
                }
                (
                    r.tier,
                    profile,
                    Some((fleet.max_concurrent_runtimes, Some(lease.to_string()))),
                )
            } else {
                let tier = current.gpu_tier.unwrap_or(GpuTier::L4);
                if tier == GpuTier::T4
                    || fleet.runtimes.iter().any(|r| {
                        r.active()
                            && (r.pinned
                                || r.lease_id.is_some()
                                || r.runtime_id != abliterated_profile_for_tier(tier))
                    })
                {
                    return Err(ColabError::Conflict(
                        "pinned or ambiguous runtime; select a worker lease".into(),
                    ));
                }
                (tier, abliterated_profile_for_tier(tier), None)
            };
            let spec = self.build_command_spec(ColabAction::Stop, tier, profile)?;
            (current, spec, managed)
        };

        {
            let mut inflight = self
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match inflight.action {
                Some(ColabAction::Stop) if target.is_some() => {
                    return Err(ColabError::Conflict("stop in progress".into()));
                }
                Some(ColabAction::Stop) => {
                    let mut updated = current;
                    updated.status = ColabRuntimeState::Stopping;
                    updated.last_error = inflight.last_error.clone();
                    return Ok(updated);
                }
                Some(ColabAction::Start) => {
                    return Err(ColabError::Conflict(
                        "colab start already in progress".into(),
                    ));
                }
                None => {
                    inflight.action = Some(ColabAction::Stop);
                    inflight.tier = current.gpu_tier;
                    inflight.last_error = None;
                }
            }
        }

        self.spawn_runner_async(spec, None, None, managed)?;

        let mut updated = current;
        updated.status = ColabRuntimeState::Stopping;
        updated.last_error = None;
        Ok(updated)
    }

    fn spawn_runner_async(
        &self,
        spec: ColabCommandSpec,
        expected_daily_cap: Option<f64>,
        runtime_override: Option<f64>,
        managed: Option<(u8, Option<String>)>,
    ) -> Result<(), ColabError> {
        let root = self.fw_dir.clone();
        let runner = Arc::clone(&self.runner);
        let in_flight = Arc::clone(&self.in_flight);
        if let Err(e) = thread::Builder::new()
            .name("colab-ctrl".into())
            .spawn(move || {
                let mut guard = InFlightGuard {
                    in_flight: Arc::clone(&in_flight),
                    completed: false,
                    root,
                };
                let account_stop = spec.action == ColabAction::Stop && managed.is_none();
                let outcome = match managed {
                    Some((limit, label)) => runner.run_multi(
                        &spec,
                        expected_daily_cap.unwrap_or_default(),
                        limit,
                        runtime_override.unwrap_or_else(|| spec.tier.runtime_cap()),
                        label.as_deref(),
                    ),
                    None => runner.run_with_daily_cap(&spec, expected_daily_cap),
                };
                // Pool stops prove the exact survivor set inside the locked adapter.
                // A legacy account stop needs a fresh, independent idle probe.
                let unverified = spec.action == ColabAction::Stop
                    && (outcome.is_err()
                        || (account_stop && !idle_verified(runner.as_ref(), &spec.program)));
                let mut state = in_flight
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.action = None;
                state.tier = None;
                let outcome = if unverified {
                    let lock_error = mark_unverified(&guard.root, &mut state);
                    Err(outcome.err().unwrap_or(lock_error))
                } else {
                    outcome
                };
                match outcome {
                    Ok(_output) => {
                        state.last_error = None;
                    }
                    Err(err) => {
                        state.last_error = Some(summarize_colab_error(&err));
                    }
                }
                guard.completed = true;
            })
        {
            let mut state = self
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.action = None;
            state.tier = None;
            let msg = format!("failed to spawn colab worker thread: {e}");
            state.last_error = Some(msg.clone());
            return Err(ColabError::Internal(msg));
        }
        Ok(())
    }

    fn teardown_locked(&self) -> bool {
        self.in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unverified
            || regular_exists_no_follow(&self.fw_dir.join(crate::colab_clear_lock::TEARDOWN_MARKER))
                .unwrap_or(true)
    }

    fn check_local_budget(
        &self,
        status: &ColabStatus,
        first_start_cap: impl FnOnce() -> Option<f64>,
    ) -> Result<(), ColabError> {
        if self.teardown_locked() {
            return Err(ColabError::Conflict(
                "Colab teardown unverified; clear lock after confirming idle".into(),
            ));
        }
        let balance = self
            .toggles_path
            .parent()
            .and_then(crate::colab_keepwarm::read_colab_balance_for_dir);
        if balance == Some(0.0) {
            return Err(ColabError::CuBalanceExhausted);
        }
        let result = check_cu_cap(status);
        if matches!(result, Err(ColabError::CuBudgetUnknown))
            && balance.is_some_and(|cu| cu > 0.0)
            && status.status == ColabRuntimeState::Unknown
            && status.settled_cu.is_none()
            && status.daily_settled_cu.is_none()
            && let Some(cap) = first_start_cap()
            && status.cap_cu == Some(cap)
            && status.daily_cu_cap == Some(cap)
            && self.runner.first_start_cap(&self.fw_dir) == Some(cap)
        {
            return Ok(());
        }
        result
    }

    #[cfg(test)]
    pub(super) fn is_in_flight(&self) -> bool {
        self.in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .action
            .is_some()
    }
}

impl ColabController for LocalColabController {
    fn state_dir(&self) -> Option<&Path> {
        self.toggles_path.parent()
    }

    fn status(&self) -> Result<ColabStatus, ColabError> {
        let mut st = {
            let _guard = self
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.scan_status_unlocked().0
        };
        let inflight = self
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        match inflight.action {
            Some(ColabAction::Start) => {
                st.last_error = None;
                if st
                    .fleet
                    .as_ref()
                    .is_some_and(|f| f.max_concurrent_runtimes > 1)
                    || matches!(
                        st.status,
                        ColabRuntimeState::Stopped | ColabRuntimeState::Unknown
                    )
                {
                    st.status = ColabRuntimeState::Starting;
                }
                if let Some(tier) = inflight.tier {
                    st.gpu_tier = Some(tier);
                }
            }
            // Teardown is unverified until the stop runner exits: never report `Stopped` early.
            Some(ColabAction::Stop) => st.status = ColabRuntimeState::Stopping,
            None => {}
        }
        st.last_error = inflight.last_error.or(st.last_error);
        Ok(st)
    }

    fn check_start_budget(&self, status: &ColabStatus) -> Result<(), ColabError> {
        self.check_local_budget(status, || {
            let _guard = self
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.scan_status_unlocked().1
        })
    }

    fn start(&self, req: &ColabStartRequest) -> Result<ColabStatus, ColabError> {
        if let Some(project) = req.project.as_deref()
            && !validate_project_name(project)
        {
            return Err(ColabError::InvalidRequest("invalid_project".into()));
        }
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.state_dir().is_none_or(crate::estop::active) {
            return Err(ColabError::Unavailable(crate::estop::BLOCKED.into()));
        }
        let (current, tier, spec, daily_cap, limit) = {
            let (current, first_start_cap) = self.scan_status_unlocked();
            self.check_local_budget(&current, || first_start_cap)?;
            let daily_cap = current
                .daily_cu_cap
                .filter(|cap| validate_local_daily_cu_cap(*cap))
                .ok_or(ColabError::CuBudgetUnknown)?;
            let tier = req.tier.or(current.gpu_tier).unwrap_or(GpuTier::L4);
            let profile = abliterated_profile_for_tier(tier);
            let fleet = current.fleet.as_ref().ok_or(ColabError::CuBudgetUnknown)?;
            fleet.admit(profile, &current)?;
            let limit = fleet.max_concurrent_runtimes;
            let spec = self.build_command_spec(ColabAction::Start, tier, profile)?;
            (current, tier, spec, daily_cap, limit)
        };

        {
            let mut inflight = self
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match inflight.action {
                Some(ColabAction::Start) => {
                    if limit > 1 && inflight.tier != Some(tier) {
                        return Err(ColabError::Conflict("another runtime is starting".into()));
                    }
                    let mut updated = current;
                    if matches!(
                        updated.status,
                        ColabRuntimeState::Stopped | ColabRuntimeState::Unknown
                    ) {
                        updated.status = ColabRuntimeState::Starting;
                    }
                    if let Some(active_tier) = inflight.tier {
                        updated.gpu_tier = Some(active_tier);
                    } else if updated.gpu_tier.is_none() {
                        updated.gpu_tier = Some(tier);
                    }
                    updated.last_error = inflight.last_error.clone();
                    return Ok(updated);
                }
                Some(ColabAction::Stop) => {
                    return Err(ColabError::Conflict(
                        "colab stop already in progress".into(),
                    ));
                }
                None => {
                    crate::colab_clear_lock::prepare_cleared_receipts(&self.fw_dir)?;
                    inflight.action = Some(ColabAction::Start);
                    inflight.tier = Some(tier);
                    inflight.last_error = None;
                }
            }
        }

        self.spawn_runner_async(
            spec,
            Some(daily_cap),
            current.per_runtime_cu_cap,
            Some((limit, req.project.clone())),
        )?;

        let mut updated = current;
        if limit > 1
            || matches!(
                updated.status,
                ColabRuntimeState::Stopped | ColabRuntimeState::Unknown
            )
        {
            updated.status = ColabRuntimeState::Starting;
        }
        if updated.gpu_tier.is_none() || req.tier.is_some() {
            updated.gpu_tier = Some(tier);
        }
        updated.last_error = None;
        Ok(updated)
    }

    fn verify_idle(&self) -> Result<(), ColabError> {
        let _guard = self
            .lock
            .try_lock()
            .map_err(|_| ColabError::Conflict("controller busy".into()))?;
        let state = self
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.action.is_some() {
            return Err(ColabError::Conflict("transition pending".into()));
        }
        // pool.py check-sessions returns a balance only after proving both zeros.
        if idle_verified(self.runner.as_ref(), &self.python_exe) {
            Ok(())
        } else {
            drop(state);
            if self.scan_status_unlocked().0.fleet.is_some_and(|fleet| {
                fleet.runtimes.iter().any(|r| {
                    r.status == ColabRuntimeState::Running
                        && r.lease_id.as_deref().is_some_and(|id| !id.is_empty())
                })
            }) {
                return Err(ColabError::Conflict("account not idle".into()));
            }
            Err(ColabError::Unavailable("account idle unverified".into()))
        }
    }

    fn stop(&self) -> Result<ColabStatus, ColabError> {
        self.stop_target(None)
    }

    fn stop_runtime(&self, id: &str, lease: &str) -> Result<ColabStatus, ColabError> {
        self.stop_target(Some((id, lease)))
    }

    fn clear_lock(&self, _req: &ColabClearLockRequest) -> Result<ColabStatus, ColabError> {
        {
            let _guard = self
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut inflight = self
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if inflight.action.is_some() {
                return Err(ColabError::Conflict(
                    "a colab start/stop runner is still running; wait for it to finish".into(),
                ));
            }
            if inflight.unverified {
                // Retry a failed marker write before recovery so clear always probes.
                mark_unverified(&self.fw_dir, &mut inflight);
                if !regular_exists_no_follow(
                    &self.fw_dir.join(crate::colab_clear_lock::TEARDOWN_MARKER),
                )
                .unwrap_or(false)
                {
                    return Err(ColabError::Unavailable(
                        "Colab teardown lock unavailable".into(),
                    ));
                }
            }
            crate::colab_clear_lock::clear_stale_locks(
                self.admission_lock_path.as_deref(),
                &self.fw_dir,
                self.toggles_path.parent(),
                &crate::launcher_watch::is_process_alive,
                &|| self.runner.idle_balance(&self.python_exe),
            )?;
            inflight.last_error = None;
            inflight.unverified = false;
        }
        self.status()
    }

    fn update_settings(&self, req: &ColabSettingsRequest) -> Result<ColabStatus, ColabError> {
        if let Err(code) = validate_settings_request(req) {
            return Err(ColabError::InvalidRequest(code.into()));
        }
        if let Some(cap) = req.daily_cu_cap
            && !validate_local_daily_cu_cap(cap)
        {
            return Err(ColabError::InvalidRequest("invalid_daily_cu_cap".into()));
        }

        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pacing = ProviderPacingPatch {
            max_concurrent_runtimes: req.max_concurrent_runtimes,
            always_active: req.always_active,
            daily_cu_cap: req.daily_cu_cap.map(Some),
            per_runtime_cu_cap: req.per_runtime_cu_cap,
            ..Default::default()
        };
        let patch = TogglePatch {
            provider_pacing: Some([("colab".into(), Some(pacing))].into()),
            ..Default::default()
        };
        self.toggle_store()?
            .apply_patch(&patch, chrono::Utc::now().timestamp_millis())
            .map_err(|_| ColabError::Unavailable("failed to persist toggles.json".into()))?;
        drop(_guard);

        self.status()
    }
}
