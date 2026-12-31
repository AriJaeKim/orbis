//! Pairwise, project-scoped metadata. Never import peer data into the queue.
#![forbid(unsafe_code)]
use super::*;
use crate::{
    backlog::Ledger,
    backlog_bookmarks::{BookmarkStore, Verdict},
    peer_identity::{config, keys::HostKeyStore},
    peer_reconcile::{Error, Projection, Replica, View},
    toggles::{FleetSharingConfig, ToggleState},
};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

fn add_shared_toggles(rows: &mut Projection, state: &ToggleState) -> Result<(), Error> {
    let flags = &state.safety_guardrails;
    rows.add_toggles(flags.signed_junit_merge_receipts, flags.mutation_and_drift_canaries)
}

pub(crate) fn project(
    sharing: &FleetSharingConfig,
    peer: &str,
    (project, repo): (&str, &str),
    origin: &str,
    ledger: &Ledger,
    bookmarks: Option<&BookmarkStore>,
) -> Result<Projection, Error> {
    if project.trim().is_empty()
        || !sharing.shares_metadata(peer)
        || !sharing.shared_project_ids.iter().any(|id| id == project)
    {
        return Err(Error::Disabled);
    }
    let mut rows = Projection::default();
    let mut status = Ok(());
    ledger
        .project_metadata(repo, |id, p| {
            if status.is_ok() {
                status = rows.add(project, origin, id, p);
            }
        })
        .map_err(|_| Error::Storage)?;
    status?;
    // A shared project alone grants no access to the global bookmark store.
    if let Some(store) = bookmarks {
        status = Ok(());
        store
            .visit_metadata(|id, v| {
                let value = match v {
                    Verdict::Build => 4,
                    Verdict::Bookmark => 5,
                };
                if status.is_ok() {
                    status = rows.add("", "bookmarks", id, value);
                }
            })
            .map_err(|_| Error::Storage)?;
        status?;
    }
    Ok(rows)
}

struct Cached {
    view: View,
    refreshed: Instant,
}

type Slot = Arc<Mutex<Option<Cached>>>;
static CACHE: Mutex<VecDeque<(PathBuf, Slot)>> = Mutex::new(VecDeque::new());

fn unavailable() -> Response {
    error(503, "replica_unavailable")
}

fn slot(path: &Path) -> Result<Slot, Response> {
    let mut cache = CACHE.lock().map_err(|_| unavailable())?;
    if let Some(index) = cache.iter().position(|(p, _)| p == path) {
        let entry = cache.remove(index).unwrap();
        let result = entry.1.clone();
        cache.push_back(entry);
        return Ok(result);
    }
    if cache.len() >= 4 {
        let idle = cache
            .iter()
            .position(|(_, s)| Arc::strong_count(s) == 1)
            .ok_or_else(unavailable)?;
        cache.remove(idle);
    }
    let result = Arc::new(Mutex::new(None));
    cache.push_back((path.into(), result.clone()));
    Ok(result)
}

fn replica_error(err: Error) -> Response {
    match err {
        Error::Storage => unavailable(),
        Error::Capacity => error(409, "replica_capacity"),
        Error::Disabled => error(403, "metadata_disabled"),
        _ => error(400, "invalid_replica_frame"),
    }
}

fn with_view<T>(
    store: &ToggleStore,
    peer: &str,
    id: &str,
    force_refresh: bool,
    operation: impl FnOnce(&mut Replica) -> Result<T, Error>,
) -> Result<T, Response> {
    let sharing = FleetSharingConfig::from_store(Some(store));
    if id.trim().is_empty() || !sharing.shares_metadata(peer) {
        return Err(error(403, "metadata_disabled"));
    }
    let projects = shared_projects(Some(store), &sharing.shared_project_ids)?;
    let mut matches = projects
        .iter()
        .filter(|p| p.id == id && !p.repo_tag.trim().is_empty());
    let binding = matches
        .next()
        .filter(|_| matches.next().is_none())
        .ok_or_else(|| error(403, "peer_project_not_shared"))?;
    let root = store.state_dir();
    let origin = HostKeyStore::load_public_view_cached(root)
        .ok_or_else(unavailable)?
        .peer_id;
    let scope =
        serde_json::to_vec(&(&origin, peer, id, &binding.repo_tag)).map_err(|_| unavailable())?;
    let scope: [u8; 32] = Sha256::digest(scope).into();
    let path = root.join(crate::peer_reconcile::database());
    let entry = slot(&path.join(fw_core::peer_envelope::encode_hex(&scope)))?;
    // Never wait on a link that might be calling us back concurrently.
    let mut guard = entry.try_lock().map_err(|_| error(409, "replica_busy"))?;
    let mut cached = guard.take();
    let mut dirty = false;
    if force_refresh
        || cached
            .as_ref()
            .is_none_or(|c| c.refreshed.elapsed() >= Duration::from_secs(10))
    {
        let mut view = match cached {
            Some(c) => c.view,
            None => View::load(&path, &scope, &origin).map_err(|_| unavailable())?,
        };
        let ledger = Ledger::open(root).map_err(|_| unavailable())?;
        let mut rows = project(
            &sharing,
            peer,
            (id, &binding.repo_tag),
            &origin,
            &ledger,
            None,
        )
        .map_err(replica_error)?;
        add_shared_toggles(&mut rows, &store.load().map_err(|_| unavailable())?)
            .map_err(replica_error)?;
        dirty = view
            .refresh(rows, Utc::now().timestamp_millis().max(0) as u64)
            .map_err(replica_error)?;
        cached = Some(Cached {
            view,
            refreshed: Instant::now(),
        });
    }
    let mut current = cached.ok_or_else(unavailable)?;
    let previous = current.view.replica.clock();
    let result = operation(&mut current.view.replica);
    if dirty || previous != current.view.replica.clock() {
        current.view.persist(&path, &scope).map_err(|_| unavailable())?;
    }
    *guard = Some(current);
    result.map_err(replica_error)
}

