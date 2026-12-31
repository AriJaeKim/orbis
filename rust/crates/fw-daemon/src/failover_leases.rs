#![forbid(unsafe_code)]

//! One fixed, reciprocal group. Every launch is reserved on every eligible
//! successor before dispatch. A takeover can omit only the old owner. That
//! machine cannot stand for election again until the group has resynchronized.
//!
//! Every window is measured on the local boot clock, which runs through sleep
//! and ignores wall-clock changes. The owner counts from before it asks for
//! votes and the standby from when it received the lease, so the owner always
//! stops first. The `*_at_secs` fields only label a lease and carry its length.
use crate::{
    storage,
    workload_balancer::{PeerEndpoint, WorkloadBalancer},
};
// The parent-module tests import this name.
#[cfg(test)]
use chrono::Utc;
use fw_core::boot_clock::{BootClock, ClockStepDetector, SystemBootClock};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

pub(crate) mod backlog_log;
mod coordinator;
mod witness;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod backlog_log_tests;
#[cfg(test)]
mod backlog_review_tests;
#[cfg(test)]
mod backlog_takeover_tests;
#[cfg(test)]
mod partition_tests;
use backlog_log::ClaimLog;

/// A standby waits this long after it received a lease before it takes over.
const TTL_SECS: u64 = 32;
/// Leases written by earlier versions. A standby waits out the longer time.
const LEGACY_TTL_SECS: u64 = 45;
/// An owner stops this long after it began asking for votes. The 6 s to
/// `TTL_SECS` cover clock drift and a pause between the check and the launch.
const OWNER_WINDOW_MS: u64 = 26_000;
/// Hard revocation independent of renewals, including a blocked RPC. Keep the
/// earlier dispatch cutoff and the standby's longer takeover delay intact.
const DEAD_MAN_MS: u64 = 30_000;
const _: () = assert!(OWNER_WINDOW_MS < DEAD_MAN_MS && DEAD_MAN_MS < TTL_SECS * MS_PER_SEC);
/// Renew through the witness from this age. Leaves time for one slow attempt
/// and one missed 10 s poll before the owner window ends.
const WITNESS_RENEW_AFTER_MS: u64 = 8_000;
/// Longest time between two witness reads that still counts as watching one tag,
/// of a lease or of the placeholder written where no record exists. Allows one
/// missed 10 s poll and a slow request. It must stay below `TTL_SECS`: a standby
/// that received a lease does not read again for that long.
const WITNESS_MAX_GAP_MS: u64 = 26_000;
const MS_PER_SEC: u64 = 1_000;
pub(crate) const MAX_BYTES: usize = 192 * 1024;
const FILE: &str = "failover-leases.json";
const SCOPES: [&str; 2] = ["schedules", "backlog"];

type Members = BTreeMap<String, String>;
fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|v| v.is_ascii_hexdigit())
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Lease {
    epoch: u64,
    owner_node: String,
    lease_ttl_secs: u64,
    updated_at_secs: i64,
    expires_at_secs: i64,
    draining: bool,
    scopes: Vec<String>,
    members: BTreeSet<String>,
    successor: Option<String>,
    excluded: Option<String>,
    /// The store that must agree before anyone acts without a full group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    witness: Option<String>,
    // High water per schedule and durable item reservations. No peer prompts,
    // local paths or credentials cross this boundary. Never evict on overflow.
    claims: BTreeMap<String, i64>,
    /// Absent unless `backlog_main = lease_leader`, so older peers keep working.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backlog: Option<ClaimLog>,
}

impl Lease {
    fn valid(&self) -> bool {
        self.epoch > 0
            && [TTL_SECS, LEGACY_TTL_SECS].contains(&self.lease_ttl_secs)
            && self.updated_at_secs > 0
            && self.updated_at_secs.checked_add(self.lease_ttl_secs as i64) == Some(self.expires_at_secs)
            && self.scopes == SCOPES
            && self.members.len() >= 2
            && self.members.iter().all(|id| valid_id(id))
            && self.members.contains(&self.owner_node)
            && [&self.excluded, &self.successor]
                .into_iter()
                .flatten()
                .all(|id| self.members.contains(id) && id != &self.owner_node)
            && self.witness.as_deref().is_none_or(valid_id)
            && (self.draining || self.successor.is_none())
            && self.claims.iter().all(|(k, v)| valid_id(k) && *v >= 0)
            && self.backlog.as_ref().is_none_or(|log| log.term <= self.epoch && log.valid())
    }

