#![forbid(unsafe_code)]

//! One fixed, reciprocal group. Every launch is reserved on every eligible
//! successor before dispatch. A takeover can omit only the old owner. That
//! machine cannot stand for election again until the group has resynchronized.
use crate::{
    storage,
    workload_balancer::{PeerEndpoint, WorkloadBalancer},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

mod coordinator;
#[cfg(test)]
pub(crate) mod tests;

const TTL_SECS: u64 = 45;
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
    // High water per schedule and durable item reservations. No peer prompts,
    // local paths or credentials cross this boundary. Never evict on overflow.
    claims: BTreeMap<String, i64>,
}

impl Lease {
    fn valid(&self) -> bool {
        self.epoch > 0
            && self.lease_ttl_secs == TTL_SECS
            && self.updated_at_secs > 0
            && self.updated_at_secs.checked_add(TTL_SECS as i64) == Some(self.expires_at_secs)
            && self.scopes == SCOPES
            && self.members.len() >= 2
            && self.members.iter().all(|id| valid_id(id))
            && self.members.contains(&self.owner_node)
            && [&self.excluded, &self.successor]
                .into_iter()
                .flatten()
                .all(|id| self.members.contains(id) && id != &self.owner_node)
            && (self.draining || self.successor.is_none())
            && self.claims.iter().all(|(k, v)| valid_id(k) && *v >= 0)
    }

    fn active(&self, node: &str, now: i64) -> bool {
        !self.draining
            && self.owner_node == node
            && (self.updated_at_secs..self.expires_at_secs).contains(&now)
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
        if stamp < 0 || self.claims.get(&key).is_some_and(|v| *v >= stamp) {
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
        self.local.lease = Some(next);
        Some(())
    }
}

pub(crate) struct Fence {
    #[cfg(test)]
    remote: Mutex<Option<std::sync::Weak<WorkloadBalancer>>>,
    root: PathBuf,
    stopping: AtomicBool,
    polling: AtomicBool,
    outgoing: Mutex<()>,
    ready: Mutex<Option<u64>>,
}

impl Fence {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            #[cfg(test)]
            remote: Mutex::new(None),
            root: root.into(),
            stopping: AtomicBool::new(false),
            polling: AtomicBool::new(false),
            outgoing: Mutex::new(()),
            ready: Mutex::new(None),
        }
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
        self.change(|s| {
            if s != prior {
                return None;
            }
            s.accept(next)
        })
    }
}
