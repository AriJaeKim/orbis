//! O(1)-update, fixed-footprint deterministic Dendritic Cell Algorithm (dDCA) watchdog.
//!
//! Leaf module with zero outgoing `crate::` imports. Fuses PAMP, Danger, and Safe signals
//! into deterministic co-stimulatory (CSM) and context/anomaly (K) scores using fixed
//! Greensmith-style weights. Non-finite or negative signals fail closed to [`DdcaVerdict::Quarantine`].
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

/// Hard per-run memory ceiling for [`DdcaRunState`] (2 KiB).
pub const MAX_DDCA_RUN_STATE_BYTES: usize = 2048;
/// Default CSM accumulation threshold triggering dendritic cell maturation.
pub const DEFAULT_MIGRATION_THRESHOLD: f64 = 100.0;
/// Default K threshold for [`DdcaVerdict::Warn`].
pub const DEFAULT_WARN_K_THRESHOLD: f64 = 15.0;
/// Default K threshold for [`DdcaVerdict::Quarantine`].
pub const DEFAULT_QUARANTINE_K_THRESHOLD: f64 = 50.0;
/// Default baseline token expenditure per unit of verified progress.
pub const DEFAULT_BASELINE_TOKENS_PER_PROGRESS: f64 = 2_000.0;
/// Fixed ring length for O(1) repeated-error and edit-revert oscillation checks.
pub const HASH_RING_LEN: usize = 8;

const MAX_SIGNAL_VALUE: f64 = 100.0;
const MAX_ACC_ABS: f64 = 1_000_000.0;
const W_PAMP_CSM: f64 = 2.0;
const W_DANGER_CSM: f64 = 1.0;
const W_SAFE_CSM: f64 = 2.0;
const W_PAMP_K: f64 = 2.0;
const W_DANGER_K: f64 = 1.0;
const W_SAFE_K: f64 = -3.0;
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

/// Deterministic classification verdict emitted by the dendritic cell monitor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DdcaVerdict {
    #[default]
    Normal,
    Warn,
    Quarantine,
}

impl DdcaVerdict {
    pub const fn as_str(self) -> &'static str {
        match self { Self::Normal => "normal", Self::Warn => "warn", Self::Quarantine => "quarantine" }
    }
    pub const fn is_anomalous(self) -> bool { !matches!(self, Self::Normal) }
}

/// Primary driver recorded alongside an anomalous verdict.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DdcaReason {
    #[default]
    Nominal,
    InvalidSignal,
    RepeatedErrorBurst,
    EditRevertOscillation,
    RisingTokenPerProgress,
    SustainedAnomaly,
}

impl DdcaReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nominal => "nominal",
            Self::InvalidSignal => "invalid_signal",
            Self::RepeatedErrorBurst => "repeated_error_burst",
            Self::EditRevertOscillation => "edit_revert_oscillation",
            Self::RisingTokenPerProgress => "rising_token_per_progress",
            Self::SustainedAnomaly => "sustained_anomaly",
        }
    }
}

/// Raw PAMP, Danger, and Safe signal intensities for a single tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DdcaSignals {
    pub pamp: f64,
    pub danger: f64,
    pub safe: f64,
}

/// Structured event-level inputs folded in O(1) into PAMP, Danger, and Safe signals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DdcaObservation {
    pub identical_tool_errors: u32,
    pub panic_or_crash_events: u32,
    pub error_burst_events: u32,
    pub tokens_spent_delta: u64,
    pub progress_units_delta: u32,
    pub state_hash: Option<u64>,
    pub error_hash: Option<u64>,
    pub verified_file_or_test_progress: u32,
    pub novel_tool_completions: u32,
    pub clean_pass_events: u32,
}

/// Fusion and classification thresholds for a dendritic cell run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DdcaConfig {
    pub migration_threshold: f64,
    pub warn_k_threshold: f64,
    pub quarantine_k_threshold: f64,
    pub baseline_tokens_per_progress: f64,
}

impl Default for DdcaConfig {
    fn default() -> Self {
        Self {
            migration_threshold: DEFAULT_MIGRATION_THRESHOLD,
            warn_k_threshold: DEFAULT_WARN_K_THRESHOLD,
            quarantine_k_threshold: DEFAULT_QUARANTINE_K_THRESHOLD,
            baseline_tokens_per_progress: DEFAULT_BASELINE_TOKENS_PER_PROGRESS,
        }
    }
}

