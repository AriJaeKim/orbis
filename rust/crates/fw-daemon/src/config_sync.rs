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
    http::{Head, Response, etag, json_bytes_response},
    storage,
    tailnet_dispatch::{ConfigSyncFetch, Failure},
    toggles::{SyncableConfigSnapshot, ToggleStore},
    workload_balancer::{PeerEndpoint, WorkloadBalancer},
};
use chrono::Utc;
use fw_core::config_sync::{Envelope, MAX_REVISION, PeerRole, SCHEMA_VERSION, valid_node_id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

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

/// Reply to a peer. `authority_source` is absent when this computer isn't an authority.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Wire {
    schema_version: u8,
    node_id: Option<String>,
    role: PeerRole,
    authority_source: Option<AuthoritySource>,
    snapshot: Option<Snapshot>,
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

#[derive(Default)]
struct Live {
    peers: BTreeMap<String, Seen>,
    /// Cached verified `(ETag, Wire)` per peer for `If-None-Match` / `304 Not Modified`.
    peer_etags: BTreeMap<String, (String, Wire)>,
    /// The peer that supplied the current copy, when Main did not.
    fallback: bool,
    synced: Option<i64>,
    error: Option<Code>,
}

fn if_none_match_matches(header: &str, current_tag: &str) -> bool {
    let trimmed = header.trim();
    if trimmed == "*" {
        return true;
    }
    trimmed.split(',').any(|candidate| {
        let token = candidate.trim();
        let normalized = token.strip_prefix("W/").unwrap_or(token);
        normalized == current_tag
    })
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
}

#[cfg(test)]
impl ConfigSync {
    /// Makes every peer unreachable without waiting for a real connection to fail.
    pub(crate) fn simulate_offline(&self) {
        *locked(&self.remote) = Some(Remotes::new());
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const UNAVAILABLE: Code = "config_sync_store_unavailable";

impl ConfigSync {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.into(),
            run: Mutex::default(),
            polling: AtomicBool::new(false),
            live: Mutex::default(),
            viewed: Mutex::default(),
            #[cfg(test)]
            remote: Mutex::default(),
        }
    }

    fn toggles(&self) -> ToggleStore {
        ToggleStore::new(&self.root)
    }

    /// `None` until a role is chosen. A damaged file is an error, never a default.
    fn read(&self) -> Result<Option<State>, Code> {
        let load = || -> Option<Option<State>> {
            storage::verify_dir_no_reparse(&self.root).ok()?;
            let path = self.root.join(FILE);
            if !storage::regular_exists_no_follow(&path).ok()? {
                return Some(None);
            }
            let bytes = storage::read(&path, MAX_BYTES + 16 * 1024).ok()?;
            let state: State = serde_json::from_slice(&bytes).ok()?;
            state.valid().then_some(Some(state))
        };
        load().ok_or(UNAVAILABLE)
    }

    /// [`Self::read`] for the polled status. A poll only stats the file. The copy is read
    /// and verified again after the file changes.
    fn read_for_view(&self) -> Result<Option<Arc<State>>, Code> {
        // Taken before the read, so a write in between is picked up by the next poll.
        let stamp = std::fs::symlink_metadata(self.root.join(FILE))
            .ok()
            .filter(|meta| meta.file_type().is_file())
            .and_then(|meta| Some((meta.len(), meta.modified().ok()?)));
        let mut viewed = locked(&self.viewed);
        if let Some((at, state)) = viewed.as_ref()
            && Some(*at) == stamp
        {
            return Ok(Some(state.clone()));
        }
        *viewed = None;
        let state = self.read()?.map(Arc::new);
        *viewed = stamp.zip(state.clone());
        Ok(state)
    }

    /// No network operation while holding the cross-process store lock.
    fn change(
        &self,
        create: bool,
        apply: impl FnOnce(&mut State) -> Result<(), Code>,
    ) -> Result<Option<State>, Code> {
        storage::verify_dir_no_reparse(&self.root).map_err(|_| UNAVAILABLE)?;
        let path = self.root.join(FILE);
        let _guard =
            storage::store_lock(&path.with_extension("json.lock")).map_err(|_| UNAVAILABLE)?;
        let old = self.read()?;
        let mut next = match &old {
            Some(state) => state.clone(),
            None if !create => return Ok(None),
            None => State {
                schema_version: SCHEMA_VERSION,
                node_id: storage::nonce().map_err(|_| UNAVAILABLE)?,
                role: PeerRole::Worker,
                peers: BTreeMap::new(),
                snapshot: None,
                last_sync_at_ms: None,
            },
        };
        apply(&mut next)?;
        if old.as_ref() != Some(&next) {
            let bytes = serde_json::to_vec(&next).map_err(|_| UNAVAILABLE)?;
            if !next.valid() {
                return Err(UNAVAILABLE);
            }
            storage::atomic_private(&path, &bytes).map_err(|_| UNAVAILABLE)?;
            // A same-size write within one clock tick leaves the file stamp unchanged.
            *locked(&self.viewed) = None;
        }
        Ok(Some(next))
    }

    /// Give changed settings on Main a new revision, higher than `above`.
    fn publish(&self, above: Option<u64>) -> Result<Option<State>, Code> {
        self.change(false, |state| {
            if state.role != PeerRole::Main {
                return Ok(());
            }
            let toggles = self.toggles().load().map_err(|_| "toggles_unavailable")?;
            let config = json!(SyncableConfigSnapshot::project(&toggles));
            let old = state.snapshot.as_ref();
            if above.is_none()
                && old.is_some_and(|s| s.source_node_id == state.node_id && s.config == config)
            {
                return Ok(());
            }
            let base = old.map_or(0, |s| s.config_revision).max(above.unwrap_or(0));
            if base >= MAX_REVISION {
                return Err("config_revision_exhausted");
            }
            let now = Utc::now().timestamp_millis();
            let next =
                Envelope::seal(config, base + 1, now, &state.node_id).map_err(|e| e.code())?;
            if serde_json::to_vec(&next).map_or(true, |bytes| bytes.len() > MAX_BYTES) {
                return Err("config_snapshot_too_large");
            }
            state.snapshot = Some(next);
            state.last_sync_at_ms = Some(now);
            Ok(())
        })
    }

    /// Verify, apply, then record a snapshot. Nothing changes if a check fails.
    fn accept(
        &self,
        next: Snapshot,
        trusted: impl FnOnce(&State) -> bool,
    ) -> Result<Option<State>, Code> {
        let now = Utc::now().timestamp_millis();
        let state = self.change(false, |state| {
            // Roles may have changed while the request was in flight.
            if !trusted(state) {
                return Err("peer_not_main");
            }
            next.verify_after(state.snapshot.as_ref())
                .map_err(|e| e.code())?;
            let config =
                SyncableConfigSnapshot::decode(&next.config).ok_or("unsupported_config_field")?;
            // Applying an unchanged snapshot also undoes local edits to shared settings.
            self.toggles().apply_synced(&config, now)?;
            if state.snapshot.as_ref() != Some(&next) {
                state.snapshot = Some(next);
                state.last_sync_at_ms = Some(now);
            }
            Ok(())
        })?;
        locked(&self.live).synced = Some(now);
        Ok(state)
    }

    fn prepare_conditional_cache(&self, peer_name: &str, has_payload: bool) -> Option<(String, Wire)> {
        let require_verify = self
            .toggles()
            .load()
            .map_or(true, |state| {
                state.peer_verify_mode == fw_contract::peer_identity::PeerVerifyMode::Require
            });
        if has_payload || require_verify {
            locked(&self.live).peer_etags.remove(peer_name);
            return None;
        }
        locked(&self.live).peer_etags.get(peer_name).cloned()
    }

    fn send(&self, peer: &PeerEndpoint, payload: Option<&Snapshot>) -> Reply {
        #[cfg(test)]
        if let Some(remotes) = locked(&self.remote).clone() {
            let Some((remote, caller)) = remotes.get(&peer.name) else {
                return Reply::Unreachable;
            };
            let reply = match payload {
                Some(next) => remote.receive_config(caller, next.clone()),
                None => remote.serve_config(),
            };
            return reply.map_or(Reply::Refused, |wire| Reply::Ready(Box::new(wire)));
        }
        // An explicit refusal or invalid reply isn't offline, so it never starts fallback.
        let cached = self.prepare_conditional_cache(&peer.name, payload.is_some());
        let inm = cached.as_ref().map(|(tag, _)| tag.as_str());
        match crate::tailnet_dispatch::config_sync_conditional(&self.toggles(), peer, payload, inm) {
            Err(Failure::Unreachable) => {
                locked(&self.live).peer_etags.remove(&peer.name);
                Reply::Unreachable
            }
            Err(Failure::Refused) => {
                locked(&self.live).peer_etags.remove(&peer.name);
                Reply::Refused
            }
            Ok(ConfigSyncFetch::NotModified { etag: next_tag }) => {
                let Some((prev_tag, wire)) = cached else {
                    return Reply::Refused;
                };
                if let Some(tag) = next_tag.filter(|t| t != &prev_tag) {
                    locked(&self.live).peer_etags.insert(peer.name.clone(), (tag, wire.clone()));
                }
                Reply::Ready(Box::new(wire))
            }
            Ok(ConfigSyncFetch::Body { body, etag: next_tag }) => {
                let Some(wire) = serde_json::from_slice::<Wire>(&body)
                    .ok()
                    .filter(|wire| wire.schema_version == SCHEMA_VERSION)
                else {
                    locked(&self.live).peer_etags.remove(&peer.name);
                    return Reply::Refused;
                };
                if payload.is_none() && let Some(tag) = next_tag {
                    locked(&self.live).peer_etags.insert(peer.name.clone(), (tag, wire.clone()));
                }
                Reply::Ready(Box::new(wire))
            }
        }
    }

    fn see(&self, name: &str, role: Option<PeerRole>, status: Code) {
        locked(&self.live)
            .peers
            .insert(name.into(), Seen { role, status });
    }

    /// Main: read every peer, move above their revisions, then update peers that differ.
    /// Main's own settings always win. One bad peer never blocks the others.
    fn lead(&self, links: &BTreeMap<String, PeerEndpoint>) -> Result<(), Code> {
        let mut state = self.publish(None)?.ok_or(UNAVAILABLE)?;
        let mut ready = Vec::new();
        let mut rival = false;
        for (name, peer) in links {
            match self.send(peer, None) {
                Reply::Unreachable => self.see(name, None, "offline"),
                Reply::Refused => self.see(name, None, "refused"),
                Reply::Ready(wire) => {
                    rival |= wire.role == PeerRole::Main;
                    self.see(name, Some(wire.role), "stale");
                    ready.push((name, peer, wire));
                }
            }
        }
        if rival {
            // Two Mains must not outbid each other. Peers keep the one they chose.
            return Err("another_main");
        }
        let mut healthy = Vec::new();
        for (name, peer, wire) in ready {
            let ours = state.snapshot.as_ref().ok_or(UNAVAILABLE)?;
            let theirs = wire.snapshot.as_ref().filter(|s| s.verify().is_ok());
            if let Some(theirs) = theirs
                && theirs.config_revision >= ours.config_revision
                && theirs != ours
            {
                let revision = theirs.config_revision;
                if revision >= MAX_REVISION || revision - ours.config_revision > MAX_REVISION_JUMP {
                    self.see(name, Some(wire.role), "refused");
                    continue;
                }
                state = self.publish(Some(revision))?.ok_or(UNAVAILABLE)?;
            }
            healthy.push((name, peer, wire));
        }
        let ours = state.snapshot.as_ref().ok_or(UNAVAILABLE)?;
        for (name, peer, wire) in healthy {
            let current = wire.snapshot.as_ref() == Some(ours);
            let reply = (!current).then(|| self.send(peer, Some(ours)));
            let status = match reply {
                None => "in_sync",
                Some(Reply::Ready(ack)) if ack.snapshot.as_ref() == Some(ours) => "in_sync",
                Some(Reply::Unreachable) => "offline",
                // The peer has not selected this computer as Main, or rejected the copy.
                Some(_) => "refused",
            };
            self.see(name, Some(wire.role), status);
        }
        let mut live = locked(&self.live);
        live.synced = Some(Utc::now().timestamp_millis());
        Ok(())
    }

    /// Backup and workers: mirror Main. Only an unreachable Main permits fallback.
    fn follow(&self, state: &State, links: &BTreeMap<String, PeerEndpoint>) -> Result<bool, Code> {
        let Some(main) = state.peer_with(PeerRole::Main) else {
            return if state.role == PeerRole::Backup {
                Err("main_not_selected")
            } else {
                Ok(false)
            };
        };
        let endpoint = links.get(main).ok_or("main_not_linked")?;
        match self.send(endpoint, None) {
            Reply::Refused => {
                self.see(main, None, "refused");
                return Err("main_refused");
            }
            Reply::Ready(wire) => {
                self.see(main, Some(wire.role), "stale");
                let next = wire
                    .snapshot
                    .filter(|_| wire.authority_source == Some(AuthoritySource::Main))
                    .filter(|_| wire.role == PeerRole::Main)
                    .ok_or("main_not_ready")?;
                if wire.node_id.as_ref() != Some(&next.source_node_id) {
                    return Err("snapshot_not_from_main");
                }
                self.accept(next, |s| s.peer_with(PeerRole::Main) == Some(main))?;
                self.see(main, Some(PeerRole::Main), "in_sync");
                return Ok(false);
            }
            Reply::Unreachable => self.see(main, None, "offline"),
        }
        if state.role == PeerRole::Backup {
            return state.snapshot.is_some().then_some(true).ok_or("main_offline");
        }
        let backup = state.peer_with(PeerRole::Backup).ok_or("main_offline")?;
        // `assign` clears the copy when Main changes, so this one identifies the current Main.
        let known = state.snapshot.as_ref().ok_or("main_not_verified")?;
        let endpoint = links.get(backup).ok_or("backup_not_linked")?;
        let wire = match self.send(endpoint, None) {
            Reply::Unreachable => {
                self.see(backup, None, "offline");
                return Err("main_and_backup_offline");
            }
            Reply::Refused => {
                self.see(backup, None, "refused");
                return Err("backup_refused");
            }
            Reply::Ready(wire) => wire,
        };
        self.see(backup, Some(wire.role), "stale");
        let next = wire
            .snapshot
            .filter(|_| wire.role == PeerRole::Backup && wire.authority_source.is_some())
            .ok_or("backup_not_ready")?;
        // The backup may only relay the Main this computer has already synced with.
        if known.source_node_id != next.source_node_id {
            return Err("snapshot_not_from_main");
        }
        // Main could not move above a larger jump when it returns.
        if next.config_revision.saturating_sub(known.config_revision) > MAX_REVISION_JUMP {
            return Err("config_revision_conflict");
        }
        self.accept(next, |s| {
            s.peer_with(PeerRole::Main) == Some(main)
                && s.peer_with(PeerRole::Backup) == Some(backup)
                && s.snapshot.as_ref().is_some_and(|s| s.source_node_id == known.source_node_id)
        })?;
        self.see(backup, Some(PeerRole::Backup), "in_sync");
        Ok(true)
    }
}

impl WorkloadBalancer {
    pub(crate) fn set_sync_role(&self, peer: Option<&str>, role: PeerRole) -> Result<(), Code> {
        if let Some(name) = peer {
            let links = self.sync_links().ok_or("peer_store_unavailable")?;
            if !links.contains_key(name) {
                return Err("unknown_peer");
            }
        }
        let sync = &self.config_sync;
        sync.change(true, |state| {
            state.assign(peer, role);
            Ok(())
        })?;
        *locked(&sync.live) = Live::default();
        sync.publish(None).map(drop)
    }

    pub(crate) fn forget_sync_peer(&self, name: &str) -> Result<(), Code> {
        let sync = &self.config_sync;
        if sync.read()?.is_none() {
            return Ok(());
        }
        sync.change(false, |state| {
            state.peers.remove(name);
            Ok(())
        })?;
        let mut live = locked(&sync.live);
        live.peers.remove(name);
        live.peer_etags.remove(name);
        Ok(())
    }

    /// Run one cycle now. The outcome is reported by [`Self::config_sync_view`].
    pub(crate) fn sync_config(&self) {
        let sync = &self.config_sync;
        let _serial = locked(&sync.run);
        let cycle = || {
            let Some(state) = sync.read()?.filter(|s| !s.unconfigured()) else {
                return Ok(false);
            };
            let links = self.sync_links().ok_or("peer_store_unavailable")?;
            if state.role == PeerRole::Main {
                sync.lead(&links).map(|()| false)
            } else {
                sync.follow(&state, &links)
            }
        };
        let outcome = cycle();
        let mut live = locked(&sync.live);
        live.fallback = outcome == Ok(true);
        live.error = outcome.err();
    }

    pub(crate) fn poll_config_sync(self: &Arc<Self>) {
        let sync = &self.config_sync;
        if matches!(sync.read(), Ok(None)) || sync.polling.swap(true, Ordering::AcqRel) {
            return;
        }
        let b = self.clone();
        let spawned = std::thread::Builder::new()
            .name("config-sync".into())
            .spawn(move || {
                b.sync_config();
                b.config_sync.polling.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            sync.polling.store(false, Ordering::Release);
        }
    }

    /// The current copy, for an authenticated peer.
    pub(crate) fn serve_config(&self) -> Result<Wire, Code> {
        let sync = &self.config_sync;
        let mut state = sync.read()?;
        if state.as_ref().is_some_and(|s| s.role == PeerRole::Main) {
            state = sync.publish(None)?;
        }
        let role = state.as_ref().map_or(PeerRole::Worker, |s| s.role);
        let fallback = locked(&sync.live).fallback;
        Ok(Wire {
            schema_version: SCHEMA_VERSION,
            node_id: state.as_ref().map(|s| s.node_id.clone()),
            role,
            authority_source: match role {
                PeerRole::Backup if fallback => Some(AuthoritySource::BackupFallback),
                PeerRole::Main | PeerRole::Backup => Some(AuthoritySource::Main),
                PeerRole::Worker => None,
            },
            snapshot: state.and_then(|s| s.snapshot),
        })
    }

    /// HTTP response for `GET /v1/peers?scope=config_sync` with `ETag` and `304 Not Modified`.
    pub(crate) fn serve_config_http(&self, head: &Head<'_>) -> Result<Response, Code> {
        let wire = self.serve_config()?;
        let body = serde_json::to_vec(&wire).map_err(|_| UNAVAILABLE)?;
        let tag = etag(&body);
        if head
            .if_none_match
            .is_some_and(|inm| if_none_match_matches(inm, &tag))
        {
            return Ok(Response {
                status: 304,
                headers: vec![
                    ("Cache-Control", "no-store".into()),
                    ("X-Content-Type-Options", "nosniff".into()),
                    ("Connection", "close".into()),
                    ("ETag", tag),
                ],
                body: Vec::new(),
            });
        }
        let mut response = json_bytes_response(200, body);
        response.headers.push(("ETag", tag));
        Ok(response)
    }

    /// Accept a push only from the linked peer selected as Main on this computer.
    pub(crate) fn receive_config(&self, sender: &str, next: Snapshot) -> Result<Wire, Code> {
        let sync = &self.config_sync;
        sync.accept(next, |s| s.peer_with(PeerRole::Main) == Some(sender))?
            .ok_or("peer_not_main")?;
        {
            let mut live = locked(&sync.live);
            live.fallback = false;
            live.error = None;
        }
        sync.see(sender, Some(PeerRole::Main), "in_sync");
        self.serve_config()
    }

    /// Status for the owner. Adds the chosen role and sync status to each peer row.
    pub(crate) fn config_sync_view(&self, peers: &mut [Value]) -> Value {
        let sync = &self.config_sync;
        let (state, store_error) = match sync.read_for_view() {
            Ok(state) => (state, None),
            Err(code) => (None, Some(code)),
        };
        let state = state.as_deref();
        let live = locked(&sync.live);
        for row in peers {
            let name = row["node_id"].as_str().unwrap_or_default().to_owned();
            let seen = live.peers.get(&name);
            let role = state.and_then(|s| s.peers.get(&name));
            row["role"] = json!(role.copied().unwrap_or_default());
            row["announced_role"] = json!(seen.and_then(|s| s.role));
            row["sync_status"] = json!(seen.map_or("unknown", |s| s.status));
        }
        let error = store_error.or(live.error);
        let snapshot = state.and_then(|s| s.snapshot.as_ref());
        let role = state.map_or(PeerRole::Worker, |s| s.role);
        let unconfigured = state.is_none_or(State::unconfigured);
        let status = if error.is_some() {
            "stale"
        } else if unconfigured {
            "unconfigured"
        } else if live.fallback {
            "fallback_active"
        } else if snapshot.is_some() && live.synced.is_some() {
            "in_sync"
        } else {
            "stale"
        };
        let peer = |role| state.and_then(|s| s.peer_with(role));
        let authority = match role {
            _ if unconfigured => None,
            PeerRole::Main => Some("local"),
            PeerRole::Backup if live.fallback => Some("local"),
            _ if live.fallback => peer(PeerRole::Backup),
            _ => peer(PeerRole::Main),
        };
        let source = authority.map(|_| {
            if live.fallback {
                AuthoritySource::BackupFallback
            } else {
                AuthoritySource::Main
            }
        });
        json!({
            "schema_version": SCHEMA_VERSION,
            "local_node_id": state.map(|s| &s.node_id),
            "local_role": role,
            "active_authority": authority,
            "authority_source": source,
            "config_revision": snapshot.map_or(0, |s| s.config_revision),
            "config_sha256": snapshot.map(|s| &s.sha256),
            "updated_at_ms": snapshot.map(|s| s.updated_at_ms),
            "last_sync_at_ms": live.synced.or(state.and_then(|s| s.last_sync_at_ms)),
            "fallback_active": live.fallback,
            "status": status,
            "error": error,
        })
    }
}

#[cfg(test)]
mod etag_tests {
    use super::*;

    fn req_head(inm: Option<&str>) -> Vec<u8> {
        let mut raw = String::from("GET /v1/peers?scope=config_sync HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        if let Some(tag) = inm {
            raw.push_str(&format!("If-None-Match: {tag}\r\n"));
        }
        raw.push_str("\r\n");
        raw.into_bytes()
    }

    #[test]
    fn config_sync_http_returns_etag_and_compact_304_until_changed() {
        let root = crate::storage::tests::temp_root("config-sync-etag");
        let b = WorkloadBalancer::new(root.clone());
        b.set_sync_role(None, PeerRole::Main).unwrap();

        let raw_first = req_head(None);
        let head_first = crate::http::parse_head(&raw_first).unwrap();
        let r200 = b.serve_config_http(&head_first).unwrap();
        assert_eq!(r200.status, 200);
        let tag = r200.header("ETag").expect("ETag header").to_owned();
        assert!(!r200.body.is_empty());

        // Matching If-None-Match returns 304 Not Modified with empty body and wire size <= 512 B.
        let raw_304 = req_head(Some(&tag));
        let head_304 = crate::http::parse_head(&raw_304).unwrap();
        let r304 = b.serve_config_http(&head_304).unwrap();
        assert_eq!(r304.status, 304);
        assert!(r304.body.is_empty());
        assert_eq!(r304.header("ETag"), Some(tag.as_str()));
        let wire_bytes = r304.to_bytes();
        assert!(
            wire_bytes.len() <= 512,
            "304 response exceeded 512 B: {} B",
            wire_bytes.len()
        );

        // Comma-separated list and wildcard If-None-Match also trigger 304.
        let list = format!("\"deadbeef\", {tag}");
        let raw_list = req_head(Some(&list));
        assert_eq!(b.serve_config_http(&crate::http::parse_head(&raw_list).unwrap()).unwrap().status, 304);
        let raw_star = req_head(Some("*"));
        assert_eq!(b.serve_config_http(&crate::http::parse_head(&raw_star).unwrap()).unwrap().status, 304);

        // Mutating synced config changes the ETag and returns 200 with updated snapshot.
        let patch = serde_json::from_value(json!({"burn_mode_models": {"org-new": true}})).unwrap();
        b.config_sync.toggles().apply_patch(&patch, 2).unwrap();
        let r_changed = b.serve_config_http(&head_304).unwrap();
        assert_eq!(r_changed.status, 200);
        let new_tag = r_changed.header("ETag").expect("new ETag");
        assert_ne!(new_tag, tag);

        // Switching to peer_verify_mode = Require clears cached peer_etags and suppresses If-None-Match.
        let wire = b.serve_config().unwrap();
        locked(&b.config_sync.live)
            .peer_etags
            .insert("main.example.org".into(), (tag.clone(), wire));
        assert!(b.config_sync.prepare_conditional_cache("main.example.org", false).is_some());
        let require_patch = serde_json::from_value(json!({"peer_verify_mode": "require"})).unwrap();
        b.config_sync.toggles().apply_patch(&require_patch, 3).unwrap();
        assert!(b.config_sync.prepare_conditional_cache("main.example.org", false).is_none());
        assert!(!locked(&b.config_sync.live).peer_etags.contains_key("main.example.org"));
        let _ = std::fs::remove_dir_all(root);
    }
}
