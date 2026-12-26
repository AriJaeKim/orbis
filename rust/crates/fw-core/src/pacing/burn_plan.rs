//! Deterministic planner. Only measurements advance learning or hysteresis.
//! The caller owns one history per provider/account. No token conversion.
use crate::family_adapter::Effort;
use crate::resource_scaling::valid_utilization_pct as pct;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const MAX_HEAVY: usize = 2;
pub const RAM_START_PCT: f64 = 85.0;
pub const RAM_STOP_PCT: f64 = 90.0;
pub const CPU_MAX_PCT: f64 = 95.0;
const SECONDS_PER_HOUR: f64 = 3600.0;
const LOW: f64 = 0.90;
const HIGH: f64 = 1.10;
const READINGS: i8 = 2;

#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub used_pct: f64,
    pub reset_at: DateTime<Utc>,
    pub configured_cap: f64,
    pub reserved_pct: f64,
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
            && pct(self.reserved_pct)
            && hours(now, self.reset_at) > 0.0
            && hours(now, self.reset_at) <= duration_minutes / 60.0
    }

    fn budget(self, cap: f64) -> f64 {
        (self.configured_cap.min(cap) - self.used_pct - self.reserved_pct).max(0.0)
    }
}

pub struct Demand<'a> {
    pub active: usize,
    pub heavy_tasks: usize,
    pub light_tasks: usize,
    pub stream_capacity: usize,
    pub hosts: &'a [Host],
    /// Active worker time attributable to this account between measurements.
    /// None means another source could have spent the quota.
    pub worker_hours: Option<f64>,
}

#[derive(Default, Clone, Debug)]
pub struct History {
    previous: Option<Reading>,
    worker_hours: f64,
    weekly_delta: f64,
    paired_weekly: f64,
    paired_short: f64,
    streak: i8,
    step: i8,
    active_at_step: usize,
}

impl History {
    pub fn observed_at(&self) -> Option<DateTime<Utc>> {
        self.previous.map(|r| r.observed_at)
    }