impl DdcaConfig {
    pub fn is_valid(self) -> bool {
        self.migration_threshold.is_finite()
            && self.migration_threshold > 0.0
            && self.warn_k_threshold.is_finite()
            && self.quarantine_k_threshold.is_finite()
            && self.warn_k_threshold >= 0.0
            && self.warn_k_threshold <= self.quarantine_k_threshold
            && self.baseline_tokens_per_progress.is_finite()
            && self.baseline_tokens_per_progress > 0.0
    }
}

/// Floating-point diagnostic snapshot of a run's dendritic cell state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DdcaSnapshot {
    pub verdict: DdcaVerdict,
    pub reason: DdcaReason,
    pub csm: f64,
    pub k_score: f64,
    pub cumulative_k: f64,
    pub ticks: u32,
    pub migrations: u32,
    pub repeated_error_count: u32,
    pub oscillation_count: u32,
    pub fail_closed: bool,
}

/// Integer-quantized, `Eq`-safe anomaly context suitable for watchdog reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DdcaContext {
    pub verdict: DdcaVerdict,
    pub reason: DdcaReason,
    pub k_milli: i64,
    pub csm_milli: u64,
    pub repeated_error_count: u32,
    pub oscillation_count: u32,
    pub fail_closed: bool,
}

/// Fixed-size, heap-free per-run state (`size_of <= 2048` bytes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DdcaRunState {
    csm_acc: f64,
    k_acc: f64,
    last_csm: f64,
    last_k: f64,
    cumulative_k: f64,
    prev_tokens_per_progress: f64,
    state_ring: [u64; HASH_RING_LEN],
    error_ring: [u64; HASH_RING_LEN],
    last_state_hash: u64,
    ticks: u32,
    migrations: u32,
    repeated_error_count: u32,
    oscillation_count: u32,
    warn_migrations: u32,
    quarantine_migrations: u32,
    state_head: u8,
    state_len: u8,
    error_head: u8,
    error_len: u8,
    last_verdict: DdcaVerdict,
    last_reason: DdcaReason,
    has_last_state_hash: bool,
    fail_closed: bool,
}

const _: () = assert!(core::mem::size_of::<DdcaRunState>() <= MAX_DDCA_RUN_STATE_BYTES);

impl Default for DdcaRunState {
    fn default() -> Self { Self::new() }
}

impl DdcaRunState {
    pub const fn new() -> Self {
        Self {
            csm_acc: 0.0, k_acc: 0.0, last_csm: 0.0, last_k: 0.0, cumulative_k: 0.0,
            prev_tokens_per_progress: 0.0,
            state_ring: [0; HASH_RING_LEN], error_ring: [0; HASH_RING_LEN], last_state_hash: 0,
            ticks: 0, migrations: 0, repeated_error_count: 0, oscillation_count: 0,
            warn_migrations: 0, quarantine_migrations: 0,
            state_head: 0, state_len: 0, error_head: 0, error_len: 0,
            last_verdict: DdcaVerdict::Normal, last_reason: DdcaReason::Nominal,
            has_last_state_hash: false, fail_closed: false,
        }
    }

    pub fn reset(&mut self) { *self = Self::new(); }
    pub fn verdict(&self) -> DdcaVerdict { self.last_verdict }
    pub fn is_fail_closed(&self) -> bool { self.fail_closed }

    pub fn snapshot(&self) -> DdcaSnapshot {
        let verdict = if self.fail_closed || self.quarantine_migrations > 0 {
            DdcaVerdict::Quarantine
        } else {
            self.last_verdict
        };
        DdcaSnapshot {
            verdict,
            reason: self.last_reason,
            csm: if self.csm_acc > 0.0 { self.csm_acc } else { self.last_csm },
            k_score: self.k_acc.max(self.last_k),
            cumulative_k: self.cumulative_k,
            ticks: self.ticks,
            migrations: self.migrations,
            repeated_error_count: self.repeated_error_count,
            oscillation_count: self.oscillation_count,
            fail_closed: self.fail_closed,
        }
    }

    pub fn context(&self) -> DdcaContext {
        let snap = self.snapshot();
        DdcaContext {
            verdict: snap.verdict,
            reason: snap.reason,
            k_milli: to_milli_i64(snap.k_score),
            csm_milli: to_milli_u64(snap.csm),
            repeated_error_count: snap.repeated_error_count,
            oscillation_count: snap.oscillation_count,
            fail_closed: snap.fail_closed,
        }
    }

