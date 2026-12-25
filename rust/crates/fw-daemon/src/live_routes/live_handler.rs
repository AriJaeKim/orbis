//! HTTP handlers for `/v1/live` and `/v1/fleet/peers`.
use super::fleet_peers::effective_peer_local_llms;
use super::helpers::default_fw_dir;
use super::live_cache::{LiveBody, LiveQuery};
use super::live_payload::LiveInputs;
use super::services::{BuildState, Hit, LiveServices, SnapshotRequest};
use crate::{
    http::{Head, Response, SCHEMA_VERSION, Snapshot, error, json_response},
    schedules::ScheduleAccess,
    toggles::ToggleStore,
};
use chrono::{DateTime, Utc};
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const LIVE_BUILD_WAIT: Duration = Duration::from_secs(5);

/// Handle `GET/HEAD /v1/fleet/peers`.
pub(crate) fn respond_fleet_peers(
    head: &Head<'_>,
    toggles: Option<&ToggleStore>,
    live: Option<&LiveServices>,
) -> Response {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let fleet_sharing = crate::toggles::FleetSharingConfig::from_store(toggles);
    let share_tailscale_local_llms = fleet_sharing.local_llms;
    let mut nodes = live
        .and_then(|s| s.fleet_peers.as_ref())
        .map(|backend| backend.list_peers())
        .unwrap_or_default();
    for node in &mut nodes {
        if !effective_peer_local_llms(&fleet_sharing, node) {
            node.local_llms.clear();
        }
    }
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": !nodes.is_empty(),
            "share_tailscale_local_llms": share_tailscale_local_llms,
            "fleet_sharing": fleet_sharing,
            "nodes": nodes,
            "peers": nodes,
        }),
    )
}

/// Handle `GET/HEAD /v1/live`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn respond_live(
    head: &Head<'_>,
    snap: &Snapshot<'_>,
    toggles: Option<&ToggleStore>,
    live: Option<&LiveServices>,
    daemon_dir: Option<&Path>,
    skill_dir: Option<&Path>,
    coach_lessons_path: Option<&Path>,
    schedules: Option<&ScheduleAccess>,
    policy_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Response {
    if crate::demo::is_demo_snapshot(snap.status) || crate::demo::is_demo_query(head.query) {
        for pair in head.query.unwrap_or_default().split('&') {
            if !crate::demo::is_demo_query(Some(pair))
                && let Err(response) = LiveQuery::parse(Some(pair))
            {
                return response;
            }
        }
        let mut value = json!({
            "schema_version": SCHEMA_VERSION,
            "generated_at": now.to_rfc3339(),
            "status": crate::demo::synthetic_status(now),
            "providers": crate::demo::synthetic_providers(),
        });
        crate::demo::label(&mut value);
        return json_response(200, &value);
    }
    let LiveQuery { refresh, view } = match LiveQuery::parse(head.query) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let effective_daemon_dir = daemon_dir.or_else(|| live.and_then(|s| s.daemon_dir.as_deref()));
    let default_fw = default_fw_dir();
    let inputs = LiveInputs {
        status: snap.status,
        providers: snap.providers,
        toggles,
        live,
        daemon_dir: effective_daemon_dir,
        skill_dir: skill_dir
            .or_else(|| live.and_then(|s| s.skill_dir.as_deref()))
            .or_else(|| effective_daemon_dir.and_then(Path::parent)),
        fw_dir: live
            .and_then(|s| s.fw_dir.as_deref())
            .or(default_fw.as_deref()),
        lessons_path: coach_lessons_path
            .or_else(|| live.and_then(|s| s.coach_lessons_path.as_deref())),
        schedules,
        policy_dir,
    };
    let Some(services) = live else {
        return LiveBody::new(inputs.build(refresh, now)).respond(head, view);
    };
    if refresh {
        {
            let mut guard = services.cache();
            guard.invalidate();
            guard.misses = guard.misses.saturating_add(1);
        }
        return LiveBody::new(inputs.build(true, now)).respond(head, view);
    }
    let deadline = Instant::now() + LIVE_BUILD_WAIT;
    let mut fp = inputs.fingerprint();
    let build = loop {
        let mut guard = services.cache();
        match guard.hit(&fp, snap.status, snap.providers, services.snapshot_cache_ttl, services.snapshot_stale_window) {
            Some(Hit::Fresh(body)) => {
                drop(guard);
                return body.respond(head, view);
            }
            Some(Hit::Stale { body, status_changed }) => {
                // Answer now. At most one thread reruns the probes for the next poll.
                let build = match guard.build(&fp, snap.status, snap.providers) {
                    SnapshotRequest::Produce(build) => Some(build),
                    SnapshotRequest::Wait(_) => None,
                };
                drop(guard);
                if let Some(build) = build {
                    inputs.rebuild_in_background(services, build, Arc::clone(&body));
                }
                let current = status_changed
                    .then(|| body.with_status(snap.status, inputs.pre_reset_burn(now)))
                    .flatten();
                return current.as_ref().unwrap_or(&body).respond(head, view);
            }
            None => {}
        }
        let generation = guard.generation;
        let result = match guard.build(&fp, snap.status, snap.providers) {
            SnapshotRequest::Produce(build) => break build,
            SnapshotRequest::Wait(result) => result,
        };
        drop(guard);
        let outcome = result.wait(deadline.saturating_duration_since(Instant::now()));
        if matches!(outcome, BuildState::Pending) || Instant::now() >= deadline {
            return error(503, "live_snapshot_timeout");
        }
        let current = inputs.fingerprint();
        if let BuildState::Complete(body) = outcome
            && fp == current
        {
            let mut guard = services.cache();
            if generation == guard.generation {
                guard.hits = guard.hits.saturating_add(1);
                drop(guard);
                return body.respond(head, view);
            }
        }
        // A mutation or a changed file stamp requires a fresh lookup.
        fp = current;
    };
    let body = Arc::new(LiveBody::new(inputs.build(false, now)));
    services.cache().publish(build, &body);
    body.respond(head, view)
}

pub(super) fn parse_refresh_query(query: Option<&str>) -> Result<bool, Response> {
    let Some(q) = query else {
        return Ok(false);
    };
    if q.is_empty() {
        return Ok(false);
    }
    let mut refresh = false;
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((k, v)) = pair.split_once('=') else {
            return Err(error(400, "invalid_query"));
        };
        if k != "refresh" {
            return Err(error(400, "unknown_query_param"));
        }
        refresh = match v {
            "1" | "true" | "yes" => true,
            "0" | "false" | "no" => false,
            _ => return Err(error(400, "invalid_refresh")),
        };
    }
    Ok(refresh)
}
