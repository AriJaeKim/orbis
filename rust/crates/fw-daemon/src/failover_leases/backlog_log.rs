//! Backlog claim events carried by the lease, for `backlog_main = lease_leader`.
//!
//! The leader changes a claim only while it holds the lease, and reports success
//! only after every eligible successor stored the event. A successor therefore
//! has every acknowledged claim before it can grant another.

use super::*;
use fw_contract::backlog_claims::MAX_LEASE_TTL_S;

/// Share of `MAX_BYTES` for claims, so they cannot crowd out schedule leases.
pub(super) const CLAIM_LOG_BYTES: usize = 96 * 1024;
/// Room kept for each live claim, so that recording its completion always fits.
const SETTLE_RESERVE_BYTES: usize = 2 * 1024;
/// Room left under `MAX_BYTES` for the lease fields that a renewal can add.
const LEASE_MARGIN_BYTES: usize = 1024;
/// Terms and revisions are stored in SQLite integers.
const MAX_VERSION: u64 = i64::MAX as u64;
/// Longest node ID, worker, pull request URL and receipt in a record.
const MAX_NODE_BYTES: usize = 128;
const MAX_WORKER_BYTES: usize = 128;
const MAX_PR_URL_BYTES: usize = 1024;
const MAX_RECEIPT_BYTES: usize = 8 * 1024;
/// The statuses the ledger's table accepts.
const STATUSES: [&str; 9] = [
    "orphan_no_pr", "in_progress", "in_review", "todo", "blocked",
    "pr_closed_unmerged", "worktree_missing", "done", "dropped",
];
const LEASE_DIGEST_PREFIX: &str = "sha256:";

/// What the lease carries instead of a lease ID. A lease ID proves ownership,
/// and a witness store is outside the computers that may hold one.
pub(crate) fn lease_digest(lease: &str) -> String {
    format!("{LEASE_DIGEST_PREFIX}{}", hex::encode(Sha256::digest(lease)))
}

pub(crate) fn is_lease_digest(text: &str) -> bool {
    text.strip_prefix(LEASE_DIGEST_PREFIX)
        .is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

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
    /// `lease_digest` of the lease ID, never the ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) lease_id: Option<String>,
    /// Time the claim had left. Never a wall time, since clocks differ.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ttl_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pr_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) receipt: Option<String>,
    /// The holder's normalized file scope, while the claim is held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) scope: Option<Vec<String>>,
    /// Head commit of the completed work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) head_sha: Option<String>,
}

impl ClaimRecord {
    pub(crate) fn version(&self) -> (u64, u64) {
        (self.term, self.rev)
    }

    /// Whether every ledger can apply this record from a log at term `newest`.
    pub(crate) fn valid(&self, newest: u64) -> bool {
        let bounded = |text: &Option<String>, max: usize| {
            text.as_ref().is_none_or(|t| !t.is_empty() && t.len() <= max)
        };
        let held = self.lease_id.is_some();
        let closed = matches!(self.status.as_str(), "done" | "dropped");
        (1..=newest).contains(&self.term)
            && (1..=MAX_VERSION).contains(&self.rev)
            && self.fence >= 0
            && self.item.len() == 16
            && self.item.bytes().all(|b| b.is_ascii_hexdigit())
            && STATUSES.contains(&self.status.as_str())
            // A claim has a holder, a digest and a time left, or none of them.
            && held == self.worker.is_some()
            && held == self.ttl_ms.is_some()
            && (held || self.node.is_none())
            && self.scope.as_ref().is_none_or(|scope| {
                held && !scope.is_empty()
                    && crate::backlog::file_scope::normalize(scope).is_ok_and(|normal| normal == *scope)
            })
            && !(held && closed)
            && closed == self.receipt.is_some()
            && self.ttl_ms.is_none_or(|ttl| (0..=MAX_LEASE_TTL_S * 1000).contains(&ttl))
            && self.lease_id.as_deref().is_none_or(is_lease_digest)
            && bounded(&self.node, MAX_NODE_BYTES)
            && bounded(&self.worker, MAX_WORKER_BYTES)
            && bounded(&self.pr_url, MAX_PR_URL_BYTES)
            // Escaping them would outgrow the settlement reserve.
            && !self.pr_url.as_deref().is_some_and(|url| url.contains(['"', '\\']))
            && bounded(&self.receipt, MAX_RECEIPT_BYTES)
            && self.receipt.as_deref().is_none_or(|text| receipt_fits(text, &self.status))
            && self.head_sha.as_deref().is_none_or(is_head_sha)
    }
}