    /// Fuse raw PAMP, Danger, and Safe signals in O(1). Non-finite/negative inputs fail closed.
    pub fn observe_signals(&mut self, signals: DdcaSignals, config: DdcaConfig) -> DdcaSnapshot {
        self.observe_signals_with_reason(signals, config, DdcaReason::SustainedAnomaly)
    }

    /// Fold one structured run observation in O(1) using fixed hash rings.
    pub fn observe_event(&mut self, obs: DdcaObservation, config: DdcaConfig) -> DdcaSnapshot {
        if !config.is_valid() { return self.fail_closed_now(); }
        let mut pamp = f64::from(obs.identical_tool_errors.min(10)) * 8.0
            + f64::from(obs.panic_or_crash_events.min(5)) * 20.0
            + f64::from(obs.error_burst_events.min(10)) * 12.0;
        let mut danger = 0.0;
        let safe = f64::from(obs.verified_file_or_test_progress.min(10)) * 6.0
            + f64::from(obs.novel_tool_completions.min(10)) * 3.0
            + f64::from(obs.clean_pass_events.min(5)) * 12.0;
        let mut reason = DdcaReason::SustainedAnomaly;

        if let Some(err_hash) = obs.error_hash {
            if ring_contains(&self.error_ring, self.error_len, err_hash) {
                self.repeated_error_count = self.repeated_error_count.saturating_add(1);
                pamp += 12.0;
                reason = DdcaReason::RepeatedErrorBurst;
            }
            ring_push(&mut self.error_ring, &mut self.error_head, &mut self.error_len, err_hash);
        }
        if let Some(state_hash) = obs.state_hash
            && (!self.has_last_state_hash || state_hash != self.last_state_hash)
        {
            if self.has_last_state_hash && ring_contains(&self.state_ring, self.state_len, state_hash) {
                self.oscillation_count = self.oscillation_count.saturating_add(1);
                danger += 20.0;
                if reason != DdcaReason::RepeatedErrorBurst { reason = DdcaReason::EditRevertOscillation; }
            }
            ring_push(&mut self.state_ring, &mut self.state_head, &mut self.state_len, state_hash);
            self.last_state_hash = state_hash;
            self.has_last_state_hash = true;
        }
        if obs.tokens_spent_delta > 0 {
            if obs.progress_units_delta == 0 {
                let burst = (obs.tokens_spent_delta as f64 / config.baseline_tokens_per_progress).clamp(0.0, 40.0);
                danger += burst;
                if burst >= 1.0 && reason == DdcaReason::SustainedAnomaly {
                    reason = DdcaReason::RisingTokenPerProgress;
                }
            } else {
                let ratio = obs.tokens_spent_delta as f64 / f64::from(obs.progress_units_delta);
                if self.prev_tokens_per_progress > 0.0
                    && ratio > self.prev_tokens_per_progress * 1.5
                    && ratio > config.baseline_tokens_per_progress
                {
                    danger += ((ratio / self.prev_tokens_per_progress - 1.0) * 10.0).clamp(0.0, 35.0);
                    if reason == DdcaReason::SustainedAnomaly { reason = DdcaReason::RisingTokenPerProgress; }
                }
                self.prev_tokens_per_progress = ratio;
            }
        }
        if reason == DdcaReason::SustainedAnomaly && pamp > 0.0 && obs.identical_tool_errors > 0 {
            reason = DdcaReason::RepeatedErrorBurst;
        }
        self.observe_signals_with_reason(DdcaSignals { pamp, danger, safe }, config, reason)
    }

