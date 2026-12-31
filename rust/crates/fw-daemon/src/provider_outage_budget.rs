//! Pure decision core for replaying work that failed on a provider outage (HTTP 5xx/529).
//!
//! A *budget* bounds the replays of one failed turn or delegate. A *breaker* paces every automatic
//! replay on one provider route. No I/O and no clock reads: callers pass `now_ms`.
#![forbid(unsafe_code)]

use sha2::{Digest, Sha256};

/// Longest one failed turn stays eligible for replay, counted from its first failure.
pub const OUTAGE_WINDOW_MS: i64 = 3_600_000;
/// Replays allowed for one failed turn.
pub const MAX_OUTAGE_REPLAYS: u32 = 7;
/// Wait before each replay, before jitter.
pub const OUTAGE_BACKOFF_MS: [i64; MAX_OUTAGE_REPLAYS as usize] =
    [30_000, 60_000, 120_000, 240_000, 480_000, 900_000, 900_000];
/// Consecutive outages on one route that open its breaker.
pub const BREAKER_OPEN_AFTER_FAILURES: u32 = 2;
/// Longest one probe may keep other replays on its route waiting.
pub const PROBE_LEASE_MS: i64 = 600_000;
/// Longest a delegate waits for a provider before its failure is delivered.
pub const DELEGATE_OUTAGE_MAX_WAIT_MS: i64 = 900_000;
const JITTER_DIVISOR: i64 = 10;
/// How far ahead of `now_ms` a saved failure may be and still count. Two daemons read the
/// clock before they take the store lock, so saved times can be slightly out of order.
/// Anything later means the clock moved back.
const CLOCK_ORDER_TOLERANCE_MS: i64 = 5_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Budget {
    pub first_failure_at_ms: i64,
    /// Replays charged so far. Each is charged before its wait starts.
    pub attempts_used: u32,
    pub next_attempt_at_ms: Option<i64>,
    pub parked: bool,
    pub deadline_at_ms: i64,
}

impl Budget {
    /// The budget with its remaining replays given up.
    #[must_use]
    pub fn park(mut self) -> Self {
        self.parked = true;
        self.next_attempt_at_ms = None;
        self
    }
}

fn backoff_ms(index: u32) -> i64 {
    let index = usize::try_from(index).unwrap_or(usize::MAX);
    OUTAGE_BACKOFF_MS[index.min(OUTAGE_BACKOFF_MS.len() - 1)]
}

/// Up to 10% of `wait_ms`. The same scope and attempt always get the same jitter.
fn jitter_ms(scope_id: &str, attempt: u32, wait_ms: i64) -> i64 {
    let hash = Sha256::digest(format!("{scope_id}:{attempt}"));
    let seed = i64::from(u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]]));
    seed % (wait_ms / JITTER_DIVISOR + 1)
}