// The signed 32-byte project tag is part of both binary bodies. Resolve it
// only against locally enrolled IDs, never against a caller-provided repo.
pub(super) fn receive(store: &ToggleStore, peer: &str, body: &[u8]) -> Result<Response, Response> {
    let (tag, frame) = body
        .split_at_checked(crate::peer_reconcile::PROJECT_TAG)
        .ok_or_else(|| error(400, "invalid_replica_frame"))?;
    let sharing = FleetSharingConfig::from_store(Some(store));
    let id = sharing
        .shared_project_ids
        .iter()
        .find(|id| !id.trim().is_empty() && Sha256::digest(id)[..] == *tag)
        .ok_or_else(|| error(403, "peer_project_not_shared"))?;
    let reply = with_view(store, peer, id, false, |r| r.respond(frame))?;
    let body = [tag, reply.as_slice()].concat();
    let mut headers = fw_http_proto::base_headers("no-store");
    headers.push(("Content-Type", "application/octet-stream".into()));
    headers.push(("Content-Length", body.len().to_string()));
    let mut response = Response {
        status: 200,
        headers,
        body,
    };
    let headers = config::sign_for(
        config::RECONCILE,
        store.state_dir(),
        peer,
        &response.body,
        Utc::now().timestamp().max(0) as u64,
    )
    .ok_or_else(unavailable)?;
    response.headers.extend(headers);
    Ok(response)
}

pub(super) fn initiate(b: &WorkloadBalancer, peer: &str, id: &str) -> Result<Response, Response> {
    let store = ToggleStore::new(b.state_dir());
    let endpoint = b
        .backlog_main_link(peer)
        .ok_or_else(|| error(403, "unlinked_peer"))?;
    let start = Instant::now();
    let mut rounds = 0;
    let fingerprint = with_view(&store, peer, id, true, |replica| {
        replica.reconcile(|request| {
            let sharing = FleetSharingConfig::from_store(Some(&store));
            if start.elapsed() > Duration::from_secs(30)
                || !sharing.shares_metadata(peer)
                || !sharing.shared_project_ids.iter().any(|p| p == id)
            {
                return Err(Error::Storage);
            }
            let tag = Sha256::digest(id);
            let message = [&tag[..], request].concat();
            let reply = crate::tailnet_dispatch::reconcile(&store, &endpoint, message)
                .ok_or(Error::Storage)?;
            let frame = reply.strip_prefix(&tag[..]).ok_or(Error::InvalidFrame)?;
            rounds += 1;
            Ok(frame.to_vec())
        })?;
        Ok(fw_core::peer_envelope::encode_hex(&replica.fingerprint()))
    })?;
    Ok(json_response(
        200,
        &json!({"project":id,"rounds":rounds,"fingerprint":fingerprint}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_reconcile_ignores_secrets_and_grants() {
        let mut state = ToggleState {
            default_schedule_model: Some("private/path/secret".into()),
            ..Default::default()
        };
        state.multi_family_approval.enabled = !state.multi_family_approval.enabled;
        state
            .fleet_sharing
            .shared_project_ids
            .push("private".into());
        let mut rows = Projection::default();
        add_shared_toggles(&mut rows, &state).unwrap();
        let mut expected = Projection::default();
        expected.add_toggles(true, true).unwrap();
        assert_eq!(rows, expected);
    }
}
