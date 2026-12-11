//! In-memory failover for one provider. Callers own auth files and clocks.
//! Register the exact bytes used for a probe and retain its selected key
//! through completion, so late responses cannot update a replacement profile.

use std::collections::HashMap;
use std::fmt;

use sha2::{Digest, Sha256};

use crate::{Meter, Provider};

/// Maximum delay accepted from a single cooldown response.
pub const MAX_COOLDOWN_S: u64 = 24 * 60 * 60;

#[derive(Clone, PartialEq, Eq)]
pub struct CredentialKey {
    provider: Provider,
    id: String,
    fingerprint: [u8; 32],
}

impl CredentialKey {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Check the caller's auth snapshot before dispatching a selected request.
    pub fn matches_auth(&self, contents: &[u8]) -> bool {
        self.fingerprint == <[u8; 32]>::from(Sha256::digest(contents))
    }
}

impl fmt::Debug for CredentialKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CredentialKey([redacted])")
    }
}

impl fmt::Display for CredentialKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CooldownReason {
    RateLimited,
    TemporarilyUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeadReason {
    Revoked,
    Invalid,
    BillingDisabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Healthy,
    Cooldown {
        until_epoch_s: u64,
        reason: CooldownReason,
    },
    StatusDead {
        reason: DeadReason,
    },
}

struct Profile {
    key: CredentialKey,
    dead: Option<DeadReason>,
    cooldowns: HashMap<String, (u64, CooldownReason)>,
    reading: Option<Meter>,
}

impl Profile {
    fn health(&self, model: &str, now: u64) -> Health {
        if let Some(reason) = self.dead {
            return Health::StatusDead { reason };
        }
        match self.cooldowns.get(model) {
            Some(&(until_epoch_s, reason)) if now < until_epoch_s => Health::Cooldown {
                until_epoch_s,
                reason,
            },
            _ => Health::Healthy,
        }
    }
}

/// Profiles retain registration order. Use stable, non-secret profile and model IDs.
pub struct CredentialPool {
    provider: Provider,
    profiles: Vec<Profile>,
    sticky: HashMap<String, String>,
}

impl fmt::Debug for CredentialPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialPool")
            .field("provider", &self.provider)
            .field("profiles", &self.profiles.len())
            .finish_non_exhaustive()
    }
}

impl fmt::Display for CredentialPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} ({} profiles)", self.provider, self.profiles.len())
    }
}

impl CredentialPool {
    pub fn new(provider: Provider) -> Self {
        Self {
            provider,
            profiles: Vec::new(),
            sticky: HashMap::new(),
        }
    }

    /// Re-registering identical bytes preserves health, including terminal failures.
    pub fn register(&mut self, id: &str, auth_file: &[u8]) -> CredentialKey {
        let key = CredentialKey {
            provider: self.provider,
            id: id.to_owned(),
            fingerprint: Sha256::digest(auth_file).into(),
        };
        let fresh = || Profile {
            key: key.clone(),
            dead: None,
            cooldowns: HashMap::new(),
            reading: None,
        };
        if let Some(profile) = self.profiles.iter_mut().find(|p| p.key.id == id) {
            if profile.key != key {
                *profile = fresh();
                self.sticky.retain(|_, owner| owner != id);
            }
        } else {
            self.profiles.push(fresh());
        }
        key
    }

    /// Forget a profile and its model preferences without reordering the others.
    pub fn unregister(&mut self, profile_id: &str) -> bool {
        let Some(index) = self.profiles.iter().position(|p| p.key.id == profile_id) else {
            return false;
        };
        self.profiles.remove(index);
        self.sticky.retain(|_, owner| owner != profile_id);
        true
    }

