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
        let balance_reader: BalanceReader =
            Arc::new(move || read_colab_balance_for_dir(&daemon_dir));
        Self::spawn_with_balance_reader(controller, config, balance_reader)
    }

    /// Spawn a keep-warm worker with an explicit [`BalanceReader`].
    pub fn spawn_with_balance_reader(
        controller: Arc<dyn ColabController>,
        config: ColabKeepWarmConfig,
        balance_reader: BalanceReader,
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
        )
    }

    fn spawn_inner(
        controller: Arc<dyn ColabController>,
        preferred_tiers: Vec<GpuTier>,
        min_balance_cu: f64,
        tick_interval: Duration,
        max_backoff: Duration,
        balance_reader: BalanceReader,
    ) -> io::Result<Self> {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let state = Arc::new(Mutex::new(KeepWarmSnapshot::default()));
        let worker_stop = Arc::clone(&stop);
        let worker_state = Arc::clone(&state);

        let handle = thread::Builder::new()
            .name(KEEPWARM_THREAD_NAME.into())
            .spawn(move || {
                let mut runtime = WorkerRuntime {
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
mod tests {
    use super::*;
    use crate::colab_routes::ColabSettingsRequest;
    use serde_json::json;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn status_ready_to_start() -> ColabStatus {
        ColabStatus {
            fleet: None,
            status: ColabRuntimeState::Stopped,
            gpu_tier: Some(GpuTier::L4),
            model: Some("qwen4-35b".into()),
            settled_cu: Some(10.0),
            daily_settled_cu: Some(10.0),
            cap_cu: Some(200.0),
            daily_cu_cap: Some(200.0),
            idle_timeout_s: Some(3600),
            always_active: true,
            last_error: None,
        }
    }

    #[test]
    fn config_defaults_off_and_validates_bounds() {
        for cfg in [
            json!({}),
            json!({"daemon_colab_keepwarm": null}),
            json!({"daemon_colab_keepwarm": true}),
            json!({"daemon_colab_keepwarm": {}}),
            json!({"daemon_colab_keepwarm": {"enabled": false, "tick_interval_s": 1}}),
            json!({"daemon_colab_keepwarm": {"enabled": "true"}}),
            json!({"daemon_colab_keepwarm": {"enabled": 1}}),
        ] {
            let parsed = ColabKeepWarmConfig::from_config(&cfg).unwrap();
            assert!(!parsed.enabled, "{cfg}");
            assert_eq!(parsed.preferred_tiers, vec![GpuTier::L4, GpuTier::T4]);
            assert!((parsed.min_balance_cu - 25.0).abs() < f64::EPSILON);
            assert_eq!(parsed.tick_interval_s, DEFAULT_KEEPWARM_TICK_INTERVAL_S);
        }

        let enabled = ColabKeepWarmConfig::from_config(&json!({
            "daemon_colab_keepwarm": {"enabled": true}
        }))
        .unwrap();
        assert!(enabled.enabled);
        assert_eq!(enabled.tick_interval_s, 60);
        assert_eq!(enabled.preferred_tiers, vec![GpuTier::L4, GpuTier::T4]);
        assert!((enabled.min_balance_cu - 25.0).abs() < f64::EPSILON);

        let custom = ColabKeepWarmConfig::from_config(&json!({
            "daemon_colab_keepwarm": {
                "enabled": true,
                "tick_interval_s": 30,
                "preferred_tiers": ["t4", "l4", "t4"],
                "min_balance_cu": 40.5
            }
        }))
        .unwrap();
        assert!(custom.enabled);
        assert_eq!(custom.tick_interval_s, 30);
        assert_eq!(custom.preferred_tiers, vec![GpuTier::T4, GpuTier::L4]);
        assert!((custom.min_balance_cu - 40.5).abs() < f64::EPSILON);

        for bad in [
            json!({"daemon_colab_keepwarm": {"enabled": true, "tick_interval_s": 29}}),
            json!({"daemon_colab_keepwarm": {"enabled": true, "tick_interval_s": 0}}),
            json!({"daemon_colab_keepwarm": {"enabled": true, "tick_interval_s": "30"}}),
            json!({"daemon_colab_keepwarm": {"enabled": true, "tick_interval_s": 86401}}),
            json!({"daemon_colab_keepwarm": {"enabled": true, "preferred_tiers": []}}),
            json!({"daemon_colab_keepwarm": {"enabled": true, "preferred_tiers": ["v100"]}}),
            json!({"daemon_colab_keepwarm": {"enabled": true, "preferred_tiers": "l4"}}),
            json!({"daemon_colab_keepwarm": {"enabled": true, "min_balance_cu": -1.0}}),
            json!({"daemon_colab_keepwarm": {"enabled": true, "min_balance_cu": "25"}}),
        ] {
            assert!(
                ColabKeepWarmConfig::from_config(&bad).is_err(),
                "expected invalid config for {bad}"
            );
        }
    }

    #[test]
    fn evaluate_keepwarm_idle_when_always_active_off() {
        let mut st = status_ready_to_start();
        st.always_active = false;
        assert_eq!(
            evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4, GpuTier::T4], 25.0),
            KeepWarmDecision::Idle("always_active_off")
        );

        // Even if Running, always_active=false fails closed to Idle.
        st.status = ColabRuntimeState::Running;
        assert_eq!(
            evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4, GpuTier::T4], 25.0),
            KeepWarmDecision::Idle("always_active_off")
        );
    }

    #[test]
    fn evaluate_keepwarm_healthy_and_wait_starting() {
        let mut st = status_ready_to_start();
        st.status = ColabRuntimeState::Running;
        assert_eq!(
            evaluate_keepwarm(&st, None, &[GpuTier::L4, GpuTier::T4], 25.0),
            KeepWarmDecision::Healthy
        );

        st.status = ColabRuntimeState::Starting;
        assert_eq!(
            evaluate_keepwarm(&st, None, &[GpuTier::L4, GpuTier::T4], 25.0),
            KeepWarmDecision::WaitStarting
        );
    }

    #[test]
    fn evaluate_keepwarm_holds_on_unknown_or_below_floor_balance() {
        let st = status_ready_to_start();
        // Unknown balance (None) must hold, never coerce to 0.
        assert_eq!(
            evaluate_keepwarm(&st, None, &[GpuTier::L4, GpuTier::T4], 0.0),
            KeepWarmDecision::Hold("balance_below_floor_or_unknown")
        );
        // Non-finite or negative balance must hold.
        for bad_balance in [Some(f64::NAN), Some(f64::INFINITY), Some(-5.0), Some(24.99)] {
            assert_eq!(
                evaluate_keepwarm(&st, bad_balance, &[GpuTier::L4, GpuTier::T4], 25.0),
                KeepWarmDecision::Hold("balance_below_floor_or_unknown"),
                "balance={bad_balance:?}"
            );
        }
        // Invalid min_balance_cu floor fails closed.
        assert_eq!(
            evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4], f64::NAN),
            KeepWarmDecision::Hold("balance_below_floor_or_unknown")
        );
        assert_eq!(
            evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4], -1.0),
            KeepWarmDecision::Hold("balance_below_floor_or_unknown")
        );
        // Exact floor passes.
        assert_eq!(
            evaluate_keepwarm(&st, Some(25.0), &[GpuTier::L4, GpuTier::T4], 25.0),
            KeepWarmDecision::StartTier(GpuTier::L4)
        );
    }

    #[test]
    fn evaluate_keepwarm_holds_on_cu_cap_or_unknown_cu() {
        let mut st = status_ready_to_start();
        st.daily_settled_cu = Some(200.0);
        assert_eq!(
            evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4, GpuTier::T4], 25.0),
            KeepWarmDecision::Hold("cu_cap_reached_or_unknown")
        );

        // daily_cu_cap exceeded even if cap_cu is higher.
        st.settled_cu = Some(50.0);
        st.daily_settled_cu = Some(50.0);
        st.cap_cu = Some(200.0);
        st.daily_cu_cap = Some(50.0);
        assert_eq!(
            evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4, GpuTier::T4], 25.0),
            KeepWarmDecision::Hold("cu_cap_reached_or_unknown")
        );

        // Invalid daily_cu_cap (<= 0 or NaN) fails closed.
        st.settled_cu = Some(5.0);
        st.daily_settled_cu = Some(5.0);
        st.daily_cu_cap = Some(0.0);
        assert_eq!(
            evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4, GpuTier::T4], 25.0),
            KeepWarmDecision::Hold("cu_cap_reached_or_unknown")
        );

        // Unknown settled_cu or cap_cu fails closed.
        st.daily_cu_cap = Some(200.0);
        st.settled_cu = None;
        assert_eq!(
            evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4, GpuTier::T4], 25.0),
            KeepWarmDecision::Hold("cu_cap_reached_or_unknown")
        );
        st.settled_cu = Some(5.0);
        st.cap_cu = None;
        assert_eq!(
            evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4, GpuTier::T4], 25.0),
            KeepWarmDecision::Hold("cu_cap_reached_or_unknown")
        );
    }

    #[test]
    fn evaluate_keepwarm_wakes_when_lifetime_settled_exceeds_daily_cap_with_banked_balance() {
        // Lifetime settled_cu (1709.4) > daily_cu_cap (500.0), daily_settled_cu is Some(10.0)
        // below daily cap, colab_balance.json has 2891.27 CU banked, and always_active is true
        // -> must wake Colab instead of holding.
        let mut st = ColabStatus {
            fleet: None,
            status: ColabRuntimeState::Stopped,
            gpu_tier: Some(GpuTier::L4),
            model: Some("qwen4-35b".into()),
            settled_cu: Some(1709.4),
            daily_settled_cu: Some(10.0),
            cap_cu: Some(500.0),
            daily_cu_cap: Some(500.0),
            idle_timeout_s: Some(3600),
            always_active: true,
            last_error: None,
        };
        assert_eq!(
            evaluate_keepwarm(&st, Some(2891.27), &[GpuTier::L4, GpuTier::T4], 25.0),
            KeepWarmDecision::StartTier(GpuTier::L4)
        );

        // Unknown daily_settled_cu when daily_cu_cap is Some must fail closed (Hold).
        st.daily_settled_cu = None;
        assert_eq!(
            evaluate_keepwarm(&st, Some(2891.27), &[GpuTier::L4, GpuTier::T4], 25.0),
            KeepWarmDecision::Hold("cu_cap_reached_or_unknown")
        );
    }

    #[test]
    fn evaluate_keepwarm_selects_preferred_or_fallback_tier() {
        let st = status_ready_to_start();
        assert_eq!(
            evaluate_keepwarm(&st, Some(120.0), &[GpuTier::L4, GpuTier::T4], 25.0),
            KeepWarmDecision::StartTier(GpuTier::L4)
        );
        assert_eq!(
            evaluate_keepwarm(&st, Some(120.0), &[GpuTier::T4], 25.0),
            KeepWarmDecision::StartTier(GpuTier::T4)
        );
        // Empty slice falls back safely to L4.
        assert_eq!(
            evaluate_keepwarm(&st, Some(120.0), &[], 25.0),
            KeepWarmDecision::StartTier(GpuTier::L4)
        );
    }

    #[test]
    fn compute_backoff_is_exponential_and_bounded() {
        let base = Duration::from_secs(30);
        let max = Duration::from_secs(900);
        assert_eq!(compute_backoff(base, 0, max), Duration::from_secs(30));
        assert_eq!(compute_backoff(base, 1, max), Duration::from_secs(60));
        assert_eq!(compute_backoff(base, 2, max), Duration::from_secs(120));
        assert_eq!(compute_backoff(base, 3, max), Duration::from_secs(240));
        assert_eq!(compute_backoff(base, 4, max), Duration::from_secs(480));
        assert_eq!(compute_backoff(base, 5, max), Duration::from_secs(900));
        assert_eq!(compute_backoff(base, 20, max), Duration::from_secs(900));
    }

    #[test]
    fn read_colab_balance_for_dir_is_fail_closed() {
        let root = crate::storage::tests::temp_root("fw-keepwarm-balance");
        let daemon = root.join("daemon");
        fs::create_dir_all(&daemon).unwrap();

        assert_eq!(read_colab_balance_for_dir(&daemon), None);

        fs::write(root.join(COLAB_BALANCE_FILE_NAME), br#"{"balance_cu": 42}"#).unwrap();
        assert_eq!(read_colab_balance_for_dir(&daemon), Some(42.0));

        fs::write(daemon.join(COLAB_BALANCE_FILE_NAME), b"{corrupt").unwrap();
        assert_eq!(read_colab_balance_for_dir(&daemon), None);

        fs::write(
            daemon.join(COLAB_BALANCE_FILE_NAME),
            br#"{"balance_cu": -1.0}"#,
        )
        .unwrap();
        assert_eq!(read_colab_balance_for_dir(&daemon), None);

        fs::write(
            daemon.join(COLAB_BALANCE_FILE_NAME),
            br#"{"balance_cu": 142.5}"#,
        )
        .unwrap();
        assert_eq!(read_colab_balance_for_dir(&daemon), Some(142.5));

        let _ = fs::remove_dir_all(&root);
    }

    struct LiveMockColabController {
        state: Mutex<ColabStatus>,
        start_calls: Mutex<Vec<ColabStartRequest>>,
        fail_start_remaining: Mutex<usize>,
        fail_with: Mutex<Option<ColabError>>,
    }

    impl LiveMockColabController {
        fn new(initial: ColabStatus) -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(initial),
                start_calls: Mutex::new(Vec::new()),
                fail_start_remaining: Mutex::new(0),
                fail_with: Mutex::new(None),
            })
        }
    }

    impl ColabController for LiveMockColabController {
        fn status(&self) -> Result<ColabStatus, ColabError> {
            Ok(self.state.lock().unwrap().clone())
        }

        fn start(&self, req: &ColabStartRequest) -> Result<ColabStatus, ColabError> {
            self.start_calls.lock().unwrap().push(req.clone());
            let mut rem = self.fail_start_remaining.lock().unwrap();
            if *rem > 0 {
                *rem -= 1;
                let err = self
                    .fail_with
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| ColabError::Unavailable("gpu unavailable".into()));
                return Err(err);
            }
            let mut st = self.state.lock().unwrap();
            st.status = ColabRuntimeState::Running;
            if let Some(tier) = req.tier {
                st.gpu_tier = Some(tier);
            }
            Ok(st.clone())
        }

        fn stop(&self) -> Result<ColabStatus, ColabError> {
            let mut st = self.state.lock().unwrap();
            st.status = ColabRuntimeState::Stopped;
            Ok(st.clone())
        }

        fn update_settings(&self, req: &ColabSettingsRequest) -> Result<ColabStatus, ColabError> {
            let mut st = self.state.lock().unwrap();
            if let Some(always_active) = req.always_active {
                st.always_active = always_active;
            }
            if let Some(daily_cu_cap) = req.daily_cu_cap {
                st.daily_cu_cap = Some(daily_cu_cap);
            }
            Ok(st.clone())
        }
    }

    fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if cond() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        cond()
    }

    #[test]
    fn worker_auto_starts_when_stopped_and_shuts_down_cleanly() {
        let mock = LiveMockColabController::new(status_ready_to_start());
        let balance_reads = Arc::new(AtomicUsize::new(0));
        let reads_clone = Arc::clone(&balance_reads);
        let reader: BalanceReader = Arc::new(move || {
            reads_clone.fetch_add(1, Ordering::Relaxed);
            Some(100.0)
        });

        let mut worker = ColabKeepWarmWorker::spawn_inner(
            Arc::clone(&mock) as Arc<dyn ColabController>,
            vec![GpuTier::L4, GpuTier::T4],
            25.0,
            Duration::from_millis(15),
            Duration::from_millis(60),
            reader,
        )
        .unwrap();

        assert!(wait_until(Duration::from_secs(2), || {
            let snap = worker.snapshot();
            snap.ticks >= 2 && snap.last_decision == Some(KeepWarmDecision::Healthy)
        }));

        let calls = mock.start_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].tier, Some(GpuTier::L4));
        assert!(balance_reads.load(Ordering::Relaxed) >= 1);

        let started_at = Instant::now();
        worker.shutdown();
        assert!(started_at.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn worker_applies_backoff_and_fallback_tier_on_start_failures() {
        let mock = LiveMockColabController::new(status_ready_to_start());
        *mock.fail_start_remaining.lock().unwrap() = 2;
        *mock.fail_with.lock().unwrap() = Some(ColabError::Unavailable("L4 capacity full".into()));

        let reader: BalanceReader = Arc::new(|| Some(100.0));
        let mut worker = ColabKeepWarmWorker::spawn_inner(
            Arc::clone(&mock) as Arc<dyn ColabController>,
            vec![GpuTier::L4, GpuTier::T4],
            25.0,
            Duration::from_millis(20),
            Duration::from_millis(80),
            reader,
        )
        .unwrap();

        // Wait until the two initial failures recover on the 3rd attempt.
        assert!(wait_until(Duration::from_secs(3), || {
            mock.status().unwrap().status == ColabRuntimeState::Running
        }));

        let calls = mock.start_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].tier, Some(GpuTier::L4));
        assert_eq!(calls[1].tier, Some(GpuTier::T4));
        assert_eq!(calls[2].tier, Some(GpuTier::L4));

        // Verify consecutive failures never spin-loop when persistently failing.
        *mock.state.lock().unwrap() = status_ready_to_start();
        *mock.fail_start_remaining.lock().unwrap() = 100;
        assert!(wait_until(Duration::from_secs(2), || {
            worker.snapshot().consecutive_failures >= 2
        }));
        let snap = worker.snapshot();
        assert!(snap.last_delay >= Duration::from_millis(40));

        worker.shutdown();
    }

    #[test]
    fn worker_interrupts_long_sleep_on_shutdown() {
        let mut st = status_ready_to_start();
        st.always_active = false;
        let mock = LiveMockColabController::new(st);
        let reader: BalanceReader = Arc::new(|| None);

        let mut worker = ColabKeepWarmWorker::spawn_with_balance_reader(
            Arc::clone(&mock) as Arc<dyn ColabController>,
            ColabKeepWarmConfig {
                enabled: true,
                tick_interval_s: 3600,
                preferred_tiers: vec![GpuTier::L4, GpuTier::T4],
                min_balance_cu: 25.0,
            },
            reader,
        )
        .unwrap();

        assert!(wait_until(Duration::from_secs(1), || {
            worker.snapshot().ticks >= 1
        }));
        let t0 = Instant::now();
        worker.shutdown();
        assert!(t0.elapsed() < Duration::from_secs(1));
        assert!(mock.start_calls.lock().unwrap().is_empty());
    }
}