    fn observe_signals_with_reason(
        &mut self,
        signals: DdcaSignals,
        config: DdcaConfig,
        candidate_reason: DdcaReason,
    ) -> DdcaSnapshot {
        if !config.is_valid()
            || !valid_signal(signals.pamp)
            || !valid_signal(signals.danger)
            || !valid_signal(signals.safe)
        {
            return self.fail_closed_now();
        }
        let pamp = signals.pamp.clamp(0.0, MAX_SIGNAL_VALUE);
        let danger = signals.danger.clamp(0.0, MAX_SIGNAL_VALUE);
        let safe = signals.safe.clamp(0.0, MAX_SIGNAL_VALUE);
        let tick_csm = W_PAMP_CSM * pamp + W_DANGER_CSM * danger + W_SAFE_CSM * safe;
        let tick_k = W_PAMP_K * pamp + W_DANGER_K * danger + W_SAFE_K * safe;

        self.ticks = self.ticks.saturating_add(1);
        self.csm_acc = (self.csm_acc + tick_csm).clamp(0.0, MAX_ACC_ABS);
        self.k_acc = (self.k_acc + tick_k).clamp(-MAX_ACC_ABS, MAX_ACC_ABS);
        self.cumulative_k = (self.cumulative_k + tick_k).clamp(-MAX_ACC_ABS, MAX_ACC_ABS);

        let live_verdict = classify_k(self.k_acc, config);
        if self.csm_acc >= config.migration_threshold {
            self.migrations = self.migrations.saturating_add(1);
            self.last_csm = self.csm_acc;
            self.last_k = self.k_acc;
            match live_verdict {
                DdcaVerdict::Quarantine => self.quarantine_migrations = self.quarantine_migrations.saturating_add(1),
                DdcaVerdict::Warn => self.warn_migrations = self.warn_migrations.saturating_add(1),
                DdcaVerdict::Normal => {}
            }
            self.csm_acc = 0.0;
            self.k_acc = 0.0;
        }
        if self.fail_closed {
            self.last_verdict = DdcaVerdict::Quarantine;
            self.last_reason = DdcaReason::InvalidSignal;
        } else {
            let next_verdict = if self.quarantine_migrations > 0 {
                DdcaVerdict::Quarantine
            } else {
                live_verdict.max(classify_k(self.last_k, config))
            };
            self.last_verdict = next_verdict;
            self.last_reason = if !next_verdict.is_anomalous() {
                DdcaReason::Nominal
            } else if self.last_reason == DdcaReason::Nominal
                || matches!(candidate_reason, DdcaReason::RepeatedErrorBurst | DdcaReason::EditRevertOscillation)
            {
                candidate_reason
            } else {
                self.last_reason
            };
        }
        self.snapshot()
    }

    fn fail_closed_now(&mut self) -> DdcaSnapshot {
        self.ticks = self.ticks.saturating_add(1);
        self.fail_closed = true;
        self.last_verdict = DdcaVerdict::Quarantine;
        self.last_reason = DdcaReason::InvalidSignal;
        self.snapshot()
    }
}

/// Deterministic FNV-1a 64-bit hash for compact error/state ring signatures.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for &b in bytes {
        hash = (hash ^ u64::from(b)).wrapping_mul(FNV_PRIME);
    }
    hash
}

fn valid_signal(v: f64) -> bool { v.is_finite() && v >= 0.0 }

fn classify_k(k: f64, cfg: DdcaConfig) -> DdcaVerdict {
    if !k.is_finite() || k >= cfg.quarantine_k_threshold { DdcaVerdict::Quarantine }
    else if k >= cfg.warn_k_threshold { DdcaVerdict::Warn }
    else { DdcaVerdict::Normal }
}

fn ring_contains(ring: &[u64; HASH_RING_LEN], len: u8, needle: u64) -> bool {
    ring.iter().take(usize::from(len)).any(|&entry| entry == needle)
}

fn ring_push(ring: &mut [u64; HASH_RING_LEN], head: &mut u8, len: &mut u8, value: u64) {
    ring[usize::from(*head)] = value;
    *head = (*head + 1) % HASH_RING_LEN as u8;
    if usize::from(*len) < HASH_RING_LEN { *len += 1; }
}

fn to_milli_i64(v: f64) -> i64 {
    if !v.is_finite() { i64::MAX }
    else { (v * 1_000.0).round().clamp(i64::MIN as f64 / 2.0, i64::MAX as f64 / 2.0) as i64 }
}

