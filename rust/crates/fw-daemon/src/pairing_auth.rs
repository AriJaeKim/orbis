// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! In-memory pairing and authorization primitives for a single daemon process.
#![forbid(unsafe_code)]

use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::num::NonZeroUsize;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const TOKEN_BYTES: usize = 32;
type Fingerprint = [u8; 32];

/// Authority assigned by the issuer, carried through redemption.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClientScope {
    ReadOnly,
    Full,
    PairedDevice(String),
}

/// Required access determined by the server from the decoded RPC and its target.
/// Unclassified methods have no permission and must be denied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RpcPermission<'a> {
    Read,
    Operate,
    Device(&'a str),
}

impl ClientScope {
    pub fn authorizes(&self, required: Option<RpcPermission<'_>>) -> bool {
        match (self, required) {
            (_, None) => false,
            (Self::Full, Some(_)) | (Self::ReadOnly, Some(RpcPermission::Read)) => true,
            (Self::PairedDevice(id), Some(RpcPermission::Device(target))) => {
                !id.is_empty() && id == target
            }
            _ => false,
        }
    }
}

/// The digest doubles as a revocation handle. Only the bearer token can redeem.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct GrantId(Fingerprint);

pub struct IssuedGrant {
    pub token: String,
    pub id: GrantId,
}

#[derive(Debug, PartialEq, Eq)]
pub enum IssueError {
    InvalidLifetime,
    RandomUnavailable,
    Collision,
}

#[derive(Default)]
pub struct PairingGrantStore {
    grants: Mutex<HashMap<GrantId, (Instant, ClientScope)>>,
}

impl PairingGrantStore {
    pub fn issue(&self, scope: ClientScope, ttl: Duration) -> Result<IssuedGrant, IssueError> {
        let mut bytes = [0; TOKEN_BYTES];
        getrandom::fill(&mut bytes).map_err(|_| IssueError::RandomUnavailable)?;
        let token = hex::encode(bytes);
        let id = GrantId(Sha256::digest(token.as_bytes()).into());
        let mut grants = self.grants.lock().expect("pairing store poisoned");
        let now = Instant::now();
        let expiry = now
            .checked_add(ttl)
            .filter(|t| *t > now)
            .ok_or(IssueError::InvalidLifetime)?;
        grants.retain(|_, (deadline, _)| *deadline > now);
        if let std::collections::hash_map::Entry::Vacant(slot) = grants.entry(id) {
            slot.insert((expiry, scope));
            Ok(IssuedGrant { token, id })
        } else {
            Err(IssueError::Collision)
        }
    }

    pub fn redeem(&self, token: &str) -> Option<ClientScope> {
        if token.len() != TOKEN_BYTES * 2 {
            return None;
        }
        let id = GrantId(Sha256::digest(token.as_bytes()).into());
        let mut grants = self.grants.lock().expect("pairing store poisoned");
        let (expiry, scope) = grants.remove(&id)?;
        (Instant::now() < expiry).then_some(scope)
    }

