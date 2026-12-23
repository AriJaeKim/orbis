//! Per-host CPU and RAM limits for new work, saved under `slot_refill.host_guards`.
#![forbid(unsafe_code)]

use crate::slot_refill::{SlotRefill, SlotRefillPolicy};
use serde::{Deserialize, Serialize};

pub const MAX_HOST_GUARDS: usize = 64;
pub const MAX_HOST_BYTES: usize = 253;
/// Matches every host that has no guard of its own.
pub const ANY_HOST: &str = "*";
const CPU_GUARD_PCT: std::ops::RangeInclusive<u8> = 10..=100;
const RAM_GUARD_PCT: std::ops::RangeInclusive<u8> = 10..=95;

/// Saved values tolerate future fields. The toggles route rejects unknown ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostGuard {
    /// A computer name, linked host name, `local`, or [`ANY_HOST`].
    pub host: String,
    /// None uses the [`ANY_HOST`] guard, then the existing limit.
    #[serde(default)]
    pub max_cpu_pct: Option<u8>,
    #[serde(default)]
    pub max_ram_pct: Option<u8>,
}

/// Limits that replace the existing ones for one host.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HostLimits {
    pub max_cpu_pct: Option<u8>,
    pub max_ram_pct: Option<u8>,
}

pub fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= MAX_HOST_BYTES
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Compare a saved name with the names of one host, ignoring case. A name without
/// a dot also matches the first DNS label.
pub fn host_matches(want: &str, names: &[&str]) -> bool {
    let want = want.trim_end_matches('.');
    names.iter().any(|name| {
        let name = name.trim_end_matches('.');
        name.eq_ignore_ascii_case(want)
            || (!want.contains('.')
                && name
                    .split('.')
                    .next()
                    .is_some_and(|label| label.eq_ignore_ascii_case(want)))
    })
}

/// Validate a complete list. Host names must be unique.
pub fn valid_guards(guards: &[HostGuard]) -> bool {
    guards.len() <= MAX_HOST_GUARDS
        && guards.iter().enumerate().all(|(i, guard)| {
            (guard.host == ANY_HOST || valid_host(&guard.host))
                && (guard.max_cpu_pct.is_some() || guard.max_ram_pct.is_some())
                && guard.max_cpu_pct.is_none_or(|pct| CPU_GUARD_PCT.contains(&pct))
                && guard.max_ram_pct.is_none_or(|pct| RAM_GUARD_PCT.contains(&pct))
                && guards[..i]
                    .iter()
                    .all(|other| !other.host.eq_ignore_ascii_case(&guard.host))
        })
}

/// Limits for the host known by `names`. The most specific match wins, and each
/// limit it leaves out comes from the [`ANY_HOST`] guard.
pub fn limits_for(guards: &[HostGuard], names: &[&str]) -> HostLimits {
    let own = guards
        .iter()
        .filter(|guard| guard.host != ANY_HOST && host_matches(&guard.host, names))
        .max_by_key(|guard| guard.host.len());
    let any = guards.iter().find(|guard| guard.host == ANY_HOST);
    HostLimits {
        max_cpu_pct: own
            .and_then(|guard| guard.max_cpu_pct)
            .or_else(|| any.and_then(|guard| guard.max_cpu_pct)),
        max_ram_pct: own
            .and_then(|guard| guard.max_ram_pct)
            .or_else(|| any.and_then(|guard| guard.max_ram_pct)),
    }
}

impl SlotRefill {
    pub fn guards(&self) -> &[HostGuard] {
        self.host_guards.as_deref().unwrap_or_default()
    }

    /// Replace the limits with the guard for the computer known by `names`.
    pub fn guard_host(&self, policy: &mut SlotRefillPolicy, names: &[&str]) {
        let limits = limits_for(self.guards(), names);
        if let Some(pct) = limits.max_ram_pct {
            policy.max_ram_pct = pct.into();
        }
        if let Some(pct) = limits.max_cpu_pct {
            policy.max_cpu_pct = Some(pct.into());
            policy.require_known_cpu = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard(host: &str, cpu: Option<u8>, ram: Option<u8>) -> HostGuard {
        HostGuard { host: host.into(), max_cpu_pct: cpu, max_ram_pct: ram }
    }

    #[test]
    fn host_guard_prefers_the_specific_host_then_the_default() {
        let guards = [
            guard("*", Some(80), Some(85)),
            guard("tower", Some(90), None),
            guard("tower.example.ts.net", Some(95), Some(70)),
        ];
        let cpu = |names: &[&str]| limits_for(&guards, names).max_cpu_pct;
        assert_eq!(cpu(&["local", "TOWER"]), Some(90));
        assert_eq!(cpu(&["tower.example.ts.net."]), Some(95));
        assert_eq!(cpu(&["laptop"]), Some(80));
        assert_eq!(limits_for(&guards, &["Tower"]).max_ram_pct, Some(85));
        assert_eq!(limits_for(&guards[1..2], &["laptop"]), HostLimits::default());
    }

    #[test]
    fn host_guard_validation_rejects_bad_names_limits_and_duplicates() {
        assert!(valid_guards(&[guard("*", Some(100), None), guard("a-1", None, Some(95))]));
        for bad in [
            vec![guard("", Some(90), None)],
            vec![guard("a b", Some(90), None)],
            vec![guard("a", None, None)],
            vec![guard("a", Some(9), None)],
            vec![guard("a", Some(101), None)],
            vec![guard("a", None, Some(96))],
            vec![guard("a", Some(90), None), guard("A", Some(95), None)],
        ] {
            assert!(!valid_guards(&bad), "{bad:?}");
        }
    }

    #[test]
    fn host_guard_gates_this_computer_at_90_and_95_percent_cpu() {
        let refill = SlotRefill {
            host_guards: Some(vec![guard("tower", Some(90), None), guard("laptop", Some(95), Some(80))]),
            ..Default::default()
        };
        for (name, limit) in [("Tower", 90.0), ("laptop", 95.0)] {
            let mut policy = SlotRefillPolicy::default();
            refill.guard_host(&mut policy, &["local", name]);
            assert!(policy.allows_cpu(Some(limit - 0.1)), "{name}");
            assert!(!policy.allows_cpu(Some(limit)), "{name}");
            assert!(!policy.allows_cpu(None), "unknown CPU must hold {name}");
        }
        let mut other = SlotRefillPolicy::default();
        refill.guard_host(&mut other, &["local", "server"]);
        assert_eq!(other, SlotRefillPolicy::default());
        assert!(other.allows_cpu(None));
    }
}