pub(crate) fn is_head_sha(sha: &str) -> bool {
    (7..=64).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The receipt constraints of the ledger's table.
fn receipt_fits(text: &str, status: &str) -> bool {
    serde_json::from_str::<crate::backlog::TerminalReceipt>(text).is_ok_and(|r| {
        let kinds: &[&str] = match status {
            "done" => &["merged_pr", "already_merged_history", "completed_by_claim"],
            _ => &["dropped_by_owner", "dropped_by_ariel", "superseded_by"],
        };
        kinds.contains(&r.kind.as_str()) && !r.reference.trim().is_empty() && !r.note.trim().is_empty()
    })
}

impl ClaimLog {
    pub(super) fn valid(&self) -> bool {
        (1..=MAX_VERSION).contains(&self.term)
            && self.items.iter().all(|(id, r)| !id.is_empty() && id.len() <= 32 && r.valid(self.term))
            && Self::fits(&self.items, false)
    }

    /// Whether two records of one version differ in nothing but the token, which
    /// `absorb` can raise above the one the record was written with.
    fn same_event(a: &ClaimRecord, b: &ClaimRecord) -> bool {
        *a == ClaimRecord { fence: a.fence, ..b.clone() }
    }

    /// Nothing in `prior` is lost, rewritten or moved backwards.
    pub(super) fn covers(next: Option<&Self>, prior: Option<&Self>) -> bool {
        let Some(prior) = prior else { return true };
        next.is_some_and(|next| {
            next.term >= prior.term
                && prior.items.iter().all(|(id, old)| {
                    next.items.get(id).is_some_and(|new| {
                        new.fence >= old.fence
                            && new.item == old.item
                            && (new.version() > old.version() || Self::same_event(new, old))
                    })
                })
        })
    }

    /// `false` if the two hold different records under one version, disagree on
    /// what an ID names, or do not fit the claim budget together. The newer record
    /// wins, but each token stays at the highest value either log has given out.
    pub(super) fn absorb(kept: &mut Option<Self>, other: Option<&Self>) -> bool {
        let Some(other) = other else { return true };
        let kept = kept.get_or_insert_with(|| other.clone());
        kept.term = kept.term.max(other.term);
        for (id, record) in &other.items {
            let entry = kept.items.entry(id.clone()).or_insert_with(|| record.clone());
            if record.item != entry.item {
                return false;
            }
            let fence = entry.fence.max(record.fence);
            if record.version() > entry.version() {
                entry.clone_from(record);
            } else if record.version() == entry.version() && !Self::same_event(record, entry) {
                return false;
            }
            entry.fence = fence;
        }
        Self::fits(&kept.items, false)
    }

    fn live(items: &BTreeMap<String, ClaimRecord>) -> usize {
        items.values().filter(|r| r.lease_id.is_some()).count()
    }

    /// Whether `items` fits the claim budget. A new claim also has to leave room
    /// for every live claim to complete.
    pub(crate) fn fits(items: &BTreeMap<String, ClaimRecord>, new_claim: bool) -> bool {
        let reserve = if new_claim { Self::live(items).saturating_mul(SETTLE_RESERVE_BYTES) } else { 0 };
        serde_json::to_vec(items).is_ok_and(|b| b.len().saturating_add(reserve) <= CLAIM_LOG_BYTES)
    }
}

impl Lease {
    /// Starts a new claim term if another owner came between `old` and this lease.
    pub(super) fn retake_claims(&mut self, old: &Lease) {
        let term = |lease: &Lease| lease.backlog.as_ref().map(|log| log.term);
        let replaced = old.owner_node != self.owner_node || term(old) != term(self);
        if let Some(log) = self.backlog.as_mut().filter(|_| replaced) {
            log.term = self.epoch;
        }
    }
}

impl Lease {
    /// Whether peers accept this lease and `spare` more settlements would still fit.
    pub(super) fn leaves_room(&self, spare: usize) -> bool {
        let reserve = spare.saturating_mul(SETTLE_RESERVE_BYTES);
        serde_json::to_vec(self)
            .is_ok_and(|b| b.len().saturating_add(reserve) <= MAX_BYTES - LEASE_MARGIN_BYTES)
    }

    /// Whether a schedule reservation on this lease still lets claims settle.
    /// `pending` are records committed but not yet published. The log must have
    /// room both with and without them, at their real size: a successor of an
    /// unpublished release still holds the larger claim. One more claim may be
    /// staging, so keep room for it too.
    pub(super) fn leaves_claim_room(&self, pending: Vec<(String, ClaimRecord)>) -> bool {
        let roomy = |lease: &Self| {
            lease.backlog.as_ref().is_none_or(|log| lease.leaves_room(ClaimLog::live(&log.items) + 2))
        };
        let mut next = self.clone();
        if let Some(log) = next.backlog.as_mut() {
            log.items.extend(pending);
        }
        roomy(self) && roomy(&next)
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

    /// The claim term, only while this computer holds the lease. Never writes.
    pub(crate) fn claim_term(&self) -> Option<u64> {
        let state = self.admission(&self.lease_links()?)??;
        Some(state.local.lease?.backlog?.term)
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

    /// Whether the whole lease can be published with `items` as its claim log.
    /// Checked before the ledger commits, so no change is staged that cannot go out.
    pub(crate) fn claims_publishable(
        &self, items: &BTreeMap<String, ClaimRecord>, new_claim: bool,
    ) -> bool {
        let Some(mut lease) = self.lease_links().and_then(|group| self.admission(&group))
            .flatten().and_then(|state| state.local.lease) else {
            return false;
        };
        let Some(log) = lease.backlog.as_mut() else { return false };
        log.items.clone_from(items);
        let spare = if new_claim { ClaimLog::live(items) } else { 0 };
        lease.leaves_room(spare)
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
            // A record of another term was made under a lease this one replaced.
            if record.term != log.term
                || log.items.get(&id).is_some_and(|kept| kept.version() >= record.version())
            {
                return Err(Refused);
            }
            log.items.insert(id, record);
        }
        let fits = ClaimLog::fits(&log.items, false);
        if fits && !log.valid() {
            eprintln!("fw-daemon: backlog claim record is invalid; the claim was not replicated");
            return Err(Refused);
        }
        // Peers refuse a larger lease. Say so before any of them stores it.
        if !fits || !next.leaves_room(0) {
            eprintln!("fw-daemon: backlog claim log is full; the claim was not replicated");
            return Err(Refused);
        }
        let mut failure = Refused;
        f.replicate(&group, &state, next, VoteKind::Claim, || failure = Unknown).ok_or(failure)
    }
}