    /// Reservations only grow, so the union of two histories is safe.
    /// `None` if the claim logs disagree about one version of a claim.
    fn absorb(&mut self, other: &Self) -> Option<()> {
        if !ClaimLog::absorb(&mut self.backlog, other.backlog.as_ref()) {
            eprintln!("fw-daemon: backlog claim logs diverge; refusing to merge them");
            return None;
        }
        for (key, stamp) in &other.claims {
            let kept = self.claims.entry(key.clone()).or_insert(*stamp);
            *kept = (*kept).max(*stamp);
        }
        Some(())
    }

    fn covers(&self, prior: &Self, prior_node: &str) -> bool {
        // A lost drain and an expiry takeover can both advance N to N+1.
        // Only the draining owner surrendered its authority at that epoch.
        let replaces_drain = prior.draining
            && prior.owner_node == prior_node
            && !self.draining
            && self.owner_node != prior_node;
        (self.epoch > prior.epoch || (self.epoch == prior.epoch && replaces_drain))
            && self.members == prior.members
            && ClaimLog::covers(self.backlog.as_ref(), prior.backlog.as_ref())
            && (self.owner_node == prior.owner_node || prior.backlog.as_ref().is_none_or(|old| {
                self.backlog.as_ref().is_some_and(|new| new.term > old.term)
            }))
            && prior
                .claims
                .iter()
                .all(|(k, v)| self.claims.get(k).is_some_and(|next| next >= v))
    }

    fn key(scope: &str, id: &str) -> String {
        let digest = Sha256::new()
            .chain_update(scope)
            .chain_update([0])
            .chain_update(id)
            .finalize();
        hex::encode(&digest[..16])
    }

