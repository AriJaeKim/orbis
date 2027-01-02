//! Burn pacing control: Smith-predicted usage, Schmitt catch-up hysteresis, finite
//! pipeline headroom and D'Hondt ranking. Pure: callers pass the clock and keep the latch.

/// Predicted weekly `used - elapsed` at or below which catch-up engages.
pub const SCHMITT_ENTER_GAP_PCT: f64 = -10.0;
/// Predicted gap above which catch-up releases once the minimum dwell has passed.
pub const SCHMITT_EXIT_GAP_PCT: f64 = -5.0;
/// Predicted gap at which the provider is on pace and catch-up releases at once.
/// Meters report whole percents, so one point under even pace counts.
pub const SCHMITT_ON_PACE_GAP_PCT: f64 = -1.0;
/// Seconds an engaged latch rides out readings between the exit gap and on pace.
pub const SCHMITT_MIN_DWELL_S: f64 = 300.0;
/// Seconds after a release before catch-up may engage again.
pub const SCHMITT_COOLDOWN_S: f64 = 300.0;
/// Weekly reset times further apart than this name a different window.
pub const SCHMITT_RESET_JITTER_S: f64 = 3_600.0;
/// Assumed least share of a quota window, in percent, that one more worker consumes.
pub const MIN_PCT_PER_WORKER: f64 = 1.0;

/// Smith prediction: observed usage plus work already reserved but not yet metered,
/// capped at 100. `None` when either is unknown or invalid; never reads unknown as zero.
pub fn smith_effective_pct(observed_pct: Option<f64>, inflight_pct: f64) -> Option<f64> {
    let valid = |pct: f64| pct.is_finite() && pct >= 0.0;
    let observed = observed_pct.filter(|&pct| valid(pct))?;
    valid(inflight_pct).then(|| (observed + inflight_pct).min(100.0))
}

/// One quota window (weekly or 5h) as burn admission sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BurnWindow {
    pub observed_pct: Option<f64>,
    pub inflight_pct: f64,
    pub cap_pct: f64,
}

impl BurnWindow {
    pub fn effective_pct(self) -> Option<f64> {
        smith_effective_pct(self.observed_pct, self.inflight_pct)
    }

    /// A reading with no room left. An invalid reading or in-flight value counts as full.
    /// A non-finite cap is full with or without a reading.
    pub fn is_full(self) -> bool {
        !self.cap_pct.is_finite()
            || (self.observed_pct.is_some()
                && !self.effective_pct().is_some_and(|used| used < self.cap_pct))
    }
}

/// Workers that still fit before the tightest known window reaches its cap.
/// `Some(0)` when any window is full or has less than one worker's share left,
/// `None` when no window has a reading.
pub fn pipeline_headroom(windows: &[BurnWindow]) -> Option<usize> {
    if windows.iter().any(|window| window.is_full()) {
        return Some(0);
    }
    windows
        .iter()
        .filter_map(|window| window.effective_pct().map(|used| window.cap_pct - used))
        .reduce(f64::min)
        .map(|room| (room / MIN_PCT_PER_WORKER).floor() as usize)
}

/// One reading offered to a [`SchmittLatch`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SchmittSample {
    pub now_s: f64,
    pub observed_at_s: Option<f64>,
    pub reset_at_s: Option<f64>,
    /// Smith-predicted weekly `used - elapsed`. Unknown never engages.
    pub gap_pct: Option<f64>,
    /// The provider gate is not `Allow`, or a window is full.
    pub tripped: bool,
}

/// Catch-up hysteresis for one provider.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SchmittLatch {
    engaged_at_s: Option<f64>,
    released_at_s: Option<f64>,
    observed_at_s: Option<f64>,
    reset_at_s: Option<f64>,
}

impl SchmittLatch {
    /// True while a release still blocks catch-up from engaging again.
    pub fn is_cooling(&self, now_s: f64) -> bool {
        self.engaged_at_s.is_none()
            && self
                .released_at_s
                .is_some_and(|at| now_s - at < SCHMITT_COOLDOWN_S)
    }

    /// Apply a reading and return whether catch-up is engaged for it.
    ///
    /// A reading older than the newest one seen changes nothing. A new weekly window
    /// starts afresh. A trip or an unknown gap releases without waiting for the dwell.
    pub fn update(&mut self, sample: SchmittSample) -> bool {
        if let (Some(newest), Some(at)) = (self.observed_at_s, sample.observed_at_s)
            && at < newest
        {
            return self.engaged_at_s.is_some() && !sample.tripped;
        }
        if let (Some(held), Some(next)) = (self.reset_at_s, sample.reset_at_s)
            && (held - next).abs() > SCHMITT_RESET_JITTER_S
        {
            *self = Self::default();
        }
        self.observed_at_s = sample.observed_at_s.or(self.observed_at_s);
        self.reset_at_s = sample.reset_at_s.or(self.reset_at_s);
        let gap = sample
            .gap_pct
            .filter(|gap| gap.is_finite() && !sample.tripped);
        let Some(engaged_at) = self.engaged_at_s else {
            if !self.is_cooling(sample.now_s) && gap.is_some_and(|gap| gap <= SCHMITT_ENTER_GAP_PCT)
            {
                self.engaged_at_s = Some(sample.now_s);
            }
            return self.engaged_at_s.is_some();
        };
        let dwelt = sample.now_s - engaged_at >= SCHMITT_MIN_DWELL_S;
        let release = gap.is_none_or(|gap| {
            gap >= SCHMITT_ON_PACE_GAP_PCT || (gap > SCHMITT_EXIT_GAP_PCT && dwelt)
        });
        if release {
            self.engaged_at_s = None;
            self.released_at_s = Some(sample.now_s);
        }
        !release
    }
}

/// Whether a claim of `weight` already holding `held` workers (`a_p + n_p`) outranks the best
/// so far under D'Hondt `weight / (held + 1)`. Equal quotients prefer the higher weight.
/// Cross-multiplication in `u128` cannot overflow.
pub fn dhondt_outranks(weight: u64, held: u64, best_weight: u64, best_held: u64) -> bool {
    let lhs = u128::from(weight) * (u128::from(best_held) + 1);
    let rhs = u128::from(best_weight) * (u128::from(held) + 1);
    lhs > rhs || (lhs == rhs && weight > best_weight)
}
