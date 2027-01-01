//! Pair only accepted account observations with the local boot clock.
use super::*;
use fw_core::boot_clock::ClockReading;
use fw_core::maximize_usage::DEFAULT_MAX_TELEMETRY_AGE_S;

#[derive(Clone, Default)]
pub(super) struct AccountHistory {
    identity: Value,
    pub(super) history: History,
    anchor: Option<ClockReading>,
    // Replaying the observation that cleared peer dirtiness cannot grant a probe.
    peer_baseline: Option<DateTime<Utc>>,
}

impl AccountHistory {
    pub(super) fn select(&mut self, identity: Value) {
        if self.identity != identity {
            self.identity = identity;
            self.history = History::default();
            self.anchor = None;
            self.peer_baseline = None;
        }
    }

    pub(super) fn has_baseline(&self) -> bool {
        self.anchor.is_some()
    }

    pub(super) fn note_peer_settlement(&mut self, observed: DateTime<Utc>) {
        self.anchor = None;
        self.peer_baseline = Some(self.peer_baseline.map_or(observed, |prev| prev.max(observed)));
    }

    fn valid_interval(&self, observed: DateTime<Utc>, clock: PollClock) -> bool {
        let (Some(previous), Some(anchor)) = (self.history.observed_at(), self.anchor) else {
            return false;
        };
        let max_ms = (DEFAULT_MAX_TELEMETRY_AGE_S * 1000.0) as u64;
        let observed_ms = (observed - previous).num_milliseconds();
        observed > previous
            && observed_ms <= max_ms as i64
            && clock.now.boot_ms > anchor.boot_ms
            && clock.now.boot_ms - anchor.boot_ms <= max_ms
            // Meter delivery and planning are asynchronous. Only compare
            // wall and boot times sampled together by the daemon.
            && clock.continuous_since(previous.timestamp_millis(), anchor)
    }

