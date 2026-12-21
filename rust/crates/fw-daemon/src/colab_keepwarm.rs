//! Native 24/7 Colab Keep-Warm supervisor loop for `fw-daemon`.
//!
//! Pure-std + existing workspace crates (`serde_json`, `fw-core`),
//! with `#![forbid(unsafe_code)]` and zero new dependencies.
//!
//! Fail-closed guarantees:
//! - Disabled by default (`daemon_colab_keepwarm.enabled: false`).
//! - Never starts a runtime unless `status.always_active` is `true`.
//! - Unknown or below-floor balance (`balance_cu: None` or `< min_balance_cu`) holds;
//!   unknown values are never coerced to `0.0`.
//! - Unknown or exceeded CU caps (`check_cu_cap` or `daily_cu_cap`) hold.
//! - Consecutive start failures apply bounded exponential backoff so the loop never spins.

#![forbid(unsafe_code)]

use crate::colab_routes::{
    ColabController, ColabError, ColabRuntimeState, ColabStartRequest, ColabStatus, GpuTier,
    MAX_COLAB_STATE_FILE_BYTES, check_cu_cap, validate_daily_cu_cap,
};
use crate::storage::{
    invalid, read as storage_read, regular_exists_no_follow, verify_dir_no_reparse,
    verify_parent_no_reparse,
};
use fw_core::json::{Limits, parse_strict};
use serde_json::Value;
use std::{
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

/// Key in `<skill_dir>/config.json` configuring the Colab Keep-Warm supervisor.
pub const COLAB_KEEPWARM_CONFIG_KEY: &str = "daemon_colab_keepwarm";
/// Default supervisor tick interval in seconds.
pub const DEFAULT_KEEPWARM_TICK_INTERVAL_S: u64 = 60;
/// Minimum allowed supervisor tick interval in seconds.
pub const MIN_KEEPWARM_TICK_INTERVAL_S: u64 = 30;
/// Maximum allowed supervisor tick interval in seconds (24 hours).
pub const MAX_KEEPWARM_TICK_INTERVAL_S: u64 = 86_400;
/// Default minimum verified Colab balance (CU) required before auto-starting.
pub const DEFAULT_MIN_BALANCE_CU: f64 = 25.0;
/// Maximum backoff delay applied after consecutive start/status failures (15 minutes).
pub const DEFAULT_MAX_BACKOFF_SECS: u64 = 900;
/// Optional balance snapshot file name checked in `daemon_dir` or `skill_dir`.
pub const COLAB_BALANCE_FILE_NAME: &str = "colab_balance.json";
const KEEPWARM_THREAD_NAME: &str = "fw-colab-keepwarm";

/// Default GPU tier preference list (`[L4, T4]`).
pub const DEFAULT_PREFERRED_TIERS: [GpuTier; 2] = [GpuTier::L4, GpuTier::T4];

/// Callback returning the latest verified Colab balance in CUs (`None` when unknown).
pub type BalanceReader = Arc<dyn Fn() -> Option<f64> + Send + Sync>;

/// Opt-in configuration for [`ColabKeepWarmWorker`] (`daemon_colab_keepwarm` in `config.json`).
#[derive(Clone, Debug, PartialEq)]
pub struct ColabKeepWarmConfig {
    pub enabled: bool,
    pub tick_interval_s: u64,
    pub preferred_tiers: Vec<GpuTier>,
    pub min_balance_cu: f64,
}

impl Default for ColabKeepWarmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            tick_interval_s: DEFAULT_KEEPWARM_TICK_INTERVAL_S,
            preferred_tiers: DEFAULT_PREFERRED_TIERS.to_vec(),
            min_balance_cu: DEFAULT_MIN_BALANCE_CU,
        }
    }
}

impl ColabKeepWarmConfig {
    /// Effective tick interval as a [`Duration`], clamped to at least [`MIN_KEEPWARM_TICK_INTERVAL_S`].
    #[must_use]
    pub fn tick_interval(&self) -> Duration {
        Duration::from_secs(self.tick_interval_s.max(MIN_KEEPWARM_TICK_INTERVAL_S))
    }

