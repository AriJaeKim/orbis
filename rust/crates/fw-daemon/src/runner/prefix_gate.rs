//! Spaces out delegate launches that share a provider route.
//!
//! The first launch writes the provider's prompt cache. One that starts a moment later can
//! read it, where two at the same time would both pay for the full prefix.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Highest `prefix_stagger_ms` a person can set.
pub(crate) const MAX_PREFIX_STAGGER_MS: u64 = 30_000;

#[derive(Debug, Default)]
pub(super) struct PrefixGate {
    /// Earliest next launch for each route.
    next: Mutex<HashMap<String, Instant>>,
}

impl PrefixGate {
    /// Claims the route's next launch time and returns how long to wait for it.
    /// Other routes are never delayed.
    pub(super) fn claim(&self, route: &str, stagger: Duration, now: Instant) -> Duration {
        if stagger.is_zero() {
            return Duration::ZERO;
        }
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        next.retain(|_, at| *at > now);
        let at = next.get(route).copied().unwrap_or(now);
        next.insert(route.to_owned(), at + stagger);
        at - now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAGGER: Duration = Duration::from_secs(2);

    #[test]
    fn launches_on_one_route_are_spaced_and_other_routes_are_not() {
        let gate = PrefixGate::default();
        let now = Instant::now();
        assert_eq!(gate.claim("claude|a", STAGGER, now), Duration::ZERO);
        assert_eq!(gate.claim("claude|a", STAGGER, now), STAGGER);
        assert_eq!(gate.claim("claude|a", STAGGER, now), STAGGER * 2);
        assert_eq!(gate.claim("claude|b", STAGGER, now), Duration::ZERO);
        assert_eq!(gate.claim("codex|a", STAGGER, now), Duration::ZERO);
    }

    #[test]
    fn a_quiet_route_starts_at_once_and_is_forgotten() {
        let gate = PrefixGate::default();
        let now = Instant::now();
        gate.claim("a", STAGGER, now);
        assert_eq!(gate.claim("a", STAGGER, now + Duration::from_millis(500)), Duration::from_millis(1500));
        assert_eq!(gate.claim("b", STAGGER, now + STAGGER * 2), Duration::ZERO);
        assert_eq!(gate.next.lock().unwrap().len(), 1);
        assert_eq!(gate.claim("a", STAGGER, now + STAGGER * 2), Duration::ZERO);
    }

    #[test]
    fn zero_turns_the_gate_off() {
        let gate = PrefixGate::default();
        let now = Instant::now();
        assert_eq!(gate.claim("a", Duration::ZERO, now), Duration::ZERO);
        assert_eq!(gate.claim("a", Duration::ZERO, now), Duration::ZERO);
        assert!(gate.next.lock().unwrap().is_empty());
    }
}