    fn reserve(&mut self, scope: &str, id: &str, stamp: i64) -> Option<()> {
        if !SCOPES.contains(&scope) || id.is_empty() {
            return None;
        }
        let key = Self::key(scope, id);
        // A backlog stamp identifies one reservation. Only schedule occurrences advance.
        if stamp < 0 || self.claims.get(&key).is_some_and(|v| scope == "backlog" || *v >= stamp) {
            return None;
        }
        self.claims.insert(key, stamp);
        Some(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct View {
    node_id: String,
    lease: Option<Lease>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct State {
    local: View,
    peers: Members,
    // Local only. An exclusion by itself (including a legacy one) is no
    // evidence that the other member yielded. Clear on rejoin or drain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handoff_epoch: Option<u64>,
    // Local term start. Lease revisions also advance on every renewal and reservation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_epoch: Option<u64>,
}

impl State {
    fn ids(&self) -> BTreeSet<String> {
        self.peers
            .values()
            .chain([&self.local.node_id])
            .cloned()
            .collect()
    }

    fn valid(&self) -> bool {
        valid_id(&self.local.node_id)
            && self.peers.values().all(|i| valid_id(i))
            && self.ids().len() == self.peers.len() + 1
            && self
                .local
                .lease
                .as_ref()
                .is_none_or(|l| l.valid() && l.members == self.ids())
    }

    /// Only a persisted, named drain or its uninterrupted renewals let a
    /// two-member group operate without the other member or a witness.
    fn has_handoff(&self, missing: Option<&str>) -> bool {
        let (Some(peer), Some(old)) = (missing, &self.local.lease) else { return false };
        let me = &self.local.node_id;
        self.peers.len() == 1 && old.witness.is_none() && if old.draining {
            old.owner_node == peer && old.successor.as_ref() == Some(me)
        } else {
            old.owner_node == *me && old.excluded.as_deref() == Some(peer)
                && self.handoff_epoch == Some(old.epoch)
        }
    }

    fn accept(&mut self, next: Lease) -> Option<()> {
        if !next.valid()
            || next.members != self.ids()
            || self
                .local
                .lease
                .as_ref()
                .is_some_and(|l| !next.covers(l, &self.local.node_id))
        {
            return None;
        }
        self.owner_epoch = if next.draining || next.owner_node != self.local.node_id {
            None
        } else {
            Some(self.local.lease.as_ref()
                .filter(|old| !old.draining && old.owner_node == next.owner_node
                    && next.updated_at_secs < old.expires_at_secs)
                .map_or(next.epoch, |old| self.owner_epoch.unwrap_or(old.epoch)))
        };
        self.handoff_epoch = (next.owner_node == self.local.node_id
            && !next.draining && next.witness.is_none() && self.has_handoff(next.excluded.as_deref()))
            .then_some(next.epoch);
        self.local.lease = Some(next);
        Some(())
    }
}

/// When this process first saw a lease, on its own boot clock.
struct Seen {
    epoch: u64,
    owner_node: String,
    draining: bool,
    updated_at_secs: i64,
    boot_ms: u64,
}

/// An unbroken run of witness reads with the same result, on the local boot clock.
struct WitnessSeen {
    /// Of a lease or a placeholder. A missing record has no tag and never counts.
    tag: String,
    first_ms: u64,
    last_ms: u64,
}

/// This process may launch under `epoch` until `OWNER_WINDOW_MS` after `started_ms`.
/// Never stored, so a restarted owner has to be voted in again.
#[derive(Clone, Copy)]
struct Authority {
    epoch: u64,
    started_ms: u64,
}

/// Only a replicated reservation grants ownership of a stamp on a later retry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Reservation {
    Standalone,
    Replicated,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReservationError {
    Refused,
    /// No authority or no peer, and nothing was written. Safe to retry.
    Unavailable,
    /// A voter may already have persisted the claim. Never retry it blindly.
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VoteKind {
    Refresh,
    Claim,
}

pub(crate) struct Fence {
    #[cfg(test)]
    after_vote: Mutex<Option<Box<dyn FnOnce() -> bool + Send>>>,
    #[cfg(test)]
    remote: Mutex<Option<std::sync::Weak<WorkloadBalancer>>>,
    root: PathBuf,
    stopping: AtomicBool,
    polling: AtomicBool,
    unwitnessed: AtomicBool,
    outgoing: Mutex<()>,
    /// Serializes leader claim operations. Taken before `outgoing`.
    backlog_ops: Mutex<()>,
    ready: Mutex<Option<Authority>>,
    // Even a newer vote with an incompatible log revokes this process's authority.
    // Restart clears both the floor and all votes.
    observed_epoch: AtomicU64,
    observed_term: AtomicU64,
    clock: Arc<dyn BootClock>,
    clock_steps: Mutex<ClockStepDetector>,
    seen: Mutex<Option<Seen>>,
    witness: Option<Arc<dyn witness::WitnessClient>>,
    witness_seen: Mutex<Option<WitnessSeen>>,
    // At most one validated record. A deleted witness starts a fresh wait,
    // but losing its tag must not erase reservations already observed.
    last_witness: Mutex<Option<Lease>>,
    /// The group whose witness record `record_claim_history` has seen to, and the
    /// boot time before which it does not try again after a failure.
    witness_recorded: Mutex<(Option<String>, u64)>,
}

impl Fence {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            #[cfg(test)]
            remote: Mutex::new(None),
            #[cfg(test)]
            after_vote: Mutex::default(),
            root: root.into(),
            stopping: AtomicBool::new(false),
            polling: AtomicBool::new(false),
            unwitnessed: AtomicBool::new(false),
            outgoing: Mutex::new(()),
            backlog_ops: Mutex::default(),
            ready: Mutex::new(None),
            observed_epoch: AtomicU64::new(0),
            observed_term: AtomicU64::new(0),
            clock: Arc::new(SystemBootClock),
            clock_steps: Mutex::default(),
            seen: Mutex::new(None),
            // Tests must not reach a store configured on the developer's computer.
            witness: if cfg!(test) { None } else { witness::from_env() },
            witness_seen: Mutex::new(None),
            last_witness: Mutex::new(None),
            witness_recorded: Mutex::default(),
        }
    }

    /// `None` when the OS clock failed. Nobody holds or takes a lease then.
    fn boot_ms(&self) -> Option<u64> {
        Some(self.clock.boot_ms()).filter(|ms| *ms > 0)
    }

    /// The time on the lease's own scale: its label plus how long this process
    /// has known it. Starting late, for example after a restart, only waits longer.
    fn lease_now(&self, lease: &Lease) -> Option<i64> {
        let boot_ms = self.boot_ms()?;
        let mut slot = self.seen.lock().ok()?;
        let known = slot.take().filter(|s| {
            s.epoch == lease.epoch && s.owner_node == lease.owner_node && s.draining == lease.draining
        });
        let seen = slot.insert(known.unwrap_or_else(|| Seen {
            epoch: lease.epoch,
            owner_node: lease.owner_node.clone(),
            draining: lease.draining,
            updated_at_secs: lease.updated_at_secs,
            boot_ms,
        }));
        let elapsed = boot_ms.checked_sub(seen.boot_ms)? / MS_PER_SEC;
        seen.updated_at_secs.checked_add(i64::try_from(elapsed).ok()?)
    }

    /// Check under the same mutex that publishes a new vote. A stale tick
    /// cannot clear a newer epoch. Losing the clock also revokes authority.
    fn live_authority(&self, slot: &mut Option<Authority>) -> Option<Authority> {
        let ready = (*slot)?;
        let elapsed = self.boot_ms().and_then(|now| now.checked_sub(ready.started_ms));
        if elapsed.is_none_or(|age| age >= DEAD_MAN_MS)
            || ready.epoch < self.observed_epoch.load(Ordering::Acquire)
        {
            *slot = None;
            return None;
        }
        Some(ready)
    }

    fn authority(&self) -> Option<Authority> {
        self.live_authority(&mut *self.ready.lock().ok()?)
    }

    fn try_authority(&self) -> Option<Authority> {
        self.live_authority(&mut *self.ready.try_lock().ok()?)
    }

    /// How old this process's right to launch under `lease` is, if it has one.
    fn authority_age_ms(&self, node: &str, lease: &Lease) -> Option<u64> {
        self.age_at(node, lease, self.authority()?)
    }

    fn note_vote(&self, lease: &Lease) {
        self.observed_epoch.fetch_max(lease.epoch, Ordering::AcqRel);
        if let Some(log) = &lease.backlog {
            self.observed_term.fetch_max(log.term, Ordering::AcqRel);
        }
    }

    fn superseded(&self, lease: &Lease) -> bool {
        lease.epoch < self.observed_epoch.load(Ordering::Acquire)
            || lease.backlog.as_ref().map_or(0, |log| log.term) < self.observed_term.load(Ordering::Acquire)
    }

    fn age_at(&self, node: &str, lease: &Lease, ready: Authority) -> Option<u64> {
        if lease.draining || lease.owner_node != node || lease.epoch != ready.epoch
            || self.superseded(lease)
        {
            return None;
        }
        self.boot_ms()?.checked_sub(ready.started_ms)
    }

    fn holds(&self, node: &str, lease: &Lease) -> bool {
        self.authority()
            .is_some_and(|ready| self.holds_at(node, lease, ready))
    }

    fn holds_at(&self, node: &str, lease: &Lease, ready: Authority) -> bool {
        self.age_at(node, lease, ready).is_some_and(|age| age < OWNER_WINDOW_MS)
    }

    fn witness_id(&self) -> Option<&str> {
        self.witness.as_ref().map(|w| w.id())
    }

    fn exists(&self) -> Option<bool> {
        storage::regular_exists_no_follow(&self.root.join(FILE)).ok()
    }

    fn read(&self) -> Option<State> {
        storage::verify_dir_no_reparse(&self.root).ok()?;
        let state: State =
            serde_json::from_slice(&storage::read(&self.root.join(FILE), MAX_BYTES).ok()?).ok()?;
        state.valid().then_some(state)
    }

    // No network operation while holding the cross-process store lock.
    fn change(&self, apply: impl FnOnce(&mut State) -> Option<()>) -> Option<State> {
        storage::verify_dir_no_reparse(&self.root).ok()?;
        let path = self.root.join(FILE);
        let _guard = storage::store_lock(&path.with_extension("json.lock")).ok()?;
        let mut state = if self.exists()? {
            self.read()?
        } else {
            State {
                local: View {
                    node_id: storage::nonce().ok()?,
                    lease: None,
                },
                peers: Members::new(),
                handoff_epoch: None,
                owner_epoch: None,
            }
        };
        apply(&mut state)?;
        let bytes = serde_json::to_vec(&state).ok()?;
        if !state.valid() || bytes.len() > MAX_BYTES {
            return None;
        }
        storage::atomic_private(&path, &bytes).ok()?;
        Some(state)
    }

    fn state(&self) -> Option<State> {
        if self.exists()? {
            self.read()
        } else {
            self.change(|_| Some(()))
        }
    }

    fn commit(&self, prior: &State, next: Lease) -> Option<State> {
        // Agreeing to a store this computer cannot ask would let the two sides
        // of a partition follow different rules.
        if next.witness.is_some() && next.witness.as_deref() != self.witness_id() {
            eprintln!("fw-daemon: failover lease refused: ORBIS_WITNESS_* differs between linked computers");
            return None;
        }
        let state = self.change(|s| {
            if s != prior {
                return None;
            }
            s.accept(next)
        })?;
        let lease = state.local.lease.as_ref()?;
        if lease.excluded.is_none() {
            // The whole group is linked again. A later outage starts its own wait.
            *self.witness_seen.lock().ok()? = None;
            *self.last_witness.lock().ok()? = None;
        }
        self.lease_now(lease)?;
        Some(state)
    }
}

impl WorkloadBalancer {
    pub(crate) fn schedule_epoch(&self) -> Result<Option<u64>, &'static str> {
        let state = self.lease_links().and_then(|g| self.admission(&g)).ok_or("lease_fenced")?;
        let Some(state) = state else { return Ok(None) };
        let lease = state.local.lease.ok_or("lease_fenced")?;
        let term = state.owner_epoch.unwrap_or(lease.epoch);
        (term > 0 && term <= lease.epoch).then_some(Some(term)).ok_or("lease_fenced")
    }

    /// The term this computer owns on disk, whether or not its vote is current.
    pub(crate) fn owned_term(&self) -> Option<u64> {
        let state = self.fence.read()?;
        let lease = state.local.lease.as_ref()?;
        (!lease.draining && lease.owner_node == state.local.node_id)
            .then(|| state.owner_epoch.unwrap_or(lease.epoch))
    }

    // Serialize a local sink commit with durable ownership changes. Never hold
    // this lock during lease replication or while waiting for a provider.
    pub(crate) fn schedule_writer(&self, epoch: u64) -> Result<fw_core::storage::SidecarLock, &'static str> {
        let lock = storage::store_lock(&self.fence.root.join(FILE).with_extension("json.lock"))
            .map_err(|_| "authority_unavailable")?;
        // A standalone completion needs no vote, even after admission stops.
        if !self.fence.exists().ok_or("authority_unavailable")? {
            return if epoch == 0 { Ok(lock) } else { Err("authority_unavailable") };
        }
        // Read the durable term independently of the short-lived vote. Only
        // positive evidence of lost ownership invalidates completed work.
        let state = self.fence.read().ok_or("authority_unavailable")?;
        let lease = state.local.lease.as_ref().ok_or("authority_unavailable")?;
        if lease.draining || lease.owner_node != state.local.node_id
            || state.owner_epoch.unwrap_or(lease.epoch) != epoch
        {
            return Err("term_changed");
        }
        if self.schedule_epoch() != Ok(Some(epoch)) {
            return Err("authority_unavailable");
        }
        Ok(lock)
    }

    pub(crate) fn reserve_launch(
        &self, scope: &str, id: &str, stamp: i64,
    ) -> Result<Reservation, ReservationError> {
        self.reserve_for_epoch(scope, id, stamp, None)
    }

    pub(crate) fn reserve_for_epoch(
        &self, scope: &str, id: &str, stamp: i64, epoch: Option<u64>,
    ) -> Result<Reservation, ReservationError> {
        self.reserve_serialized(scope, id, stamp, epoch, false)
    }

    /// Reserve for a retry. `held` is the caller's proof that it replicated this
    /// stamp itself, so finding it again is ownership and not a conflict.
    pub(crate) fn reserve_retry(
        &self, scope: &str, id: &str, stamp: i64, epoch: u64, held: bool,
    ) -> Result<Reservation, ReservationError> {
        self.reserve_serialized(scope, id, stamp, Some(epoch), held)
    }

    fn reserve_serialized(
        &self, scope: &str, id: &str, stamp: i64, epoch: Option<u64>, held: bool,
    ) -> Result<Reservation, ReservationError> {
        use ReservationError::{Refused, Unavailable, Unknown};
        let f = &self.fence;
        let _serial = f.outgoing.lock().map_err(|_| Unavailable)?;
        let group = self.lease_links().ok_or(Unavailable)?;
        let Some(state) = self.admission(&group).ok_or(Unavailable)? else {
            return if epoch.unwrap_or_default() == 0 { Ok(Reservation::Standalone) } else { Err(Refused) };
        };
        let old = state.local.lease.as_ref().ok_or(Unavailable)?;
        // Check the same snapshot used for replication, after waiting for
        // any prior outgoing vote. A stale run cannot spend a new owner's slot.
        if let Some(term) = epoch && term != state.owner_epoch.unwrap_or(old.epoch) {
            // Term 0 was prepared standalone, and pairing arrived since. Nothing
            // was written, so the caller can retry in the adopted term.
            return Err(if term == 0 { Unavailable } else { Refused });
        }
        // A renewal can publish between the caller's own look and this lock.
        if held && old.claims.get(&Lease::key(scope, id)) == Some(&stamp) {
            return Ok(Reservation::Replicated);
        }
        let mut next = f.propose(&state, old.excluded.as_deref()).ok_or(Unavailable)?;
        next.reserve(scope, id, stamp).ok_or(Refused)?;
        // Claims already made must stay able to publish and complete.
        let pending = match next.backlog.as_ref() {
            Some(log) => crate::backlog::pending_records(self.state_dir(), log.term).map_err(|_| Refused)?,
            None => Vec::new(),
        };
        if !next.leaves_claim_room(pending) {
            return Err(Refused);
        }
        // Replication can write locally, to the witness or to a peer before failing.
        let mut failure = Unavailable;
        f.replicate(&group, &state, next, VoteKind::Claim, || failure = Unknown).ok_or(failure)?;
        if self.lease_links().as_ref() != Some(&group) || !self.holds_reservation(scope, id, stamp) {
            return Err(Unknown);
        }
        Ok(Reservation::Replicated)
    }

    /// One nonblocking admission check for a connected peer. Never re-enter
    /// can_dispatch on failure: that would wait on the same busy cache or vote.
    pub(crate) fn check_refill_before_write(&self, id: &str, stamp: Option<i64>) -> Result<(), &'static str> {
        let group = self.try_lease_links().ok_or("lease_fenced")?;
        let state = self.admission_with(&group, || self.fence.try_authority())
            .ok_or("lease_fenced")?;
        match (state, stamp) {
            (None, None) => Ok(()),
            (Some(s), Some(stamp)) if s.local.lease.as_ref()
                .is_some_and(|l| l.claims.get(&Lease::key("backlog", id)) == Some(&stamp)) => Ok(()),
            _ => Err("conflict"),
        }
    }