    /// Parse `daemon_colab_keepwarm` from `<skill_dir>/config.json`.
    ///
    /// Off by default (`enabled` must be JSON `true`). When enabled, invalid bounds,
    /// empty/unknown tiers, or invalid `min_balance_cu` fail closed.
    pub fn from_config(config: &Value) -> io::Result<Self> {
        let section = &config[COLAB_KEEPWARM_CONFIG_KEY];
        if section["enabled"] != Value::Bool(true) {
            return Ok(Self::default());
        }

        let tick_interval_s = match &section["tick_interval_s"] {
            Value::Null => DEFAULT_KEEPWARM_TICK_INTERVAL_S,
            v => v
                .as_u64()
                .filter(|s| {
                    (MIN_KEEPWARM_TICK_INTERVAL_S..=MAX_KEEPWARM_TICK_INTERVAL_S).contains(s)
                })
                .ok_or_else(|| {
                    invalid(format!(
                        "{COLAB_KEEPWARM_CONFIG_KEY}.tick_interval_s must be an integer in \
                         {MIN_KEEPWARM_TICK_INTERVAL_S}..={MAX_KEEPWARM_TICK_INTERVAL_S}"
                    ))
                })?,
        };

        let preferred_tiers = match &section["preferred_tiers"] {
            Value::Null => DEFAULT_PREFERRED_TIERS.to_vec(),
            Value::Array(items) => {
                if items.is_empty() {
                    return Err(invalid(format!(
                        "{COLAB_KEEPWARM_CONFIG_KEY}.preferred_tiers must not be empty"
                    )));
                }
                let mut tiers = Vec::with_capacity(items.len());
                for item in items {
                    let raw = item.as_str().ok_or_else(|| {
                        invalid(format!(
                            "{COLAB_KEEPWARM_CONFIG_KEY}.preferred_tiers entries must be GPU tier strings"
                        ))
                    })?;
                    let tier = parse_gpu_tier_str(raw).ok_or_else(|| {
                        invalid(format!(
                            "{COLAB_KEEPWARM_CONFIG_KEY}.preferred_tiers contains unknown tier '{raw}'"
                        ))
                    })?;
                    if !tiers.contains(&tier) {
                        tiers.push(tier);
                    }
                }
                tiers
            }
            _ => {
                return Err(invalid(format!(
                    "{COLAB_KEEPWARM_CONFIG_KEY}.preferred_tiers must be an array of GPU tier strings"
                )));
            }
        };

        let min_balance_cu = match &section["min_balance_cu"] {
            Value::Null => DEFAULT_MIN_BALANCE_CU,
            v => v
                .as_f64()
                .filter(|b| b.is_finite() && *b >= 0.0)
                .ok_or_else(|| {
                    invalid(format!(
                        "{COLAB_KEEPWARM_CONFIG_KEY}.min_balance_cu must be a finite number >= 0"
                    ))
                })?,
        };

        Ok(Self {
            enabled: true,
            tick_interval_s,
            preferred_tiers,
            min_balance_cu,
        })
    }
}

fn parse_gpu_tier_str(raw: &str) -> Option<GpuTier> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "t4" => Some(GpuTier::T4),
        "l4" => Some(GpuTier::L4),
        "a100" => Some(GpuTier::A100),
        "g4" => Some(GpuTier::G4),
        "h100" => Some(GpuTier::H100),
        _ => None,
    }
}

