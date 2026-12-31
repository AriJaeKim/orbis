//! Main and backup computers for shared, non-secret configuration.
//!
//! Each computer chooses which linked peer it trusts as Main and Backup. A role
//! announced by a peer is displayed but never grants it authority here. Only Main
//! creates revisions, so a backup can serve its verified copy without diverging.
//!
//! A snapshot hash is not a signature. Main therefore never applies a peer's copy,
//! and a worker accepts a relayed copy only from the Main it has already synced with.
#![forbid(unsafe_code)]

use crate::{
    storage,
    tailnet_dispatch::{ConfigSyncFetch, Failure},
    toggles::{SyncableConfigSnapshot, ToggleStore},
    workload_balancer::{PeerEndpoint, WorkloadBalancer},
};
use chrono::Utc;
use fw_core::config_sync::{Envelope, MAX_REVISION, PeerRole, SCHEMA_VERSION, valid_node_id};
use fw_http_proto::{Head, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

mod transfer;
pub(crate) use transfer::ref_prefix;
#[cfg(test)]
mod tests;

/// Below the 256 KiB peer reply limit, with room for the wrapper.
pub(crate) const MAX_BYTES: usize = 240 * 1024;
const FILE: &str = "config-sync.json";
/// A damaged or hostile peer cannot exhaust the revision range in one step.
const MAX_REVISION_JUMP: u64 = 1_000_000;

type Code = &'static str;
/// The raw value is hashed as received. [`SyncableConfigSnapshot::decode`] gates its use.
pub(crate) type Snapshot = Envelope<Value>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AuthoritySource {
    Main,
    BackupFallback,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    schema_version: u8,
    node_id: String,
    role: PeerRole,
    /// Linked peers with a role other than worker.
    peers: BTreeMap<String, PeerRole>,
    snapshot: Option<Snapshot>,
    last_sync_at_ms: Option<i64>,
}

impl State {
    fn peer_with(&self, role: PeerRole) -> Option<&str> {
        let mut found = self.peers.iter().filter(|(_, r)| **r == role);
        found.next().map(|(name, _)| name.as_str())
    }

    fn unconfigured(&self) -> bool {
        self.role == PeerRole::Worker && self.peer_with(PeerRole::Main).is_none()
    }

    fn valid(&self) -> bool {
        let holders = |role| {
            usize::from(self.role == role) + self.peers.values().filter(|r| **r == role).count()
        };
        self.schema_version == SCHEMA_VERSION
            && valid_node_id(&self.node_id)
            && holders(PeerRole::Main) <= 1
            && holders(PeerRole::Backup) <= 1
            && self.snapshot.as_ref().is_none_or(|s| s.verify().is_ok())
    }

    fn assign(&mut self, peer: Option<&str>, role: PeerRole) {
        let old_main = self.peer_with(PeerRole::Main).map(String::from);
        if role != PeerRole::Worker {
            // One Main and one Backup. The previous holder becomes a worker.
            self.peers.retain(|_, held| *held != role);
            if self.role == role {
                self.role = PeerRole::Worker;
            }
        }
        match peer {
            None => self.role = role,
            Some(name) => {
                self.peers.remove(name);
                if role != PeerRole::Worker {
                    self.peers.insert(name.into(), role);
                }
            }
        }
        // Revisions from different authorities cannot be compared. A computer that
        // becomes Main keeps its copy so its first revision is higher.
        let main = self.peer_with(PeerRole::Main).map(String::from);
        if main.is_some() && main != old_main {
            self.snapshot = None;
            self.last_sync_at_ms = None;
        }
    }
}

/// The one reading of `config-sync.json`. An incomplete or unverifiable store
/// is rejected, never treated as empty.
fn decode_state(bytes: &[u8]) -> Option<State> {
    let state: State = serde_json::from_slice(bytes).ok()?;
    state.valid().then_some(state)
}

/// The stored snapshot, for read-only consumers of the sync store.
pub(crate) fn stored_snapshot(bytes: &[u8]) -> Option<Option<Snapshot>> {
    // Serde reads a missing `Option` as `None`. Only an explicit null is empty.
    serde_json::from_slice::<Value>(bytes).ok()?.get("snapshot")?;
    decode_state(bytes).map(|state| state.snapshot)
}

/// Reply to a peer. `authority_source` is absent when this computer isn't an authority.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Wire {
    schema_version: u8,
    node_id: Option<String>,
    role: PeerRole,
    authority_source: Option<AuthoritySource>,
    snapshot: Option<Snapshot>,
    /// When present, snapshot.config contains just the changed fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delta: Option<transfer::Delta>,
}

enum Reply {
    Unreachable,
    Refused,
    Ready(Box<Wire>),
}

struct Seen {
    role: Option<PeerRole>,
    status: Code,
}

// Keep polling the peer during the cooldown. Its Main selection may change
// without changing its advertised role or copy, so retry even an identical pair.
const REJECTED_PUSH_RETRY: Duration = Duration::from_secs(60);

struct RejectedPush {
    endpoint: PeerEndpoint,
    digest: String,
    remote_tag: String,
    retry_at: Instant,
}

#[derive(Default)]
struct Live {
    rejected_pushes: BTreeMap<String, RejectedPush>,
    peers: BTreeMap<String, Seen>,
    /// Cached verified `(ETag, Wire)` per peer for `If-None-Match` / `304 Not Modified`.
    peer_etags: BTreeMap<String, (String, Wire)>,
    /// Previous revisions available as bases, newest last. Never persisted.
    bases: VecDeque<Snapshot>,
    /// The peer that supplied the current copy, when Main did not.
    fallback: bool,
    synced: Option<i64>,
    error: Option<Code>,
    /// Bumped whenever role, peers, or an incoming push supersedes in-flight cycles.
    epoch: u64,
}

/// Simulated peers, each with the name it knows this computer by.
#[cfg(test)]
type Remotes = BTreeMap<String, (Arc<WorkloadBalancer>, String)>;

type Stamp = (u64, SystemTime);

pub(crate) struct ConfigSync {
    root: PathBuf,
    /// One outgoing cycle at a time. Never held while serving a peer.
    run: Mutex<()>,
    polling: AtomicBool,
    live: Mutex<Live>,
    /// The verified state behind the owner's status, with the file stamp it was read at.
    viewed: Mutex<Option<(Stamp, Arc<State>)>>,
    #[cfg(test)]
    remote: Mutex<Option<Remotes>>,
    #[cfg(test)]
    entered_cycle: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

#[cfg(test)]
impl ConfigSync {
    /// Makes every peer unreachable without waiting for a real connection to fail.
    pub(crate) fn simulate_offline(&self) {
        *locked(&self.remote) = Some(Remotes::new());
    }

    pub(crate) fn arm_cycle_entered(&self) -> std::sync::mpsc::Receiver<()> {
        let (tx, rx) = std::sync::mpsc::channel();
        *locked(&self.entered_cycle) = Some(tx);
        rx
    }

    fn notify_cycle_entered(&self) {
        if let Some(tx) = locked(&self.entered_cycle).take() {
            let _ = tx.send(());
        }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const UNAVAILABLE: Code = "config_sync_store_unavailable";

include!("config_sync/settings.rs");

include!("config_sync/balancing.rs");