    /// The caller must also have proof that it made this particular reservation.
    pub(crate) fn holds_reservation(&self, scope: &str, id: &str, stamp: i64) -> bool {
        match self.lease_links().and_then(|g| self.admission(&g)) {
            None | Some(None) => false,
            Some(Some(state)) => state
                .local
                .lease
                .is_some_and(|l| l.claims.get(&Lease::key(scope, id)) == Some(&stamp)),
        }
    }
}

#[cfg(test)]
mod witness_wait_tests {
    use super::coordinator::boot_clock_tests::{POLL_MS, advance, link, wait_ttl, witnessed};
    use super::*;

    #[test]
    fn a_replaced_owner_does_not_return_through_a_deleted_record() {
        let (a, b, wa, _) = witnessed();
        link(&a, &b, false);
        advance(&a, &b, TTL_SECS * MS_PER_SEC);
        assert!(!b.poll());
        wait_ttl(&a, &b, &[&b]);
        assert!(b.poll() && b.b.can_dispatch());
        // A slept through this and still has its own old lease.
        wa.delete();
        assert!(!a.poll() && !a.b.can_dispatch());
        advance(&a, &b, POLL_MS);
        assert!(b.poll() && b.b.can_dispatch(), "the live owner writes the record again");
        assert!(!a.poll() && !a.b.can_dispatch());
    }