/// Decision produced by [`evaluate_keepwarm`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeepWarmDecision {
    Idle(&'static str),
    Healthy,
    WaitStarting,
    Hold(&'static str),
    StartTier(GpuTier),
}

/// Pure fail-closed keep-warm decision evaluation.
///
/// Order of checks:
/// 1. `!status.always_active` -> `Idle("always_active_off")`
/// 2. `Running` -> `Healthy`
/// 3. `Starting` -> `WaitStarting`
/// 4. `balance_cu` is `None`, non-finite, negative, or `< min_balance_cu` -> `Hold("balance_below_floor_or_unknown")`
/// 5. `check_cu_cap(status)` fails or `daily_cu_cap` is exceeded/invalid -> `Hold("cu_cap_reached_or_unknown")`
/// 6. Otherwise -> `StartTier(preferred_tiers[0])` (falling back to [`GpuTier::L4`] if empty).
#[must_use]
pub fn evaluate_keepwarm(
    status: &ColabStatus,
    balance_cu: Option<f64>,
    preferred_tiers: &[GpuTier],
    min_balance_cu: f64,
) -> KeepWarmDecision {
    if !status.always_active {
        return KeepWarmDecision::Idle("always_active_off");
    }

    match status.status {
        ColabRuntimeState::Running if status.fleet.as_ref().is_some_and(|f| {
            f.max_concurrent_runtimes > 1
                && f.runtimes.iter().filter(|r| r.active()).count() < usize::from(f.max_concurrent_runtimes)
                && f.has_headroom(status)
                && preferred_tiers.first().is_some_and(|tier| {
                !f.runtimes.iter().any(|r| r.tier == *tier && r.active())
            })
        }) => {}
        ColabRuntimeState::Running => return KeepWarmDecision::Healthy,
        // A stop in flight is also a wait: never start over unverified teardown.
        ColabRuntimeState::Starting | ColabRuntimeState::Stopping => {
            return KeepWarmDecision::WaitStarting;
        }
        ColabRuntimeState::Stopped | ColabRuntimeState::Unknown => {}
    }

    if !min_balance_cu.is_finite() || min_balance_cu < 0.0 {
        return KeepWarmDecision::Hold("balance_below_floor_or_unknown");
    }
    let Some(balance) = balance_cu.filter(|b| b.is_finite() && *b >= 0.0) else {
        return KeepWarmDecision::Hold("balance_below_floor_or_unknown");
    };
    if balance < min_balance_cu {
        return KeepWarmDecision::Hold("balance_below_floor_or_unknown");
    }

    if check_cu_cap(status).is_err() {
        return KeepWarmDecision::Hold("cu_cap_reached_or_unknown");
    }
    if let Some(daily_cap) = status.daily_cu_cap {
        if !validate_daily_cu_cap(daily_cap) {
            return KeepWarmDecision::Hold("cu_cap_reached_or_unknown");
        }
        let Some(daily_settled) = status
            .daily_settled_cu
            .filter(|daily| daily.is_finite() && *daily >= 0.0)
        else {
            return KeepWarmDecision::Hold("cu_cap_reached_or_unknown");
        };
        if daily_settled >= daily_cap {
            return KeepWarmDecision::Hold("cu_cap_reached_or_unknown");
        }
    }

    let tier = preferred_tiers.first().copied().unwrap_or(GpuTier::L4);
    KeepWarmDecision::StartTier(tier)
}

/// Compute bounded exponential backoff delay on consecutive failures.
#[must_use]
pub fn compute_backoff(
    base: Duration,
    consecutive_failures: u32,
    max_backoff: Duration,
) -> Duration {
    let effective_max = max_backoff.max(base);
    if consecutive_failures == 0 {
        return base;
    }
    let shift = consecutive_failures.min(10);
    let factor = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
    base.saturating_mul(factor).min(effective_max)
}

/// Read an optional verified Colab CU balance from `colab_balance.json` without
/// following symlinks or Windows reparse points. Returns `None` on missing,
/// redirected, corrupt, or non-finite values (never coerces unknown to `0.0`).
#[must_use]
pub fn read_colab_balance_for_dir(daemon_dir: &Path) -> Option<f64> {
    let local = daemon_dir.join(COLAB_BALANCE_FILE_NAME);
    match std::fs::symlink_metadata(&local) {
        Ok(_) => return read_colab_balance_file(&local),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    let skill_dir = daemon_dir.parent().filter(|p| !p.as_os_str().is_empty())?;
    read_colab_balance_file(&skill_dir.join(COLAB_BALANCE_FILE_NAME))
}

fn read_colab_balance_file(path: &Path) -> Option<f64> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty())?;
    verify_dir_no_reparse(parent).ok()?;
    verify_parent_no_reparse(path).ok()?;
    if !regular_exists_no_follow(path).ok()? {
        return None;
    }
    let bytes = storage_read(path, MAX_COLAB_STATE_FILE_BYTES).ok()?;
    let val = parse_strict(
        &bytes,
        Limits {
            max_bytes: MAX_COLAB_STATE_FILE_BYTES,
            ..Limits::default()
        },
    )
    .ok()?;
    let obj = val.as_object()?;
    ["balance_cu", "verified_provider_balance_cu"]
        .into_iter()
        .find_map(|key| {
            obj.get(key)
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)
        })
}

/// Observable worker telemetry snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeepWarmSnapshot {
    pub ticks: u64,
    pub consecutive_failures: u32,
    pub last_decision: Option<KeepWarmDecision>,
    pub last_started_tier: Option<GpuTier>,
    pub last_error: Option<String>,
    pub last_delay: Duration,
}

