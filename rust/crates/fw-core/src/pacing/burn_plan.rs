//! Deterministic planner. Only measurements advance learning or hysteresis.
//! The caller owns one history per provider/account. No token conversion.
use crate::family_adapter::Effort;
use crate::resource_scaling::valid_utilization_pct as pct;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const WORKER_CAP_PCT: f64 = 85.0;
/// Global quota ceiling. Worker admission can apply a stricter reserve.
pub const HARD_CAP_PCT: f64 = 95.0;
pub const MAX_HEAVY: usize = 2;
pub const RAM_START_PCT: f64 = 85.0;
pub const RAM_STOP_PCT: f64 = 90.0;
pub const CPU_MAX_PCT: f64 = 95.0;

pub fn cpu_ceiling_pct(host: &str) -> f64 {
    let spec = std::env::var("ORBIS_HOST_CPU_CEILINGS").ok();
    cpu_ceiling_pct_with_overrides(host, spec.as_deref())
}

pub fn cpu_ceiling_pct_with_overrides(host: &str, overrides: Option<&str>) -> f64 {
    let Some(host_label) = host.split('.').next().filter(|name| !name.is_empty()) else {
        return CPU_MAX_PCT;
    };
    if let Some(raw) = overrides {
        for entry in raw.split([',', ';']) {
            if let Some((name, pct_str)) = entry.trim().split_once('=')
                && name.trim().eq_ignore_ascii_case(host_label)
                && let Ok(val) = pct_str.trim().parse::<f64>()
                && val.is_finite()
                && val > 0.0
            {
                return val.min(CPU_MAX_PCT);
            }
        }
    }
    CPU_MAX_PCT
}
const SECONDS_PER_HOUR: f64 = 3600.0;
const LOW: f64 = 0.90;
const HIGH: f64 = 1.10;
pub const RESET_ROUNDING_TOLERANCE_S: i64 = 2;

pub fn same_reset(a: DateTime<Utc>, b: DateTime<Utc>) -> bool {
    (a - b).abs() <= chrono::Duration::seconds(RESET_ROUNDING_TOLERANCE_S)
}

const READINGS: i8 = 2;
const HALF_LIFE_HOURS: f64 = 4.0;

/// Incremental PI in units of one admission. Clamp the state itself so
/// saturation cannot accumulate credit behind an admission or host limit.
#[derive(Clone, Debug, Default)]
struct Velocity {
    previous_error: f64,
    output: f64,
}