    #[test]
    fn a_missing_record_from_an_earlier_outage_does_not_count() {
        let (a, b, wa, _) = witnessed();
        // Outage 1: only B reaches the witness, and it finds no record.
        link(&a, &b, false);
        wa.set_up(false);
        advance(&a, &b, TTL_SECS * MS_PER_SEC);
        assert!(!a.poll() && !b.poll());
        assert!(b.b.fence.witness_seen.lock().unwrap().is_some());

        link(&a, &b, true);
        wa.set_up(true);
        for _ in 0..360 {
            assert!(a.poll() && !b.poll());
            advance(&a, &b, POLL_MS);
        }
        assert!(a.poll() && a.b.can_dispatch());
        assert!(b.b.fence.witness_seen.lock().unwrap().is_none(), "a healthy group forgets the reading");

        // Outage 2: A renews alone at 10, 20 and 30 s. Then the record is deleted.
        link(&a, &b, false);
        for _ in 0..3 {
            advance(&a, &b, POLL_MS);
            assert!(a.poll());
        }
        wa.delete();
        advance(&a, &b, 2_000);
        assert!(!b.poll(), "took over from a live owner");
        assert!(a.b.can_dispatch() && !b.b.can_dispatch());
    }

    #[test]
    fn a_standby_that_sleeps_during_an_outage_waits_again() {
        let (a, b, wa, _) = witnessed();
        let renew = |times: usize| {
            for _ in 0..times {
                advance(&a, &b, POLL_MS);
                assert!(a.poll());
            }
        };
        link(&a, &b, false);
        renew(3);
        wa.delete();
        advance(&a, &b, 2_000);
        assert!(!b.poll(), "first reading without a record");
        // B sleeps while A renews. The record is deleted again before B wakes.
        renew(4);
        wa.delete();
        assert!(!b.poll(), "took over from a live owner");
        assert!(a.b.can_dispatch() && !b.b.can_dispatch());
        // A stops. B takes over after a full wait of its own.
        wait_ttl(&a, &b, &[&b]);
        assert!(!a.b.can_dispatch() && b.poll() && b.b.can_dispatch());
    }