/// Charge one replay for a failure at `now_ms`, or park the budget when none is left.
/// `retry_after_ms` can lengthen the wait but never shorten it.
#[must_use]
pub fn charge(
    previous: Option<&Budget>,
    scope_id: &str,
    retry_after_ms: Option<i64>,
    max_wait_ms: i64,
    now_ms: i64,
) -> Budget {
    let mut budget = previous.cloned().unwrap_or(Budget {
        first_failure_at_ms: now_ms,
        attempts_used: 0,
        next_attempt_at_ms: None,
        parked: false,
        deadline_at_ms: now_ms.saturating_add(max_wait_ms.clamp(0, OUTAGE_WINDOW_MS)),
    });
    if budget.parked || budget.attempts_used >= MAX_OUTAGE_REPLAYS {
        return budget.park();
    }
    // A clock that moved back must not stretch the wait past its maximum.
    budget.deadline_at_ms =
        budget.deadline_at_ms.min(now_ms.saturating_add(max_wait_ms.clamp(0, OUTAGE_WINDOW_MS)));
    let base = backoff_ms(budget.attempts_used);
    let wait = base
        .saturating_add(jitter_ms(scope_id, budget.attempts_used, base))
        .max(retry_after_ms.unwrap_or(0));
    let next = now_ms.saturating_add(wait);
    if next > budget.deadline_at_ms {
        return budget.park();
    }
    budget.attempts_used += 1;
    budget.next_attempt_at_ms = Some(next);
    budget
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Breaker {
    pub failures: u32,
    pub open_until_ms: Option<i64>,
    /// Set while one replay probes a route whose breaker was open.
    pub probe_until_ms: Option<i64>,
    pub last_failure_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Allow,
    /// Ask again at this time.
    Wait(i64),
    /// No replay is left.
    Parked,
}

/// Whether a breaker was saved under a clock that has since moved back.
fn from_the_future(breaker: &Breaker, now_ms: i64) -> bool {
    breaker.last_failure_at_ms > now_ms.saturating_add(CLOCK_ORDER_TOLERANCE_MS)
}

/// Record an outage on a route. Failures older than the outage window, or saved before the
/// clock moved back, no longer count.
#[must_use]
pub fn breaker_failed(previous: Option<&Breaker>, now_ms: i64) -> Breaker {
    let earlier = previous
        .filter(|b| !from_the_future(b, now_ms))
        .filter(|b| now_ms.saturating_sub(b.last_failure_at_ms) <= OUTAGE_WINDOW_MS)
        .map_or(0, |b| b.failures);
    let failures = earlier.saturating_add(1);
    Breaker {
        failures,
        open_until_ms: (failures >= BREAKER_OPEN_AFTER_FAILURES)
            .then(|| now_ms.saturating_add(backoff_ms(failures - 1))),
        probe_until_ms: None,
        last_failure_at_ms: now_ms,
    }
}

/// Decide whether an automatic replay may start on a route. The returned breaker, if any,
/// must be stored before the replay starts: it holds the probe lease. After the clock moved
/// back, a saved wait no longer applies and the next replay probes the route.
#[must_use]
pub fn breaker_admit(breaker: Option<&Breaker>, now_ms: i64) -> (Admission, Option<Breaker>) {
    let Some(breaker) = breaker else {
        return (Admission::Allow, None);
    };
    let Some(open_until) = breaker.open_until_ms else {
        return (Admission::Allow, None);
    };
    if open_until > now_ms && !from_the_future(breaker, now_ms) {
        return (Admission::Wait(open_until), None);
    }
    let lease_end = now_ms.saturating_add(PROBE_LEASE_MS);
    // A lease that ends later than a new one would was taken before the clock moved back.
    let latest_lease_end = lease_end.saturating_add(CLOCK_ORDER_TOLERANCE_MS);
    if let Some(until) =
        breaker.probe_until_ms.filter(|until| *until > now_ms && *until <= latest_lease_end)
    {
        return (Admission::Wait(until), None);
    }
    let probe = Breaker {
        probe_until_ms: Some(lease_end),
        ..breaker.clone()
    };
    (Admission::Allow, Some(probe))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_792_411_200_000;

    #[test]
    fn every_replay_is_charged_with_growing_bounded_waits() {
        let mut budget = None;
        let mut now = NOW;
        // All seven waits, with the most jitter, end about 50 minutes in.
        for (index, base) in OUTAGE_BACKOFF_MS.iter().enumerate() {
            let next = charge(budget.as_ref(), "thread:a", None, OUTAGE_WINDOW_MS, now);
            let wait = next.next_attempt_at_ms.unwrap() - now;
            assert!((*base..=base + base / 10).contains(&wait), "{index}: {wait}");
            assert_eq!(next.attempts_used as usize, index + 1);
            assert_eq!(next.first_failure_at_ms, NOW);
            now = next.next_attempt_at_ms.unwrap();
            budget = Some(next);
        }
        let eighth = charge(budget.as_ref(), "thread:a", None, OUTAGE_WINDOW_MS, now);
        assert!(eighth.parked && now < NOW + OUTAGE_WINDOW_MS);
        assert_eq!((eighth.attempts_used, eighth.next_attempt_at_ms), (MAX_OUTAGE_REPLAYS, None));
    }

    #[test]
    fn exhausted_replays_park_even_inside_the_window() {
        let used = Budget {
            first_failure_at_ms: NOW,
            attempts_used: MAX_OUTAGE_REPLAYS,
            next_attempt_at_ms: Some(NOW + 1),
            parked: false,
            deadline_at_ms: NOW + OUTAGE_WINDOW_MS,
        };
        let parked = charge(Some(&used), "s", None, OUTAGE_WINDOW_MS, NOW + 1);
        assert!(parked.parked && parked.next_attempt_at_ms.is_none());
        assert_eq!(charge(Some(&parked), "s", None, OUTAGE_WINDOW_MS, NOW + 2), parked);
    }

    #[test]
    fn retry_after_lengthens_and_never_shortens() {
        let plain = charge(None, "s", None, OUTAGE_WINDOW_MS, NOW);
        assert_eq!(charge(None, "s", Some(1_000), OUTAGE_WINDOW_MS, NOW), plain);
        assert_eq!(charge(None, "s", Some(-5), OUTAGE_WINDOW_MS, NOW), plain);
        let longer = charge(None, "s", Some(300_000), OUTAGE_WINDOW_MS, NOW);
        assert_eq!(longer.next_attempt_at_ms, Some(NOW + 300_000));
        assert!(charge(None, "s", Some(i64::MAX), OUTAGE_WINDOW_MS, NOW).parked);
    }

    #[test]
    fn jitter_is_deterministic_and_separates_scopes() {
        let next = |scope| charge(None, scope, None, OUTAGE_WINDOW_MS, NOW).next_attempt_at_ms;
        assert_eq!(next("a"), next("a"));
        assert!(["b", "c", "d"].iter().any(|scope| next(scope) != next("a")));
    }

    #[test]
    fn a_delegate_stops_at_its_shorter_wait() {
        let first = charge(None, "d", None, DELEGATE_OUTAGE_MAX_WAIT_MS, NOW);
        assert_eq!(first.deadline_at_ms, NOW + DELEGATE_OUTAGE_MAX_WAIT_MS);
        let late = NOW + DELEGATE_OUTAGE_MAX_WAIT_MS - 1_000;
        assert!(charge(Some(&first), "d", None, DELEGATE_OUTAGE_MAX_WAIT_MS, late).parked);
        // A longer wait never extends past the outage window.
        assert_eq!(charge(None, "d", None, i64::MAX, NOW).deadline_at_ms, NOW + OUTAGE_WINDOW_MS);
    }

    #[test]
    fn breaker_opens_on_the_second_failure_then_leases_one_probe() {
        let one = breaker_failed(None, NOW);
        assert_eq!(breaker_admit(Some(&one), NOW), (Admission::Allow, None));
        let two = breaker_failed(Some(&one), NOW);
        let open_until = NOW + OUTAGE_BACKOFF_MS[1];
        assert_eq!(breaker_admit(Some(&two), NOW), (Admission::Wait(open_until), None));
        let (admission, probing) = breaker_admit(Some(&two), open_until);
        assert_eq!(admission, Admission::Allow);
        let probing = probing.unwrap();
        let lease_end = open_until + PROBE_LEASE_MS;
        assert_eq!(breaker_admit(Some(&probing), open_until + 1), (Admission::Wait(lease_end), None));
        // An abandoned probe cannot hold the route forever.
        assert_eq!(breaker_admit(Some(&probing), lease_end).0, Admission::Allow);
        let three = breaker_failed(Some(&probing), open_until);
        assert_eq!(three.probe_until_ms, None);
        assert_eq!(three.open_until_ms, Some(open_until + OUTAGE_BACKOFF_MS[2]));
    }

    #[test]
    fn a_clock_set_back_neither_trips_nor_sticks_the_breaker() {
        let back = NOW - OUTAGE_WINDOW_MS;
        let one = breaker_failed(None, NOW);
        let fresh = breaker_failed(Some(&one), back);
        assert_eq!((fresh.failures, fresh.open_until_ms), (1, None));
        assert_eq!(fresh.last_failure_at_ms, back);

        // An open breaker saved under the later clock lets one probe through, then waits
        // for that probe's own lease.
        let open = breaker_failed(Some(&one), NOW);
        let (admission, probing) = breaker_admit(Some(&open), back);
        assert_eq!(admission, Admission::Allow);
        let probing = probing.unwrap();
        let lease_end = back + PROBE_LEASE_MS;
        assert_eq!(breaker_admit(Some(&probing), back + 1), (Admission::Wait(lease_end), None));

        // So does a probe lease taken under the later clock.
        let leased = Breaker { probe_until_ms: Some(NOW + PROBE_LEASE_MS), ..open };
        assert_eq!(breaker_admit(Some(&leased), back).0, Admission::Allow);
        let _ = breaker_admit(Some(&leased), i64::MAX);
        let _ = breaker_admit(Some(&leased), i64::MIN);
    }

    #[test]
    fn failures_saved_slightly_out_of_order_still_open_the_breaker() {
        let one = breaker_failed(None, NOW + 5);
        let two = breaker_failed(Some(&one), NOW);
        assert_eq!(two.failures, BREAKER_OPEN_AFTER_FAILURES);
        assert!(matches!(breaker_admit(Some(&two), NOW).0, Admission::Wait(_)));
    }

    #[test]
    fn a_clock_set_back_does_not_stretch_a_budget() {
        let first = charge(None, "s", None, OUTAGE_WINDOW_MS, NOW);
        let back = NOW - 10 * OUTAGE_WINDOW_MS;
        let next = charge(Some(&first), "s", None, OUTAGE_WINDOW_MS, back);
        assert_eq!(next.deadline_at_ms, back + OUTAGE_WINDOW_MS);
        assert_eq!(next.attempts_used, 2);
    }

    #[test]
    fn stale_breaker_failures_do_not_count() {
        let one = breaker_failed(None, NOW);
        let later = breaker_failed(Some(&one), NOW + OUTAGE_WINDOW_MS + 1);
        assert_eq!((later.failures, later.open_until_ms), (1, None));
    }
}
