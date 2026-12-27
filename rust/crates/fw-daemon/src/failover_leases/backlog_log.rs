//! Backlog claim events carried by the lease, for `backlog_main = lease_leader`.
//!
//! The leader changes a claim only while it holds the lease, and reports success
//! only after every eligible successor stored the event. A successor therefore
//! has every acknowledged claim before it can grant another.

use super::*;

/// One term per leader. It changes only when the lease owner changes, so a
/// client can tell a replaced leader from a renewal.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaimLog {
    pub(super) term: u64,
    /// One entry per claimed item. Never evicted: it keeps fencing tokens monotonic.
    pub(super) items: BTreeMap<String, ClaimRecord>,
}

/// The state of one item's claim after its latest transition.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaimRecord {
    pub(crate) term: u64,
    pub(crate) rev: u64,
    pub(crate) fence: i64,
    /// Digest of repository and title. Ledgers must agree on what an ID means.
    pub(crate) item: String,
    pub(crate) status: String,
    /// Lease node ID of the claimant. Link names differ between computers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) worker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) lease_id: Option<String>,
    /// Time the claim had left. Never a wall time, since clocks differ.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ttl_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pr_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) receipt: Option<String>,
}

impl ClaimRecord {
    pub(crate) fn version(&self) -> (u64, u64) {
        (self.term, self.rev)
    }
}

impl ClaimLog {
    pub(super) fn valid(&self) -> bool {
        self.term > 0
            && self.items.iter().all(|(id, r)| {
                !id.is_empty() && id.len() <= 32 && r.term > 0 && r.rev > 0 && r.fence >= 0
            })
    }

    pub(super) fn covers(next: Option<&Self>, prior: Option<&Self>) -> bool {
        let Some(prior) = prior else { return true };
        next.is_some_and(|next| {
            next.term >= prior.term
                && prior.items.iter().all(|(id, old)| {
                    next.items.get(id).is_some_and(|new| new.version() >= old.version())
                })
        })
    }

    pub(super) fn absorb(kept: &mut Option<Self>, other: Option<&Self>) {
        let Some(other) = other else { return };
        let kept = kept.get_or_insert_with(|| other.clone());
        kept.term = kept.term.max(other.term);
        for (id, record) in &other.items {
            let entry = kept.items.entry(id.clone()).or_insert_with(|| record.clone());
            if record.version() > entry.version() {
                entry.clone_from(record);
            }
        }
    }
}

/// What this computer knows while it holds the lease.
pub(crate) struct Leadership {
    pub(crate) term: u64,
    pub(crate) node_id: String,
    /// Linked name of each other member, to its node ID.
    pub(crate) peers: BTreeMap<String, String>,
    pub(crate) items: BTreeMap<String, ClaimRecord>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum LeaderRoute {
    Local,
    Peer(String),
}

impl WorkloadBalancer {
    /// Who the stored lease names. The named computer still has to prove it
    /// holds the lease before it changes anything.
    pub(crate) fn leader_route(&self) -> Option<LeaderRoute> {
        let state = self.fence.read()?;
        let lease = state.local.lease.as_ref()?;
        if lease.owner_node == state.local.node_id {
            return Some(LeaderRoute::Local);
        }
        state
            .peers
            .iter()
            .find(|(_, id)| **id == lease.owner_node)
            .map(|(name, _)| LeaderRoute::Peer(name.clone()))
    }

    /// Keeps one claim operation from reading the log while another changes it.
    pub(crate) fn claim_ops(&self) -> Option<std::sync::MutexGuard<'_, ()>> {
        self.fence.backlog_ops.lock().ok()
    }

    /// `None` unless this computer holds the lease of a linked group right now.
    /// The first call of a group starts its claim log.
    pub(crate) fn leadership(&self) -> Option<Leadership> {
        let view = |s: State| {
            let log = s.local.lease?.backlog?;
            Some(Leadership { term: log.term, node_id: s.local.node_id, peers: s.peers, items: log.items })
        };
        if let Some(found) = view(self.admission(&self.lease_links()?)??) {
            return Some(found);
        }
        self.publish_claims(BTreeMap::new()).ok()?;
        view(self.admission(&self.lease_links()?)??)
    }

    /// Stores the records on every eligible successor, then here.
    pub(crate) fn publish_claims(
        &self, records: BTreeMap<String, ClaimRecord>,
    ) -> Result<(), ReservationError> {
        use ReservationError::{Refused, Unknown};
        let f = &self.fence;
        let _serial = f.outgoing.lock().map_err(|_| Refused)?;
        let group = self.lease_links().ok_or(Refused)?;
        let state = self.admission(&group).flatten().ok_or(Refused)?;
        let old = state.local.lease.as_ref().ok_or(Refused)?;
        let mut next = f.propose(&state, old.excluded.as_deref()).ok_or(Refused)?;
        let epoch = next.epoch;
        let log = next.backlog.get_or_insert_with(|| ClaimLog { term: epoch, items: BTreeMap::new() });
        for (id, record) in records {
            if log.items.get(&id).is_some_and(|kept| kept.version() >= record.version()) {
                return Err(Refused);
            }
            log.items.insert(id, record);
        }
        // Peers refuse a larger lease. Say so before any of them stores it.
        if !serde_json::to_vec(&next).is_ok_and(|bytes| bytes.len() <= MAX_BYTES - 1024) {
            eprintln!("fw-daemon: backlog claim log is full; the claim was not replicated");
            return Err(Refused);
        }
        let mut failure = Refused;
        f.replicate(&group, &state, next, || failure = Unknown).ok_or(failure)
    }
}