    #[test]
    fn a_wait_survives_one_missed_poll_but_no_longer_gap() {
        for (gap_ms, unbroken) in [(WITNESS_MAX_GAP_MS, true), (WITNESS_MAX_GAP_MS + 1, false)] {
            let (a, b, _, _) = witnessed();
            link(&a, &b, false);
            advance(&a, &b, TTL_SECS * MS_PER_SEC);
            assert!(!b.poll());
            advance(&a, &b, gap_ms);
            assert!(!b.poll());
            advance(&a, &b, TTL_SECS * MS_PER_SEC - gap_ms);
            assert_eq!(b.poll(), unbroken, "gap of {gap_ms} ms");
        }
    }

    #[test]
    fn a_deletion_between_two_polls_does_not_extend_an_earlier_wait() {
        let (a, b, wa, _) = witnessed();
        link(&a, &b, false);
        // Both lapse and wait on the same placeholder.
        advance(&a, &b, 40_000);
        assert!(!a.poll());
        advance(&a, &b, 1_000);
        assert!(!b.poll());
        for _ in 0..3 {
            advance(&a, &b, 9_000);
            assert!(!a.poll());
            advance(&a, &b, 1_000);
            assert!(!b.poll());
        }
        advance(&a, &b, 9_000);
        assert!(a.poll() && a.b.can_dispatch());
        // B finds no record again and never saw A's.
        wa.delete();
        advance(&a, &b, 1_000);
        assert!(!b.poll(), "took over from a live owner");
        assert!(a.b.can_dispatch() && !b.b.can_dispatch());
    }