    /// Return no selection when every profile is cooling down or terminal.
    pub fn select(&mut self, model: &str, now_epoch_s: u64) -> Option<CredentialKey> {
        for profile in &mut self.profiles {
            profile
                .cooldowns
                .retain(|_, (until, _)| *until > now_epoch_s);
        }
        let eligible = |p: &Profile| p.health(model, now_epoch_s) == Health::Healthy;
        if let Some(id) = self.sticky.get(model)
            && let Some(profile) = self
                .profiles
                .iter()
                .find(|p| p.key.id == *id && eligible(p))
        {
            return Some(profile.key.clone());
        }
        let profile = self.profiles.iter().find(|p| eligible(p))?;
        self.sticky.insert(model.to_owned(), profile.key.id.clone());
        Some(profile.key.clone())
    }

    /// Earliest dispatch time for this model, or None without a nonterminal profile.
    pub fn next_eligible_at(&self, model: &str, now_epoch_s: u64) -> Option<u64> {
        self.profiles
            .iter()
            .filter_map(|p| match p.health(model, now_epoch_s) {
                Health::Healthy => Some(now_epoch_s),
                Health::Cooldown { until_epoch_s, .. } => Some(until_epoch_s),
                Health::StatusDead { .. } => None,
            })
            .min()
    }

    pub fn health(&self, key: &CredentialKey, model: &str, now_epoch_s: u64) -> Option<Health> {
        self.profiles
            .iter()
            .find(|p| p.key == *key)
            .map(|p| p.health(model, now_epoch_s))
    }

    // All callbacks reject stale keys and cannot revive a terminal profile.
    fn active(&mut self, key: &CredentialKey) -> Option<&mut Profile> {
        self.profiles
            .iter_mut()
            .find(|p| p.key == *key && p.dead.is_none())
    }

    /// Overlapping responses cannot shorten an existing cooldown.
    pub fn cooldown(
        &mut self,
        key: &CredentialKey,
        model: &str,
        now_epoch_s: u64,
        until_epoch_s: u64,
        reason: CooldownReason,
    ) -> bool {
        let Some(profile) = self.active(key) else {
            return false;
        };
        let until_epoch_s = until_epoch_s.min(now_epoch_s.saturating_add(MAX_COOLDOWN_S));
        let entry = profile
            .cooldowns
            .entry(model.to_owned())
            .or_insert((until_epoch_s, reason));
        if until_epoch_s > entry.0 {
            *entry = (until_epoch_s, reason);
        }
        true
    }

    pub fn mark_dead(&mut self, key: &CredentialKey, reason: DeadReason) -> bool {
        let Some(profile) = self.active(key) else {
            return false;
        };
        profile.dead = Some(reason);
        profile.reading = None;
        profile.cooldowns.clear();
        true
    }

    pub fn record(&mut self, key: &CredentialKey, reading: Meter) -> bool {
        if reading.provider != self.provider {
            return false;
        }
        let Some(profile) = self.active(key) else {
            return false;
        };
        profile.reading = Some(reading);
        true
    }