impl Velocity {
    fn update(&mut self, error: f64, elapsed_hours: f64, up: bool, down: bool) -> i8 {
        const KP: f64 = 1.0;
        const KI_PER_HOUR: f64 = 0.5;
        if self.output * error < 0.0 {
            self.output = 0.0;
        }
        let delta = KP * (error - self.previous_error) + KI_PER_HOUR * error * elapsed_hours;
        self.previous_error = if (error > 0.0 && !up) || (error < 0.0 && !down) {
            0.0
        } else {
            error
        };
        self.output = (self.output + delta).clamp(
            if down { -1.0 } else { 0.0 },
            if up { 1.0 } else { 0.0 },
        );
        if error > 0.0 && self.output >= 0.1 {
            1
        } else if error < 0.0 && self.output <= -0.1 {
            -1
        } else {
            0
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub used_pct: f64,
    pub reset_at: DateTime<Utc>,
    pub configured_cap: f64,
    pub reserved_pct: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
pub enum ShortWindow {
    Unknown,
    WeeklyOnly,
    Active {
        window: Window,
        reserve_pct: f64,
        k: Option<f64>,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct Reading {
    pub observed_at: DateTime<Utc>,
    pub weekly: Window,
    pub five_hour: ShortWindow,
    pub authorized_cap: f64,
    pub burn_deadline_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct Host {
    pub id: String,
    pub ram_pct: Option<f64>,
    pub cpu_pct: Option<f64>,
    pub cpu_limit_pct: f64,
    pub streams: usize,
    pub active_heavy: usize,
    pub max_heavy: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HostPlan {
    pub host_id: String,
    pub heavy_build_slots: usize,
    pub light_swarm_slots: usize,
    pub stop_heavy: bool,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Hold,
    Calibrating,
    Maintain,
    Burn,
    StepDown,
    Infeasible,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct BurnPlan {
    pub state: State,
    pub reason_codes: Vec<String>,
    pub recommended_effort: Option<Effort>,
    pub observed_at: Option<DateTime<Utc>>,
    pub meter_reset_at: Option<DateTime<Utc>>,
    pub effective_reset_at: Option<DateTime<Utc>>,
    pub five_hour_reset_at: Option<DateTime<Utc>>,
    pub effective_cap: Option<f64>,
    pub weekly_used_pct: Option<f64>,
    pub reserved_weekly_pct: Option<f64>,
    pub five_hour_used_pct: Option<f64>,
    pub required_burn_rate_pct_per_hr: Option<f64>,
    pub allowed_rate_pct_per_hr: Option<f64>,
    pub five_hour_rate_limit: Option<f64>,
    pub five_hour_budget_pct: Option<f64>,
    pub observed_pct_per_worker_hr: Option<f64>,
    pub projected_remaining_at_reset_pct: Option<f64>,
    pub target_concurrent_workers: usize,
    pub next_concurrent_workers: usize,
    pub new_admissions: usize,
    pub heavy_build_slots: usize,
    pub light_swarm_slots: usize,
    pub hosts: Vec<HostPlan>,
}

impl BurnPlan {
    pub fn hold(reason: &str) -> Self {
        Self {
            reason_codes: vec![reason.into()],
            ..Self::default()
        }
    }

    pub fn fresh_epoch(&self, seconds: f64) -> bool {
        seconds.is_finite()
            && DateTime::from_timestamp_millis((seconds * 1000.0) as i64)
                .is_some_and(|now| self.fresh(now))
    }

    pub fn fresh(&self, now: DateTime<Utc>) -> bool {
        self.observed_at.is_some_and(|at| fresh(at, now))
            && self.effective_reset_at.is_some_and(|at| at > now)
            && self.five_hour_reset_at.is_none_or(|at| at > now)
    }
}

fn fresh(at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    (0.0..=crate::maximize_usage::DEFAULT_MAX_TELEMETRY_AGE_S)
        .contains(&((now - at).num_milliseconds() as f64 / 1000.0))
}

fn hours(start: DateTime<Utc>, end: DateTime<Utc>) -> f64 {
    (end - start).num_milliseconds() as f64 / 1000.0 / SECONDS_PER_HOUR
}

impl Window {
    fn valid(self, now: DateTime<Utc>, duration_minutes: f64) -> bool {
        pct(self.used_pct)
            && pct(self.configured_cap)
            && self.reserved_pct.is_none_or(pct)
            && hours(now, self.reset_at) > 0.0
            && hours(now, self.reset_at) <= duration_minutes / 60.0
    }

    fn budget(self, cap: f64) -> f64 {
        (self.configured_cap.min(cap) - self.used_pct - self.reserved_pct.unwrap_or_default())
            .max(0.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    Heavy,
    LocalLight,
    PortableLight,
}

pub struct Demand<'a> {
    pub active: usize,
    /// Highest priority first. Only portable light work may use a peer.
    pub tasks: &'a [Task],
    pub stream_capacity: usize,
    pub hosts: &'a [Host],
    /// Active worker time attributable to this account between measurements.
    /// None means another source could have spent the quota.
    pub worker_hours: Option<f64>,
}

#[derive(Default, Clone, Debug)]
pub struct History {
    previous: Option<Reading>,
    mismatch: Option<&'static str>,
    worker_hours: f64,
    weekly_delta: f64,
    paired_weekly: f64,
    paired_short: f64,
    velocity: Velocity,
    streak: i8,
    step: i8,
    active_at_step: usize,
}

impl History {
    pub fn observed_at(&self) -> Option<DateTime<Utc>> {
        self.previous.map(|r| r.observed_at)
    }

    fn rebase(&mut self, r: Reading, reason: &'static str) -> Result<bool, &'static str> {
        *self = Self {
            previous: Some(r),
            mismatch: Some(reason),
            ..Self::default()
        };
        Err(reason)
    }

    fn observe(&mut self, r: Reading, worker_hours: Option<f64>) -> Result<bool, &'static str> {
        if let Some(old) = self.previous {
            if r.observed_at < old.observed_at {
                return Err("out_of_order");
            }
            if !same_reset(r.weekly.reset_at, old.weekly.reset_at) {
                if r.observed_at < old.weekly.reset_at {
                    return self.rebase(r, "weekly_reset_mismatch");
                }
                *self = Self::default();
            } else {
                let delta = r.weekly.used_pct - old.weekly.used_pct;
                if delta < 0.0 || (r.observed_at == old.observed_at && delta != 0.0) {
                    return self.rebase(r, "weekly_usage_mismatch");
                }
                let pair = match (r.five_hour, old.five_hour) {
                    (ShortWindow::WeeklyOnly, ShortWindow::WeeklyOnly) => None,
                    (
                        ShortWindow::Active { window: new, .. },
                        ShortWindow::Active { window: prev, .. },
                    ) => {
                        if same_reset(prev.reset_at, new.reset_at) {
                            let change = new.used_pct - prev.used_pct;
                            if change < 0.0 || (change != 0.0 && r.observed_at == old.observed_at) {
                                return self.rebase(r, "five_hour_usage_mismatch");
                            }
                            Some(change)
                        } else if r.observed_at >= prev.reset_at {
                            None
                        } else {
                            return self.rebase(r, "five_hour_reset_mismatch");
                        }
                    }
                    _ => return self.rebase(r, "window_mismatch"),
                };
                if r.observed_at == old.observed_at {
                    return self.mismatch.map_or(Ok(false), Err);
                }
                // Weight both sides of each ratio by the age of the sample.
                // Unattributed intervals age prior evidence but add no zeroes.
                let retain = (-hours(old.observed_at, r.observed_at) / HALF_LIFE_HOURS).exp2();
                self.worker_hours *= retain;
                self.weekly_delta *= retain;
                self.paired_weekly *= retain;
                self.paired_short *= retain;
                if let Some(h) = worker_hours.filter(|h| h.is_finite() && *h > 0.0) {
                    self.worker_hours += h;
                    self.weekly_delta += delta;
                    if let Some(change) = pair {
                        self.paired_weekly += delta;
                        self.paired_short += change;
                    }
                }
            }
        }
        self.mismatch = None;
        self.previous = Some(r);
        Ok(true)
    }

    pub fn plan(&mut self, now: DateTime<Utc>, r: Reading, d: Demand<'_>) -> BurnPlan {
        self.plan_with_admission(now, r, d, true)
    }

    /// Ambiguous occupancy can still force a reduction. It must neither earn
    /// an upward step nor reuse an earlier step or calibration probe.
    pub fn plan_with_admission(
        &mut self, now: DateTime<Utc>, r: Reading, d: Demand<'_>, allow_increase: bool,
    ) -> BurnPlan {
        use crate::maximize_usage::{FIVE_HOUR_WINDOW_MINUTES, WEEKLY_WINDOW_MINUTES};
        if !fresh(r.observed_at, now)
            || !pct(r.authorized_cap)
            || !r.weekly.valid(now, WEEKLY_WINDOW_MINUTES)
        {
            return BurnPlan::hold("invalid_weekly_telemetry");
        }
        let cap = r.authorized_cap.min(WORKER_CAP_PCT);
        let reset = r
            .burn_deadline_at
            .map_or(r.weekly.reset_at, |t| t.min(r.weekly.reset_at));
        let remaining_hours = hours(now, reset);
        if remaining_hours <= 0.0 {
            return BurnPlan::hold("deadline_passed");
        }
        let mut short = None;
        match r.five_hour {
            ShortWindow::Unknown => return BurnPlan::hold("unknown_five_hour"),
            ShortWindow::WeeklyOnly => {}
            ShortWindow::Active {
                window,
                reserve_pct,
                k,
            } => {
                if !window.valid(now, FIVE_HOUR_WINDOW_MINUTES)
                    || !pct(reserve_pct)
                    || k.is_some_and(|v| !v.is_finite() || v <= 0.0)
                {
                    return BurnPlan::hold("invalid_five_hour_telemetry");
                }
                let budget = window.budget(cap.min(100.0 - reserve_pct));
                if budget <= 0.0 {
                    return BurnPlan::hold("five_hour_cap");
                }
                short = Some((window.reset_at, budget, k));
            }
        }
        let available = r.weekly.budget(cap);
        if available <= 0.0 {
            return BurnPlan::hold("weekly_cap");
        }
        let elapsed = self.observed_at().map_or(0.0, |at| hours(at, r.observed_at));
        let fresh = match self.observe(r, d.worker_hours) {
            Ok(fresh) => fresh,
            Err(reason) => return BurnPlan::hold(reason),
        };
        let required = (100.0 - r.weekly.used_pct) / remaining_hours;
        let allowed = available / remaining_hours;
        let mut out = BurnPlan {
            weekly_used_pct: Some(r.weekly.used_pct),
            reserved_weekly_pct: r.weekly.reserved_pct,
            five_hour_used_pct: match r.five_hour {
                ShortWindow::Active { window, .. } => Some(window.used_pct),
                _ => None,
            },
            observed_at: Some(r.observed_at),
            meter_reset_at: Some(r.weekly.reset_at),
            effective_reset_at: Some(reset),
            effective_cap: Some(r.weekly.configured_cap.min(cap)),
            required_burn_rate_pct_per_hr: Some(required),
            allowed_rate_pct_per_hr: Some(allowed),
            ..Default::default()
        };
        let mut rate = allowed.min(required);
        if let Some((end, budget, k)) = short {
            out.five_hour_reset_at = Some(end);
            out.five_hour_budget_pct = Some(budget);
            // Learn the conversion from simultaneous account deltas, never tokens.
            let conversion = k.or_else(|| {
                (self.paired_short > 0.0 && self.paired_weekly > 0.0)
                    .then_some(self.paired_short / self.paired_weekly)
            });
            if let Some(k) = conversion {
                let limit = budget / (k * hours(now, end));
                if !limit.is_finite() || limit <= 0.0 {
                    return BurnPlan::hold("invalid_conversion");
                }
                if limit < rate {
                    out.reason_codes.push("five_hour_binding".into());
                }
                out.five_hour_rate_limit = Some(limit);
                rate = rate.min(limit);
            } else {
                out.reason_codes.push("learning_window_ratio".into());
            }
        }
        let measured = self.weekly_delta / self.worker_hours;
        let observed = (measured.is_finite() && measured > 0.0).then_some(measured);
        out.observed_pct_per_worker_hr = observed;
        let calibrating =
            observed.is_none() || (short.is_some() && out.five_hour_rate_limit.is_none());
        let desired = if calibrating {
            1
        } else {
            (rate / measured).ceil() as usize
        };
        let eligible = if allow_increase { d.active.saturating_add(d.tasks.len()) } else { d.active };
        out.target_concurrent_workers = desired.min(eligible).min(d.stream_capacity);
        if !allow_increase {
            self.streak = self.streak.min(0);
            self.step = self.step.min(0);
            self.velocity.output = self.velocity.output.min(0.0);
        }
        if fresh {
            let actual = measured * d.active as f64;
            let error = if calibrating || (LOW * rate..=HIGH * rate).contains(&actual) {
                0.0
            } else {
                ((rate - actual) / rate).clamp(-1.0, 1.0)
            };
            let direction = self.velocity.update(
                error,
                elapsed,
                allow_increase && out.target_concurrent_workers > d.active,
                d.active > 0,
            );
            self.streak = if direction != 0 && self.streak.signum() == direction {
                self.streak + direction
            } else {
                direction
            };
            self.step = 0;
            if self.streak.abs() >= READINGS {
                self.step = direction;
                self.active_at_step = d.active;
                self.streak = 0;
            }
        }
        let step = if self.active_at_step == d.active {
            self.step
        } else {
            0
        };
        let hard_down = d.active > d.stream_capacity || (calibrating && d.active > 1);
        let increase = calibrating || step > 0;
        let mut slots = usize::from(increase && out.target_concurrent_workers > d.active);
        out.hosts = d
            .hosts
            .iter()
            .map(|h| HostPlan {
                host_id: h.id.clone(),
                heavy_build_slots: 0,
                light_swarm_slots: 0,
                stop_heavy: h.ram_pct.is_some_and(|r| r > RAM_STOP_PCT),
            })
            .collect();
        // One admission per step. Rank work before hosts, preserving host
        // preference only among computers able to run that specific task.
        if slots > 0 {
            for &task in d.tasks {
                let selected = d.hosts.iter().position(|h| {
                    h.streams > 0
                        && h.ram_pct.is_some_and(|v| pct(v) && v <= RAM_START_PCT)
                        && pct(h.cpu_limit_pct)
                        && h.cpu_pct
                            .is_some_and(|v| pct(v) && v <= h.cpu_limit_pct.min(cpu_ceiling_pct(&h.id)))
                        && (task == Task::PortableLight || h.id == crate::elastic_pools::LOCAL_HOST)
                        && (task != Task::Heavy || h.active_heavy < h.max_heavy.min(MAX_HEAVY))
                });
                if let Some(i) = selected {
                    if task == Task::Heavy {
                        out.hosts[i].heavy_build_slots = 1;
                        out.heavy_build_slots = 1;
                    } else {
                        out.hosts[i].light_swarm_slots = 1;
                        out.light_swarm_slots = 1;
                    }
                    slots = 0;
                    break;
                }
            }
        }
        out.new_admissions = out.heavy_build_slots + out.light_swarm_slots;
        let down = hard_down || (step < 0 && d.active > 0);
        let projected = if down {
            if hard_down {
                d.active
                    .min(d.stream_capacity)
                    .min(if calibrating { 1 } else { usize::MAX })
            } else {
                d.active.saturating_sub(1)
            }
        } else {
            d.active.saturating_add(out.new_admissions)
        };
        out.next_concurrent_workers = projected;
        out.projected_remaining_at_reset_pct = observed.map(|v| {
            (100.0
                - r.weekly.used_pct
                - r.weekly.reserved_pct.unwrap_or_default()
                - v * projected as f64 * remaining_hours)
                .max(0.0)
        });
        let (state, reason, effort) = if slots > 0 {
            (State::Hold, "host_guard", None)
        } else if down {
            (State::StepDown, "reduce_concurrency", Some(Effort::Low))
        } else if eligible == 0 || d.stream_capacity == 0 {
            (State::Infeasible, "no_capacity_or_tasks", None)
        } else if calibrating {
            (State::Calibrating, "one_worker_probe", Some(Effort::Low))
        } else if out.new_admissions > 0 {
            (State::Burn, "below_target", Some(Effort::High))
        } else if desired > out.target_concurrent_workers
            && d.active >= out.target_concurrent_workers
        {
            (State::Infeasible, "capacity_bound", Some(Effort::High))
        } else {
            (
                State::Maintain,
                "steady_or_waiting_for_sample",
                Some(Effort::Medium),
            )
        };
        out.state = state;
        out.reason_codes.push(reason.into());
        out.recommended_effort = effort;
        out
    }
}

#[cfg(test)]
mod tests;