fn to_milli_u64(v: f64) -> u64 {
    if !v.is_finite() { u64::MAX }
    else { (v * 1_000.0).round().clamp(0.0, 1_000_000_000_000.0) as u64 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_state_fits_under_two_kib_budget() {
        assert!(core::mem::size_of::<DdcaRunState>() <= MAX_DDCA_RUN_STATE_BYTES);
    }

    #[test]
    fn productive_turns_stay_normal_when_safe_dominates() {
        let (mut state, cfg) = (DdcaRunState::new(), DdcaConfig::default());
        for step in 0..10u64 {
            let obs = DdcaObservation {
                tokens_spent_delta: 800, progress_units_delta: 2,
                state_hash: Some(fnv1a_64(&step.to_le_bytes())),
                verified_file_or_test_progress: 1, novel_tool_completions: 1, clean_pass_events: 1,
                ..DdcaObservation::default()
            };
            let snap = state.observe_event(obs, cfg);
            assert_eq!(snap.verdict, DdcaVerdict::Normal, "step {step}: {snap:?}");
            assert_eq!(snap.reason, DdcaReason::Nominal);
            assert!(snap.cumulative_k < 0.0);
        }
        assert!(state.snapshot().migrations >= 1);
    }

    #[test]
    fn thrashing_errors_and_oscillation_trigger_warn_and_quarantine() {
        let (mut err_state, cfg, err_sig) = (DdcaRunState::new(), DdcaConfig::default(), fnv1a_64(b"tool:bash:exit=1"));
        let burst = DdcaObservation { error_burst_events: 1, error_hash: Some(err_sig), ..DdcaObservation::default() };
        let first = err_state.observe_event(burst, cfg);
        assert_eq!((first.verdict, first.repeated_error_count), (DdcaVerdict::Warn, 0));
        let second = err_state.observe_event(burst, cfg);
        assert_eq!(
            (second.verdict, second.reason, second.repeated_error_count),
            (DdcaVerdict::Quarantine, DdcaReason::RepeatedErrorBurst, 1)
        );
        let crash = DdcaObservation { panic_or_crash_events: 1, error_hash: Some(err_sig), ..DdcaObservation::default() };
        let third = err_state.observe_event(crash, cfg);
        assert_eq!((third.verdict, third.repeated_error_count), (DdcaVerdict::Quarantine, 2));

        let (mut osc, a, b) = (DdcaRunState::new(), fnv1a_64(b"diff-a"), fnv1a_64(b"diff-b"));
        let mild = DdcaObservation { state_hash: Some(a), tokens_spent_delta: 4_000, ..DdcaObservation::default() };
        assert_eq!(osc.observe_event(mild, cfg).verdict, DdcaVerdict::Normal);
        osc.observe_event(DdcaObservation { state_hash: Some(b), ..DdcaObservation::default() }, cfg);
        let back = osc.observe_event(
            DdcaObservation { state_hash: Some(a), tokens_spent_delta: 40_000, progress_units_delta: 0, ..DdcaObservation::default() },
            cfg,
        );
        assert_eq!((back.oscillation_count, back.reason), (1, DdcaReason::EditRevertOscillation));
        assert!(back.verdict.is_anomalous());
        assert_eq!((osc.context().verdict, osc.context().oscillation_count), (back.verdict, 1));
    }

    #[test]
    fn non_finite_negative_and_invalid_config_inputs_fail_closed() {
        let cfg = DdcaConfig::default();
        for bad in [
            DdcaSignals { pamp: f64::NAN, danger: 0.0, safe: 10.0 },
            DdcaSignals { pamp: 0.0, danger: f64::INFINITY, safe: 10.0 },
            DdcaSignals { pamp: 0.0, danger: 0.0, safe: f64::NEG_INFINITY },
            DdcaSignals { pamp: -1.0, danger: 0.0, safe: 10.0 },
        ] {
            let mut state = DdcaRunState::new();
            let snap = state.observe_signals(bad, cfg);
            assert_eq!((snap.verdict, snap.reason, snap.fail_closed), (DdcaVerdict::Quarantine, DdcaReason::InvalidSignal, true));
            assert!(snap.csm.is_finite() && snap.k_score.is_finite());
            let after = state.observe_signals(DdcaSignals { pamp: 0.0, danger: 0.0, safe: 50.0 }, cfg);
            assert_eq!((after.verdict, after.fail_closed), (DdcaVerdict::Quarantine, true));
        }
        let mut bad_cfg = DdcaRunState::new();
        let snap = bad_cfg.observe_signals(
            DdcaSignals { pamp: 0.0, danger: 0.0, safe: 1.0 },
            DdcaConfig { migration_threshold: f64::NAN, ..cfg },
        );
        assert_eq!((snap.verdict, snap.fail_closed), (DdcaVerdict::Quarantine, true));
    }
}