    pub fn revoke(&self, id: GrantId) -> bool {
        self.grants
            .lock()
            .expect("pairing store poisoned")
            .remove(&id)
            .is_some()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MarkerError {
    Replay,
    AtCapacity,
    InvalidLifetime,
    MissingIdentity,
}

/// Share one store across requests. Set TTL to cover the entire proof acceptance
/// window (including clock skew). A restart requires fresh proof credentials or
/// durable replay protection if pre-restart proofs can still authenticate.
pub struct ReplayMarkers {
    ttl: Duration,
    capacity: NonZeroUsize,
    seen: HashSet<Fingerprint>,
    deadlines: VecDeque<(Instant, Fingerprint)>,
}

impl ReplayMarkers {
    pub fn new(capacity: NonZeroUsize, ttl: Duration) -> Result<Self, MarkerError> {
        if ttl.is_zero() || Instant::now().checked_add(ttl).is_none() {
            return Err(MarkerError::InvalidLifetime);
        }
        Ok(Self {
            ttl,
            capacity,
            seen: HashSet::new(),
            deadlines: VecDeque::new(),
        })
    }

    /// Record a verified proof's key identity and signed unique ID before dispatch.
    /// Exclusive access makes check and insertion one operation.
    pub fn record(&mut self, key: &str, proof_id: &str) -> Result<(), MarkerError> {
        self.record_at(key, proof_id, Instant::now())
    }

    fn record_at(&mut self, key: &str, proof_id: &str, now: Instant) -> Result<(), MarkerError> {
        if key.is_empty() || proof_id.is_empty() {
            return Err(MarkerError::MissingIdentity);
        }
        let expiry = now
            .checked_add(self.ttl)
            .ok_or(MarkerError::InvalidLifetime)?;
        while let Some(&(deadline, marker)) = self.deadlines.front() {
            if deadline > now {
                break;
            }
            self.deadlines.pop_front();
            self.seen.remove(&marker);
        }
        let marker = Sha256::new()
            .chain_update(key.len().to_be_bytes())
            .chain_update(key)
            .chain_update(proof_id)
            .finalize()
            .into();
        if self.seen.contains(&marker) {
            return Err(MarkerError::Replay);
        }
        if self.seen.len() == self.capacity.get() {
            return Err(MarkerError::AtCapacity);
        }
        self.seen.insert(marker);
        self.deadlines.push_back((expiry, marker));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const TTL: Duration = Duration::from_secs(60);

    #[test]
    fn exactly_one_concurrent_redeemer_receives_issued_authority() {
        let store = PairingGrantStore::default();
        let scope = ClientScope::PairedDevice("phone".into());
        let grant = store.issue(scope.clone(), TTL).unwrap();
        let token = grant.token.as_str();
        assert_eq!(store.redeem(&hex::encode(grant.id.0)), None);
        let winners = std::thread::scope(|threads| {
            let attempts: Vec<_> = (0..8)
                .map(|_| threads.spawn(|| store.redeem(token)))
                .collect();
            attempts
                .into_iter()
                .filter_map(|a| a.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(winners, [scope]);
        assert!(!store.revoke(grant.id));
    }

    #[test]
    fn expired_or_revoked_grants_cannot_redeem() {
        let store = PairingGrantStore::default();
        assert!(matches!(
            store.issue(ClientScope::Full, Duration::ZERO),
            Err(IssueError::InvalidLifetime)
        ));
        let expired = store.issue(ClientScope::Full, TTL).unwrap();
        let revoked = store.issue(ClientScope::Full, TTL).unwrap();
        let active = store.issue(ClientScope::ReadOnly, TTL).unwrap();
        store.grants.lock().unwrap().get_mut(&expired.id).unwrap().0 = Instant::now();
        assert_eq!(store.redeem(&expired.token), None);
        assert!(store.revoke(revoked.id));
        assert!(!store.revoke(revoked.id));
        assert_eq!(store.redeem(&revoked.token), None);
        assert_eq!(store.redeem(&active.token), Some(ClientScope::ReadOnly));
    }

    #[test]
    fn replay_window_survives_capacity_pressure_until_exact_expiry() {
        let mut markers = ReplayMarkers::new(NonZeroUsize::new(2).unwrap(), TTL).unwrap();
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        assert_eq!(markers.record_at("ab", "c", now), Ok(()));
        assert_eq!(markers.record_at("a", "bc", later), Ok(()));
        assert_eq!(
            markers.record_at("a", "other", later),
            Err(MarkerError::AtCapacity)
        );
        assert_eq!(
            markers.record_at("ab", "c", later),
            Err(MarkerError::Replay)
        );
        assert_eq!(markers.record_at("ab", "c", now + TTL), Ok(()));
        assert_eq!(
            markers.record_at("a", "bc", now + TTL),
            Err(MarkerError::Replay)
        );
        assert_eq!(markers.record_at("a", "other", later + TTL), Ok(()));
    }

    #[test]
    fn marker_requires_valid_lifetime_and_both_identity_fields() {
        let one = NonZeroUsize::MIN;
        assert!(matches!(
            ReplayMarkers::new(one, Duration::ZERO),
            Err(MarkerError::InvalidLifetime)
        ));
        let mut markers = ReplayMarkers::new(one, TTL).unwrap();
        assert_eq!(markers.record("", "id"), Err(MarkerError::MissingIdentity));
        assert_eq!(markers.record("key", ""), Err(MarkerError::MissingIdentity));
        assert_eq!(markers.record("key", "id"), Ok(()));
    }

    #[test]
    fn scopes_enforce_operation_and_device_boundaries() {
        use RpcPermission::*;
        for (scope, expected) in [
            (ClientScope::ReadOnly, [true, false, false, false, false]),
            (ClientScope::Full, [true, true, true, true, false]),
            (
                ClientScope::PairedDevice("phone".into()),
                [false, false, true, false, false],
            ),
        ] {
            let requirements = [
                Some(Read),
                Some(Operate),
                Some(Device("phone")),
                Some(Device("other")),
                None,
            ];
            assert_eq!(
                requirements.map(|required| scope.authorizes(required)),
                expected
            );
        }
        assert!(!ClientScope::PairedDevice(String::new()).authorizes(Some(Device(""))));
    }
}