    fn observe(&mut self, r: Reading, worker_hours: Option<f64>) -> Result<bool, &'static str> {
        if let Some(old) = self.previous {
            if r.observed_at < old.observed_at {
                return Err("out_of_order");
            }
            if r.weekly.reset_at != old.weekly.reset_at {
                if r.observed_at < old.weekly.reset_at {
                    return Err("weekly_reset_mismatch");
                }
                *self = Self::default();
            } else {
                let delta = r.weekly.used_pct - old.weekly.used_pct;
                if delta < 0.0 || (r.observed_at == old.observed_at && delta != 0.0) {
                    return Err("weekly_usage_mismatch");
                }
                let pair = match (r.five_hour, old.five_hour) {
                    (ShortWindow::WeeklyOnly, ShortWindow::WeeklyOnly) => None,
                    (
                        ShortWindow::Active { window: new, .. },
                        ShortWindow::Active { window: prev, .. },
                    ) => {
                        if prev.reset_at == new.reset_at {
                            let change = new.used_pct - prev.used_pct;
                            if change < 0.0 || (change != 0.0 && r.observed_at == old.observed_at) {
                                return Err("five_hour_usage_mismatch");
                            }
                            Some(change)
                        } else if r.observed_at >= prev.reset_at {
                            None
                        } else {
                            return Err("five_hour_reset_mismatch");
                        }
                    }
                    _ => return Err("window_mismatch"),
                };
                if r.observed_at == old.observed_at {
                    return Ok(false);
                }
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
        self.previous = Some(r);
        Ok(true)
    }

    pub fn plan(&mut self, now: DateTime<Utc>, r: Reading, d: Demand<'_>) -> BurnPlan {
        use crate::maximize_usage::{FIVE_HOUR_WINDOW_MINUTES, WEEKLY_WINDOW_MINUTES};
        if !fresh(r.observed_at, now)
            || !pct(r.authorized_cap)
            || !r.weekly.valid(now, WEEKLY_WINDOW_MINUTES)
        {
            return BurnPlan::hold("invalid_weekly_telemetry");
        }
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
                let budget = window.budget(r.authorized_cap.min(100.0 - reserve_pct));
                if budget <= 0.0 {
                    return BurnPlan::hold("five_hour_cap");
                }
                short = Some((window.reset_at, budget, k));
            }
        }
        let available = r.weekly.budget(r.authorized_cap);
        if available <= 0.0 {
            return BurnPlan::hold("weekly_cap");
        }
        let fresh = match self.observe(r, d.worker_hours) {
            Ok(fresh) => fresh,
            Err(reason) => return BurnPlan::hold(reason),
        };
        let required = (100.0 - r.weekly.used_pct) / remaining_hours;
        let allowed = available / remaining_hours;
        let mut out = BurnPlan {
            weekly_used_pct: Some(r.weekly.used_pct),
            reserved_weekly_pct: Some(r.weekly.reserved_pct),
            five_hour_used_pct: match r.five_hour {
                ShortWindow::Active { window, .. } => Some(window.used_pct),
                _ => None,
            },
            observed_at: Some(r.observed_at),
            meter_reset_at: Some(r.weekly.reset_at),
            effective_reset_at: Some(reset),
            effective_cap: Some(r.weekly.configured_cap.min(r.authorized_cap)),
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
                    .then(|| self.paired_short / self.paired_weekly)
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
        let eligible = d
            .active
            .saturating_add(d.heavy_tasks)
            .saturating_add(d.light_tasks);
        out.target_concurrent_workers = desired.min(eligible).min(d.stream_capacity);
        if fresh {
            let actual = measured * d.active as f64;
            let direction = if calibrating {
                0
            } else if actual < LOW * rate {
                1
            } else if actual > HIGH * rate {
                -1
            } else {
                0
            };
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
        let mut builds = d.heavy_tasks;
        let mut light = d.light_tasks;
        for h in d.hosts {
            let stop = h.ram_pct.is_some_and(|r| r > RAM_STOP_PCT);
            let safe = h.ram_pct.is_some_and(|v| pct(v) && v <= RAM_START_PCT)
                && pct(h.cpu_limit_pct)
                && h.cpu_pct
                    .is_some_and(|v| pct(v) && v <= h.cpu_limit_pct.min(CPU_MAX_PCT));
            let free = if safe { slots.min(h.streams) } else { 0 };
            let heavy = builds
                .min(free)
                .min(h.max_heavy.min(MAX_HEAVY).saturating_sub(h.active_heavy));
            let reviews = light.min(free - heavy);
            builds -= heavy;
            light -= reviews;
            slots -= heavy + reviews;
            out.heavy_build_slots += heavy;
            out.light_swarm_slots += reviews;
            out.hosts.push(HostPlan {
                host_id: h.id.clone(),
                heavy_build_slots: heavy,
                light_swarm_slots: reviews,
                stop_heavy: stop,
            });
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
                - r.weekly.reserved_pct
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
mod tests {
    use super::*;
    use chrono::Duration;
    fn reading() -> Reading {
        let observed_at = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        Reading {
            observed_at,
            weekly: Window {
                used_pct: 25.0,
                reset_at: observed_at + Duration::hours(60),
                configured_cap: 90.0,
                reserved_pct: 6.0,
            },
            authorized_cap: 85.0,
            five_hour: ShortWindow::WeeklyOnly,
            burn_deadline_at: None,
        }
    }
    fn host() -> Host {
        Host {
            id: "local".into(),
            ram_pct: Some(85.0),
            cpu_pct: Some(90.0),
            cpu_limit_pct: 90.0,
            streams: 7,
            active_heavy: 0,
            max_heavy: 7,
        }
    }
    fn demand(hosts: &[Host], active: usize) -> Demand<'_> {
        Demand {
            active,
            heavy_tasks: 3,
            light_tasks: 4,
            stream_capacity: 7,
            hosts,
            worker_hours: Some(1.0),
        }
    }

    #[test]
    fn pacing_budget_uses_live_reset_caps_reservations_and_optional_deadline() {
        let mut r = reading();
        let mut h = History::default();
        let run = |h: &mut History, r: Reading| h.plan(r.observed_at, r, demand(&[host()], 0));
        let p = run(&mut h, r);
        assert_eq!(p.required_burn_rate_pct_per_hr, Some(1.25));
        assert_eq!(p.allowed_rate_pct_per_hr, Some(0.9));
        assert_eq!(p.five_hour_rate_limit, None);
        assert_eq!((p.state, p.new_admissions), (State::Calibrating, 1));
        r.burn_deadline_at = Some(r.observed_at + Duration::hours(20));
        let p = run(&mut h, r);
        assert_eq!(p.allowed_rate_pct_per_hr, Some(2.7));
        assert_eq!(p.meter_reset_at, Some(r.weekly.reset_at));
        r.burn_deadline_at = Some(r.weekly.reset_at + Duration::hours(10));
        assert_eq!(run(&mut h, r).effective_reset_at, Some(r.weekly.reset_at));
        r.burn_deadline_at = Some(r.observed_at);
        assert_eq!(run(&mut h, r).state, State::Hold);
        r.burn_deadline_at = None;
        r.five_hour = ShortWindow::Active {
            window: Window {
                used_pct: 72.0,
                reserved_pct: 4.0,
                configured_cap: 81.0,
                reset_at: r.observed_at + Duration::hours(4),
            },
            reserve_pct: 20.0,
            k: Some(2.0),
        };
        let p = run(&mut History::default(), r);
        assert_eq!(p.five_hour_budget_pct, Some(4.0));
        assert_eq!(p.five_hour_rate_limit, Some(0.5));
        assert!(p.reason_codes.contains(&"five_hour_binding".into()));
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<BurnPlan>(&json).unwrap(), p);
    }

    #[test]
    fn pacing_invalid_stale_expired_or_mismatched_readings_hold() {
        let mut r = reading();
        let mut history = History::default();
        let run = |h: &mut History, now, r| h.plan(now, r, demand(&[host()], 0));
        let now = r.observed_at;
        assert_eq!(
            run(&mut history, now + Duration::hours(2), r).state,
            State::Hold
        );
        assert_eq!(
            run(
                &mut history,
                now,
                Reading {
                    five_hour: ShortWindow::Unknown,
                    ..r
                }
            )
            .state,
            State::Hold
        );
        assert_eq!(run(&mut history, now, r).state, State::Calibrating);
        r.weekly.reset_at += Duration::hours(1);
        assert_eq!(run(&mut history, now, r).state, State::Hold);
        r.weekly.reset_at = now;
        assert_eq!(run(&mut history, now, r).state, State::Hold);
        r.weekly.used_pct = f64::NAN;
        assert_eq!(run(&mut history, now, r).state, State::Hold);
    }

    #[test]
    fn pacing_hysteresis_counts_distinct_samples_and_uses_worker_hours() {
        let mut r = reading();
        let mut history = History::default();
        let run = |h: &mut History, r: Reading, active| {
            h.plan(r.observed_at, r, demand(&[host()], active))
        };
        assert_eq!(run(&mut history, r, 1).new_admissions, 0);
        r.observed_at += Duration::hours(1);
        r.weekly.used_pct += 0.25;
        for _ in 0..3 {
            let p = run(&mut history, r, 1);
            assert_eq!(p.state, State::Maintain);
            assert_eq!(p.observed_pct_per_worker_hr, Some(0.25));
            assert_eq!(p.target_concurrent_workers, 4);
        }
        r.observed_at += Duration::hours(1);
        r.weekly.used_pct += 0.25;
        let p = run(&mut history, r, 1);
        assert_eq!((p.state, p.new_admissions), (State::Burn, 1));
        assert_eq!(run(&mut history, r, 2).new_admissions, 0);
        for expected in [State::Maintain, State::StepDown] {
            r.observed_at += Duration::hours(1);
            r.weekly.used_pct += 2.0;
            let p = run(&mut history, r, 2);
            assert_eq!(p.state, expected);
            assert_eq!(
                p.next_concurrent_workers,
                if expected == State::StepDown { 1 } else { 2 }
            );
            assert_eq!(p.new_admissions, 0);
        }
    }

    #[test]
    fn pacing_host_limits_leave_light_tasks_independent() {
        let r = reading();
        let mut h = host();
        h.active_heavy = 2;
        let plan = |h: Host| History::default().plan(r.observed_at, r, demand(&[h], 0));
        let p = plan(h.clone());
        assert_eq!((p.heavy_build_slots, p.light_swarm_slots), (0, 1));
        h.cpu_pct = Some(94.0);
        assert_eq!(plan(h.clone()).state, State::Hold);
        h.cpu_limit_pct = 95.0;
        assert_eq!(plan(h.clone()).new_admissions, 1);
        h.ram_pct = Some(86.0);
        assert_eq!(plan(h.clone()).new_admissions, 0);
        h.ram_pct = Some(91.0);
        assert!(plan(h).hosts[0].stop_heavy);
    }
}