/// Background keep-warm supervisor worker. Stops and joins cleanly on [`shutdown`](Self::shutdown) or drop.
pub struct ColabKeepWarmWorker {
    stop: Arc<(Mutex<bool>, Condvar)>,
    state: Arc<Mutex<KeepWarmSnapshot>>,
    handle: Option<thread::JoinHandle<()>>,
}

struct WorkerRuntime {
    daemon_dir: Option<PathBuf>,
    controller: Arc<dyn ColabController>,
    balance_reader: BalanceReader,
    preferred_tiers: Vec<GpuTier>,
    min_balance_cu: f64,
    tick_interval: Duration,
    max_backoff: Duration,
    consecutive_failures: u32,
    fallback_index: usize,
    last_start_unavailable: bool,
}

impl WorkerRuntime {
    fn step(&mut self) -> KeepWarmSnapshot {
        let mut snap = KeepWarmSnapshot {
            ticks: 1,
            ..KeepWarmSnapshot::default()
        };

        let status = match self.controller.status() {
            Ok(status) => status,
            Err(err) => {
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                let delay = compute_backoff(
                    self.tick_interval,
                    self.consecutive_failures,
                    self.max_backoff,
                );
                snap.consecutive_failures = self.consecutive_failures;
                snap.last_error = Some(format!("{err:?}"));
                snap.last_delay = delay;
                return snap;
            }
        };

        let balance_cu = (self.balance_reader)();
        let decision = evaluate_keepwarm(
            &status,
            balance_cu,
            &self.preferred_tiers,
            self.min_balance_cu,
        );
        snap.last_decision = Some(decision);

        match decision {
            KeepWarmDecision::StartTier(primary_tier) => {
                let tier = if self.last_start_unavailable && !self.preferred_tiers.is_empty() {
                    self.preferred_tiers[self.fallback_index % self.preferred_tiers.len()]
                } else {
                    primary_tier
                };
                let req = ColabStartRequest {
                    tier: Some(tier),
                    project: None,
                };
                if self.daemon_dir.as_deref().or_else(|| self.controller.state_dir())
                    .is_some_and(crate::estop::active)
                {
                    snap.last_decision = Some(KeepWarmDecision::Hold(crate::estop::BLOCKED));
                    snap.last_delay = self.tick_interval;
                    snap.consecutive_failures = self.consecutive_failures;
                    return snap;
                }
                match self.controller.start(&req) {
                    Ok(_) => {
                        self.consecutive_failures = 0;
                        self.fallback_index = 0;
                        self.last_start_unavailable = false;
                        snap.last_started_tier = Some(tier);
                        snap.last_delay = self.tick_interval;
                    }
                    Err(err) => {
                        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                        if matches!(err, ColabError::Unavailable(_))
                            && !self.preferred_tiers.is_empty()
                        {
                            self.fallback_index = self.fallback_index.wrapping_add(1);
                            self.last_start_unavailable = true;
                        } else {
                            self.last_start_unavailable = false;
                            self.fallback_index = 0;
                        }
                        let delay = compute_backoff(
                            self.tick_interval,
                            self.consecutive_failures,
                            self.max_backoff,
                        );
                        snap.consecutive_failures = self.consecutive_failures;
                        snap.last_error = Some(format!("{err:?}"));
                        snap.last_delay = delay;
                    }
                }
            }
            KeepWarmDecision::Idle(_)
            | KeepWarmDecision::Healthy
            | KeepWarmDecision::WaitStarting
            | KeepWarmDecision::Hold(_) => {
                self.consecutive_failures = 0;
                self.fallback_index = 0;
                self.last_start_unavailable = false;
                snap.last_delay = self.tick_interval;
            }
        }

        snap
    }
}

impl ColabKeepWarmWorker {
    /// Spawn a keep-warm worker wired to `controller` and reading verified Colab balance
    /// from `<daemon_dir>/colab_balance.json` (or `<skill_dir>/colab_balance.json`).
    pub fn spawn_for_dir(
        controller: Arc<dyn ColabController>,
        config: ColabKeepWarmConfig,
        daemon_dir: PathBuf,
    ) -> io::Result<Self> {
        let balance_dir = daemon_dir.clone();
        let reader: BalanceReader = Arc::new(move || read_colab_balance_for_dir(&balance_dir));
        Self::spawn_configured(controller, config, reader, Some(daemon_dir))
    }