    #[test]
    fn repeated_deletions_within_the_allowed_gap_do_not_add_up() {
        let (a, b, wa, _) = witnessed();
        let renew = |ms: u64| {
            advance(&a, &b, ms);
            assert!(a.poll(), "the owner replaces a placeholder at once");
        };
        link(&a, &b, false);
        for _ in 0..4 {
            renew(POLL_MS);
        }
        wa.delete();
        assert!(!b.poll());
        renew(POLL_MS);
        renew(POLL_MS);
        wa.delete();
        advance(&a, &b, 5_000);
        assert!(!b.poll(), "25 s after its last read");
        renew(5_000);
        wa.delete();
        advance(&a, &b, 2_000);
        assert!(!b.poll(), "took over from a live owner");
        assert!(a.b.can_dispatch() && !b.b.can_dispatch());
    }

    #[test]
    fn a_boot_clock_that_went_back_restarts_the_wait() {
        let (_, b, _, _) = witnessed();
        let expired = |now_ms| b.b.fence.witness_expired("tag", now_ms).unwrap();
        let ttl_ms = TTL_SECS * MS_PER_SEC;
        assert!(!expired(1_000));
        assert!(!expired(21_000));
        assert!(!expired(20_999), "the clock went back");
        assert!(!expired(1_000 + ttl_ms), "counted from before the clock went back");
        assert!(!expired(20_999 + ttl_ms - 1));
        assert!(expired(20_999 + ttl_ms));
    }
}