    pub fn reading(&self, key: &CredentialKey) -> Option<&Meter> {
        self.profiles
            .iter()
            .find(|p| p.key == *key)?
            .reading
            .as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MeterLimits;
    use CooldownReason::RateLimited;

    fn sample() -> Meter {
        Meter {
            provider: Provider::Codex,
            observed_at: 123456.0,
            limits: MeterLimits::Unmetered,
        }
    }

    #[test]
    fn excessive_deadline_is_capped_and_selection_recovers() {
        let mut pool = CredentialPool::new(Provider::Codex);
        let key = pool.register("a", b"one");
        for now in [123, u64::MAX - 1] {
            let deadline = now.saturating_add(MAX_COOLDOWN_S);
            assert!(pool.cooldown(&key, "x", now, u64::MAX, RateLimited));
            assert_eq!(pool.next_eligible_at("x", now), Some(deadline));
            assert_eq!(pool.select("x", deadline - 1), None);
            assert_eq!(pool.select("x", deadline), Some(key.clone()));
        }
    }

    #[test]
    fn unregister_forgets_only_the_removed_profiles_preferences() {
        let mut pool = CredentialPool::new(Provider::Codex);
        let a = pool.register("a", b"one");
        let b = pool.register("b", b"two");
        let c = pool.register("c", b"three");
        assert_eq!(pool.select("y", 0), Some(a.clone()));
        pool.cooldown(&a, "x", 0, 10, RateLimited);
        pool.cooldown(&b, "x", 0, 10, RateLimited);
        assert_eq!(pool.select("x", 1), Some(c.clone()));
        assert!(pool.unregister("a"));
        assert!(!pool.unregister("a"));
        assert!(!pool.record(&a, sample()));
        pool.register("a", b"new");
        assert_eq!(pool.select("y", 10), Some(b));
        assert_eq!(pool.select("x", 10), Some(c));
    }

    #[test]
    fn selection_prunes_expired_cooldowns_even_on_other_models_and_profiles() {
        let mut pool = CredentialPool::new(Provider::Codex);
        pool.register("a", b"one");
        let b = pool.register("b", b"two");
        pool.select("x", 0);
        pool.cooldown(&b, "y", 0, 10, RateLimited);
        pool.cooldown(&b, "z", 0, 20, RateLimited);
        pool.select("x", 10);
        assert_eq!(pool.profiles[1].cooldowns.len(), 1);
        assert_eq!(pool.profiles[1].cooldowns["z"], (20, RateLimited));
    }

    #[test]
    fn eligibility_uses_earliest_live_deadline_for_requested_model() {
        let mut pool = CredentialPool::new(Provider::Codex);
        assert_eq!(pool.next_eligible_at("x", 1), None);
        let a = pool.register("a", b"one");
        let b = pool.register("b", b"two");
        pool.cooldown(&a, "x", 1, 20, RateLimited);
        assert_eq!(pool.next_eligible_at("x", 2), Some(2));
        pool.cooldown(&b, "x", 2, 10, RateLimited);
        assert_eq!(pool.next_eligible_at("x", 3), Some(10));
        assert_eq!(pool.next_eligible_at("y", 3), Some(3));
        assert_eq!(pool.next_eligible_at("x", 11), Some(11));
        pool.mark_dead(&b, DeadReason::Invalid);
        assert_eq!(pool.next_eligible_at("x", 11), Some(20));
        pool.mark_dead(&a, DeadReason::Revoked);
        assert_eq!(pool.next_eligible_at("x", 11), None);
    }

    #[test]
    fn failover_is_model_local_and_sticks_after_recovery() {
        let mut pool = CredentialPool::new(Provider::Codex);
        let a = pool.register("a", b"one");
        let b = pool.register("b", b"two");
        assert_eq!(pool.select("x", 1).unwrap(), a);
        assert!(pool.cooldown(&a, "x", 1, 10, RateLimited));
        assert_eq!(pool.select("x", 2).unwrap(), b);
        assert_eq!(pool.select("y", 2).unwrap(), a);
        assert_eq!(pool.health(&a, "x", 10), Some(Health::Healthy));
        assert_eq!(pool.select("x", 11).unwrap(), b);
        assert!(pool.cooldown(&b, "x", 11, 20, RateLimited));
        assert_eq!(pool.select("x", 12).unwrap(), a);
    }

    #[test]
    fn exhausted_pool_waits_for_longest_applicable_deadline() {
        let mut pool = CredentialPool::new(Provider::Codex);
        assert_eq!(pool.select("x", 0), None);
        let key = pool.register("a", b"one");
        pool.cooldown(&key, "x", 0, 10, RateLimited);
        pool.cooldown(&key, "x", 0, 20, RateLimited);
        pool.cooldown(&key, "x", 0, 15, CooldownReason::TemporarilyUnavailable);
        assert_eq!(
            pool.health(&key, "x", 19),
            Some(Health::Cooldown {
                until_epoch_s: 20,
                reason: RateLimited
            })
        );
        assert_eq!(pool.select("x", 19), None);
        assert_eq!(pool.select("x", 20), Some(key));
    }

    #[test]
    fn status_dead_survives_refresh_and_late_callbacks_for_all_models() {
        for reason in [
            DeadReason::Revoked,
            DeadReason::Invalid,
            DeadReason::BillingDisabled,
        ] {
            let mut pool = CredentialPool::new(Provider::Codex);
            let a = pool.register("a", b"one");
            pool.select("x", 0);
            assert!(pool.record(&a, sample()));
            assert!(pool.mark_dead(&a, reason));
            assert_eq!(pool.register("a", b"one"), a);
            assert!(!pool.cooldown(&a, "x", 0, 10, RateLimited));
            assert!(!pool.record(&a, sample()));
            assert_eq!(pool.reading(&a), None);
            assert_eq!(
                pool.health(&a, "y", 99),
                Some(Health::StatusDead { reason })
            );
            assert_eq!(pool.select("x", u64::MAX), None);
            let b = pool.register("b", b"two");
            assert_eq!(pool.select("y", 100), Some(b));
            let replacement = pool.register("a", b"new");
            assert_eq!(pool.select("x", 101), Some(replacement));
        }
    }

    #[test]
    fn swap_discards_readings_and_cooldowns_and_rejects_old_callbacks() {
        let mut pool = CredentialPool::new(Provider::Codex);
        let old = pool.register("same", b"old");
        assert!(pool.record(&old, sample()));
        pool.cooldown(&old, "x", 0, 100, RateLimited);
        assert_eq!(pool.register("same", b"old"), old);
        assert_eq!(pool.reading(&old), Some(&sample()));
        assert_eq!(pool.select("x", 1), None);
        let new = pool.register("same", b"new");
        assert_ne!(old, new);
        assert!(!old.matches_auth(b"new"));
        assert!(new.matches_auth(b"new"));
        assert_eq!(new.id(), "same");
        assert_eq!(pool.health(&old, "x", 2), None);
        assert!(!pool.record(&old, sample()));
        assert!(!pool.mark_dead(&old, DeadReason::Invalid));
        assert!(!pool.cooldown(&old, "x", 0, 200, RateLimited));
        assert_eq!(pool.reading(&new), None);
        assert_eq!(pool.select("x", 2).unwrap(), new);
        assert!(pool.record(&new, sample()));
        assert_eq!(pool.reading(&old), None);
    }

    #[test]
    fn provider_and_profile_are_part_of_identity_even_for_identical_bytes() {
        let mut pool = CredentialPool::new(Provider::Codex);
        let a = pool.register("a", b"same");
        let b = pool.register("b", b"same");
        let mut other = CredentialPool::new(Provider::Claude);
        let foreign = other.register("a", b"same");
        assert!(pool.record(&a, sample()));
        assert_eq!(pool.reading(&b), None);
        assert_eq!(pool.reading(&foreign), None);
        assert!(!other.record(&foreign, sample()));
        assert!(!pool.mark_dead(&foreign, DeadReason::Invalid));
        assert!(pool.mark_dead(&a, DeadReason::Invalid));
        assert_eq!(pool.select("x", 0), Some(b));
    }

    #[test]
    fn diagnostics_omit_inputs_hashes_and_readings() {
        let mut pool = CredentialPool::new(Provider::Codex);
        let key = pool.register("private-id", b"private-input");
        pool.record(&key, sample());
        pool.select("private-model", 0);
        pool.cooldown(&key, "private-model", 0, 10, RateLimited);
        assert_eq!(
            format!("{key:?} {key}"),
            "CredentialKey([redacted]) [redacted]"
        );
        assert_eq!(
            format!("{pool:?} {pool}"),
            "CredentialPool { provider: Codex, profiles: 1, .. } Codex (1 profiles)"
        );
    }
}