    /// Spawn a keep-warm worker with an explicit [`BalanceReader`].
    pub fn spawn_with_balance_reader(
        controller: Arc<dyn ColabController>,
        config: ColabKeepWarmConfig,
        balance_reader: BalanceReader,
    ) -> io::Result<Self> {
        Self::spawn_configured(controller, config, balance_reader, None)
    }

    fn spawn_configured(
        controller: Arc<dyn ColabController>,
        config: ColabKeepWarmConfig,
        balance_reader: BalanceReader,
        daemon_dir: Option<PathBuf>,
    ) -> io::Result<Self> {
        let tick_interval = config.tick_interval();
        let max_backoff = Duration::from_secs(DEFAULT_MAX_BACKOFF_SECS).max(tick_interval);
        Self::spawn_inner(
            controller,
            config.preferred_tiers,
            config.min_balance_cu,
            tick_interval,
            max_backoff,
            balance_reader,
            daemon_dir,
        )
    }

    fn spawn_inner(
        controller: Arc<dyn ColabController>,
        preferred_tiers: Vec<GpuTier>,
        min_balance_cu: f64,
        tick_interval: Duration,
        max_backoff: Duration,
        balance_reader: BalanceReader,
        daemon_dir: Option<PathBuf>,
    ) -> io::Result<Self> {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let state = Arc::new(Mutex::new(KeepWarmSnapshot::default()));
        let worker_stop = Arc::clone(&stop);
        let worker_state = Arc::clone(&state);

        let handle = thread::Builder::new()
            .name(KEEPWARM_THREAD_NAME.into())
            .spawn(move || {
                let mut runtime = WorkerRuntime {
                    daemon_dir,
                    controller,
                    balance_reader,
                    preferred_tiers,
                    min_balance_cu,
                    tick_interval,
                    max_backoff,
                    consecutive_failures: 0,
                    fallback_index: 0,
                    last_start_unavailable: false,
                };

                while !is_stopped(&worker_stop) {
                    let step_snap = match catch_unwind(AssertUnwindSafe(|| runtime.step())) {
                        Ok(s) => s,
                        Err(_) => {
                            runtime.consecutive_failures =
                                runtime.consecutive_failures.saturating_add(1);
                            let delay = compute_backoff(
                                runtime.tick_interval,
                                runtime.consecutive_failures,
                                runtime.max_backoff,
                            );
                            eprintln!("fw-daemon: colab keep-warm tick panicked");
                            KeepWarmSnapshot {
                                ticks: 1,
                                consecutive_failures: runtime.consecutive_failures,
                                last_decision: None,
                                last_started_tier: None,
                                last_error: Some("tick_panicked".to_owned()),
                                last_delay: delay,
                            }
                        }
                    };

                    let wait_for = step_snap.last_delay;
                    {
                        let mut guard = worker_state.lock().unwrap_or_else(PoisonError::into_inner);
                        let ticks = guard.ticks.saturating_add(1);
                        *guard = KeepWarmSnapshot { ticks, ..step_snap };
                    }

                    wait_or_stop(&worker_stop, wait_for);
                }
            })?;

        Ok(Self {
            stop,
            state,
            handle: Some(handle),
        })
    }

    /// Return a snapshot of the worker's latest tick state.
    #[must_use]
    pub fn snapshot(&self) -> KeepWarmSnapshot {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Request shutdown, wake the sleeping worker thread immediately, and join it.
    pub fn shutdown(&mut self) {
        {
            let (lock, cvar) = &*self.stop;
            let mut stopped = lock.lock().unwrap_or_else(PoisonError::into_inner);
            *stopped = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ColabKeepWarmWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn is_stopped(stop: &(Mutex<bool>, Condvar)) -> bool {
    *stop.0.lock().unwrap_or_else(PoisonError::into_inner)
}

fn wait_or_stop(stop: &(Mutex<bool>, Condvar), duration: Duration) {
    let deadline = Instant::now() + duration;
    let (lock, cvar) = stop;
    let mut stopped = lock.lock().unwrap_or_else(PoisonError::into_inner);
    while !*stopped {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let (guard, result) = cvar
            .wait_timeout(stopped, remaining)
            .unwrap_or_else(PoisonError::into_inner);
        stopped = guard;
        if *stopped || result.timed_out() {
            break;
        }
    }
}

#[cfg(test)]
mod tests;