    pub(super) fn plan(
        &mut self,
        now: DateTime<Utc>,
        r: Reading,
        mut demand: Demand<'_>,
        clock: PollClock,
        shared: bool,
    ) -> BurnPlan {
        let before = self.history.observed_at();
        let valid = self.valid_interval(r.observed_at, clock);
        if shared || !valid {
            demand.worker_hours = None;
        }
        // Preserve initial calibration and retries of an unspent sample, but
        // never complete a low-burn streak across a broken interval.
        let continuous = match before {
            None => clock.continuous_since(r.observed_at.timestamp_millis(), clock.now),
            Some(at) if at == r.observed_at => self
                .anchor
                .is_some_and(|anchor| clock.continuous_since(at.timestamp_millis(), anchor)),
            Some(_) => valid,
        };
        let allow_increase = continuous && !shared && self.peer_baseline < Some(r.observed_at);
        let plan = self
            .history
            .plan_with_admission(now, r, demand, allow_increase);
        if self.history.observed_at() > before {
            // Discard a discontinuous interval. The next distinct good sample
            // becomes a baseline, never a delta across the discontinuity.
            self.anchor =
                (clock.now.boot_ms != 0 && (self.anchor.is_none() || valid)).then_some(clock.now);
            self.peer_baseline = shared.then_some(r.observed_at);
        }
        plan
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use fw_core::boot_clock::{BootClock, FakeBootClock};

    const WALL: i64 = 1_800_000_000_000;
    const BOOT: u64 = 60_000;

    fn sample(
        account: &mut AccountHistory,
        clock: impl Into<PollClock>,
        observed_ms: i64,
        used: f64,
        shared: bool,
        active: usize,
    ) -> BurnPlan {
        let clock = clock.into();
        let at = DateTime::from_timestamp_millis(WALL + observed_ms).unwrap();
        let r = Reading {
            observed_at: at,
            weekly: Window {
                used_pct: used,
                reset_at: DateTime::from_timestamp_millis(WALL).unwrap() + Duration::hours(2),
                configured_cap: 85.,
                reserved_pct: None,
            },
            authorized_cap: 85.,
            five_hour: ShortWindow::WeeklyOnly,
            burn_deadline_at: None,
        };
        let host = Host {
            id: LOCAL_POOL.into(),
            ram_pct: Some(30.),
            cpu_pct: Some(20.),
            cpu_limit_pct: 90.,
            streams: 4,
            active_heavy: 0,
            max_heavy: 2,
        };
        let demand = Demand {
            active,
            tasks: &[Task::LocalLight],
            stream_capacity: 4,
            hosts: &[host],
            worker_hours: Some(0.25),
        };
        account.plan(
            DateTime::from_timestamp_millis(clock.now.wall_ms).unwrap(),
            r,
            demand,
            clock,
            shared,
        )
    }

    #[test]
    fn variable_planning_delays_learn_a_rate_and_admit_one_more_worker() {
        let mut account = AccountHistory::default();
        let clock = FakeBootClock::new(BOOT, WALL);
        let mut polls = PollClock::from(clock.reading());
        for (observed, delay, used) in [
            (0, 5_000, 10.),
            (60_000, 20_000, 11.),
            (120_000, 40_000, 12.),
        ] {
            clock.advance((WALL + observed - clock.wall_ms()) as u64);
            polls.observe(clock.reading());
            clock.advance(delay);
            polls.observe(clock.reading());
            let plan = sample(&mut account, polls, observed, used, false, 1);
            assert_eq!(
                plan.observed_pct_per_worker_hr,
                (observed > 0).then_some(4.)
            );
            assert_eq!(plan.new_admissions, usize::from(observed == 120_000));
            assert_eq!(plan.next_concurrent_workers, 1 + plan.new_admissions);
        }
    }

    #[test]
    fn trained_rate_cannot_complete_a_low_burn_streak_across_a_clock_step() {
        let mut account = AccountHistory::default();
        let clock = FakeBootClock::new(BOOT, WALL);
        sample(&mut account, clock.reading(), 0, 10., false, 1);
        clock.advance(1_000);
        let trained = sample(&mut account, clock.reading(), 1_000, 11., false, 1);
        assert_eq!(trained.observed_pct_per_worker_hr, Some(4.));
        assert_eq!(trained.new_admissions, 0);
        clock.advance(1_000);
        let clean = sample(&mut account.clone(), clock.reading(), 2_000, 12., false, 1);
        assert_eq!(clean.new_admissions, 1);
        clock.step_wall(2_001);
        let stepped = sample(&mut account, clock.reading(), 4_001, 12., false, 1);
        assert_eq!(stepped.observed_pct_per_worker_hr, Some(4.));
        assert_eq!(stepped.new_admissions, 0);
        assert_eq!(stepped.next_concurrent_workers, 1);
    }

    #[test]
    fn step_between_observation_and_first_plan_invalidates_the_next_delta() {
        let mut account = AccountHistory::default();
        let clock = FakeBootClock::new(BOOT, WALL);
        let mut polls = PollClock::from(clock.reading());
        clock.step_wall(2_001);
        polls.observe(clock.reading());
        sample(&mut account, polls, 0, 10., false, 1);
        assert!(account.has_baseline());
        clock.advance(1_000);
        polls.observe(clock.reading());
        let next = sample(&mut account, polls, 3_001, 11., false, 1);
        assert_eq!(next.observed_pct_per_worker_hr, None);
        assert!(!account.has_baseline());
    }

    #[test]
    fn intervening_polls_fence_a_step_even_if_the_clock_returns_before_planning() {
        let mut account = AccountHistory::default();
        let clock = FakeBootClock::new(BOOT, WALL);
        let mut polls = PollClock::from(clock.reading());
        sample(&mut account, polls, 0, 10., false, 1);
        clock.advance(1_000);
        clock.step_wall(3_000);
        polls.observe(clock.reading());
        clock.advance(1_000);
        clock.step_wall(-3_000);
        polls.observe(clock.reading());
        clock.advance(8_000);
        polls.observe(clock.reading());
        let crossed = sample(&mut account, polls, 10_000, 20., false, 1);
        assert_eq!(crossed.observed_pct_per_worker_hr, None);
        assert_eq!(crossed.new_admissions, 0);
        assert!(!account.has_baseline());
        clock.advance(1_000);
        polls.observe(clock.reading());
        sample(&mut account, polls, 11_000, 21., false, 1);
        clock.advance(1_000);
        polls.observe(clock.reading());
        let clean = sample(&mut account, polls, 12_000, 22., false, 1);
        assert_eq!(clean.observed_pct_per_worker_hr, Some(4.));
    }

    #[test]
    fn switching_accounts_clears_the_peer_probe_fence() {
        let mut account = AccountHistory::default();
        let clock = FakeBootClock::new(BOOT, WALL);
        sample(&mut account, clock.reading(), 0, 10., true, 0);
        account.select(json!(["new-account"]));
        let probe = sample(&mut account, clock.reading(), 0, 10., false, 0);
        assert_eq!(probe.new_admissions, 1);
    }

    #[test]
    fn w18_worker_clock_rejects_bad_intervals_and_restarts_from_a_clean_baseline() {
        for (boot_ms, wall_ms, observed) in [
            (0, 10_000, 10_000),
            (BOOT - 1, 10_000, 10_000),
            (BOOT, 1_000, 1_000),
            (BOOT + 10_000, 12_001, 10_000),
            (BOOT + 10_000, 7_999, 7_999),
            (BOOT + 1_800_001, 1_800_001, 1_800_000),
            (BOOT + 1_800_000, 1_800_001, 1_800_001),
        ] {
            let mut account = AccountHistory::default();
            let start = FakeBootClock::new(BOOT, WALL);
            sample(&mut account, start.reading(), 0, 10., false, 1);
            let clock = FakeBootClock::new(boot_ms, WALL + wall_ms);
            let bad = sample(&mut account, clock.reading(), observed, 30., false, 1);
            assert_eq!(bad.observed_pct_per_worker_hr, None);
            assert_eq!(account.anchor, None);
            clock.advance(1_000);
            sample(&mut account, clock.reading(), observed, 30., false, 1);
            assert_eq!(account.anchor, None);
            clock.advance(10_000);
            let base = sample(
                &mut account,
                clock.reading(),
                wall_ms + 11_000,
                40.,
                false,
                1,
            );
            assert_eq!(base.observed_pct_per_worker_hr, None);
            clock.advance(10_000);
            let next = sample(
                &mut account,
                clock.reading(),
                wall_ms + 21_000,
                41.,
                false,
                1,
            );
            assert_eq!(next.observed_pct_per_worker_hr, Some(4.));
        }
    }

    #[test]
    fn w18_worker_clock_boundaries_and_cloned_alternatives_preserve_the_anchor() {
        for step in [-2_000, 0, 2_000] {
            let clock = FakeBootClock::new(BOOT, WALL);
            let mut account = AccountHistory::default();
            let start = clock.reading();
            sample(&mut account, start, 0, 10., false, 1);
            clock.advance(1_800_000);
            clock.step_wall(step);
            let at = 1_800_000 + step.min(0);
            let alternative = sample(&mut account.clone(), clock.reading(), at, 11., false, 1);
            assert_eq!(account.anchor, Some(start));
            let real = sample(&mut account, clock.reading(), at, 11., false, 1);
            assert_eq!(alternative, real);
            assert_eq!(real.observed_pct_per_worker_hr, Some(4.));
            let anchor = account.anchor;
            clock.advance(1_000);
            sample(&mut account, clock.reading(), at, 11., false, 1);
            sample(&mut account, clock.reading(), at - 1, 10., false, 1);
            assert_eq!(account.anchor, anchor);
            account.select(json!(["new-account"]));
            assert_eq!(account.anchor, None);
            assert_eq!(account.history.observed_at(), None);
        }
    }

    #[test]
    fn w18_peer_attribution_keeps_rates_and_requires_two_clean_samples_for_an_increase() {
        let mut account = AccountHistory::default();
        let mut run = |ms, used, shared| {
            let clock = ClockReading {
                boot_ms: BOOT + ms as u64,
                wall_ms: WALL + ms,
            };
            sample(&mut account, clock, ms, used, shared, 1)
        };
        run(0, 10., false);
        assert_eq!(run(1_000, 11., false).observed_pct_per_worker_hr, Some(4.));
        assert_eq!(run(2_000, 12., false).new_admissions, 1);
        // Pending, final settlement, and a replay of that baseline.
        for plan in [
            run(2_000, 12., true),
            run(3_000, 30., true),
            run(4_000, 40., true),
            run(4_000, 40., false),
        ] {
            assert_eq!(plan.observed_pct_per_worker_hr, Some(4.));
            assert_eq!(plan.new_admissions, 0);
            assert_eq!(plan.next_concurrent_workers, 1);
        }
        assert_eq!(run(5_000, 41., false).new_admissions, 0);
        assert_eq!(run(6_000, 42., false).new_admissions, 1);
    }

    #[test]
    fn w18_peer_attribution_blocks_probe_on_settlement_and_replay_but_allows_reduction() {
        let mut account = AccountHistory::default();
        let clock = FakeBootClock::new(BOOT, WALL);
        let down = sample(&mut account, clock.reading(), 0, 10., true, 2);
        assert_eq!(
            (down.state, down.next_concurrent_workers),
            (State::StepDown, 1)
        );
        clock.advance(1_000);
        for shared in [true, false] {
            let base = sample(&mut account, clock.reading(), 1_000, 25., shared, 0);
            assert_eq!(base.new_admissions, 0);
            assert_eq!(base.observed_pct_per_worker_hr, None);
        }
        clock.advance(1_000);
        assert_eq!(
            sample(&mut account, clock.reading(), 2_000, 25., false, 0).new_admissions,
            1
        );
    }
}
