//! HTTP handlers for `/v1/live` and `/v1/fleet/peers`.
use super::fleet_peers::effective_peer_local_llms;
use super::helpers::default_fw_dir;
use super::live_cache::{LiveBody, LiveQuery, View};
use super::live_payload::LiveInputs;
use super::services::{BuildState, Hit, LiveServices, SnapshotRequest};
use crate::{
    http::{Head, Response, SCHEMA_VERSION, Snapshot, WireResponse, error, json_response},
    schedules::ScheduleAccess,
    toggles::ToggleStore,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const LIVE_BUILD_WAIT: Duration = Duration::from_secs(5);

const LIVE_FIELDS: &[&str] = &[
    "schema_version",
    "generated_at",
    "mode",
    "refresh",
    "status",
    "providers",
    "model_registry",
    "colab",
    "active_prompts",
    "slot_refill",
    "toggles",
    "pre_reset_burn",
    "rag",
    "rag_contents",
    "rag_server",
    "services",
    "fleet",
    "coach_loop",
    "gate_queue",
    "team_gate",
    "scheduled_tasks",
    "fw_schedules",
    "open_prs",
    "merged_prs",
    "backlog",
    "hardware",
    "sensor_envelopes",
    "wave_inhibit",
    "hooks",
    "local_stores",
    "skills",
    "worktrees",
    "collab",
    "tls_group",
];
const PEER_FIELDS: &[&str] = &[
    "schema_version",
    "ok",
    "share_tailscale_local_llms",
    "fleet_sharing",
    "nodes",
    "peers",
];

/// Longest raw `fields` value accepted by a projected read.
const MAX_FIELDS_QUERY_BYTES: usize = 512;

#[derive(Default)]
struct Projection {
    summary: bool,
    fields: Vec<String>,
}

impl Projection {
    fn parse(query: Option<&str>, allowed: &[&str]) -> Result<(Self, String), Response> {
        let mut projection = Self::default();
        if query.is_none_or(str::is_empty) {
            return Ok((projection, String::new()));
        }
        let mut rest = Vec::new();
        let mut summary = None;
        for pair in query.unwrap_or_default().split('&') {
            match pair.split_once('=') {
                Some(("compact" | "summary", flag)) => {
                    let enabled = match flag {
                        "1" => true,
                        "0" => false,
                        _ => return Err(error(400, "invalid_summary")),
                    };
                    if summary.replace(enabled).is_some() {
                        return Err(error(400, "duplicate_query_parameter"));
                    }
                }
                Some(("fields", raw)) => {
                    if raw.len() > MAX_FIELDS_QUERY_BYTES || !projection.fields.is_empty() {
                        return Err(error(400, "invalid_fields"));
                    }
                    let decoded = fw_http_proto::decode_query_component(raw)
                        .map_err(|_| error(400, "invalid_fields"))?;
                    for name in decoded.split(',') {
                        if !allowed.contains(&name) || projection.fields.iter().any(|f| f == name) {
                            return Err(error(400, "invalid_fields"));
                        }
                        projection.fields.push(name.to_owned());
                    }
                }
                _ => rest.push(pair),
            }
        }
        projection.summary = summary.unwrap_or(false);
        Ok((projection, rest.join("&")))
    }

    fn select(&self, value: &mut Value) {
        if !self.fields.is_empty()
            && let Some(map) = value.as_object_mut()
        {
            map.retain(|name, _| name == "schema_version" || self.fields.contains(name));
        }
    }

    fn respond(&self, body: &LiveBody, head: &Head<'_>, view: View) -> WireResponse {
        let view = if self.summary { View::Summary } else { view };
        if self.fields.is_empty() {
            return body.respond(head, view);
        }
        // Project the identity representation. Compression and validators must apply
        // to the selected bytes, never to the shared snapshot.
        let identity = Head {
            method: "GET",
            accept: None,
            accept_encoding: None,
            if_none_match: None,
            ..*head
        };
        let response = body.respond(&identity, view);
        let Ok(mut value) = serde_json::from_slice(response.body()) else {
            return error(500, "invalid_live_snapshot").into();
        };
        self.select(&mut value);
        fw_http_proto::tagged_json(
            head,
            serde_json::to_vec(&value).expect("JSON value"),
            "no-store",
        ).into()
    }
}

/// Handle `GET/HEAD /v1/fleet/peers`.
pub(crate) fn respond_fleet_peers(
    head: &Head<'_>,
    toggles: Option<&ToggleStore>,
    live: Option<&LiveServices>,
) -> Response {
    let (projection, rest) = match Projection::parse(head.query, PEER_FIELDS) {
        Ok(options) => options,
        Err(response) => return response,
    };
    if !rest.is_empty() {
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
    let mut value = json!({
        "schema_version": SCHEMA_VERSION,
        "ok": !nodes.is_empty(),
        "share_tailscale_local_llms": share_tailscale_local_llms,
        "fleet_sharing": fleet_sharing,
    });
    if projection.summary {
        value["nodes"] = nodes.len().into();
    } else {
        value["nodes"] = json!(nodes);
        value["peers"] = value["nodes"].clone();
    }
    projection.select(&mut value);
    json_response(200, &value)
}

/// Handle `GET/HEAD /v1/live`.
#[expect(
    clippy::too_many_arguments,
    reason = "HTTP routes and tests pass each optional live source separately"
)]
pub(crate) fn respond_live(
    head: &Head<'_>,
    snap: &Snapshot<'_>,
    toggles: Option<&ToggleStore>,
    live: Option<&LiveServices>,
    active_prompts: Option<usize>,
    daemon_dir: Option<&Path>,
    skill_dir: Option<&Path>,
    coach_lessons_path: Option<&Path>,
    schedules: Option<&ScheduleAccess>,
    policy_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> WireResponse {
    let (projection, rest) = match Projection::parse(head.query, LIVE_FIELDS) {
        Ok(options) => options,
        Err(response) => return response.into(),
    };
    if crate::demo::is_demo_snapshot(snap.status) || crate::demo::is_demo_query(head.query) {
        for pair in rest.split('&') {
            if !crate::demo::is_demo_query(Some(pair))
                && let Err(response) = LiveQuery::parse(Some(pair))
            {
                return response.into();
            }
        }
        let mut value = json!({
            "schema_version": SCHEMA_VERSION,
            "generated_at": now.to_rfc3339(),
            "status": crate::demo::synthetic_status(now),
            "providers": crate::demo::synthetic_providers(),
            "active_prompts": null,
        });
        if projection.summary {
            value.as_object_mut().unwrap().remove("providers");
        }
        projection.select(&mut value);
        crate::demo::label(&mut value);
        return json_response(200, &value).into();
    }
    let LiveQuery { refresh, view } = match LiveQuery::parse(Some(&rest)) {
        Ok(v) => v,
        Err(resp) => return resp.into(),
    };

    let respond = |body: &LiveBody| projection.respond(body, head, view);
    let effective_daemon_dir = daemon_dir.or_else(|| live.and_then(|s| s.daemon_dir.as_deref()));
    let default_fw = default_fw_dir();
    let inputs = LiveInputs {
        status: snap.status,
        providers: snap.providers,
        toggles,
        live,
        active_prompts,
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
        return respond(&LiveBody::new(inputs.build(refresh, now), Arc::default()));
    };
    if refresh {
        {
            let mut guard = services.cache();
            guard.invalidate();
            guard.misses = guard.misses.saturating_add(1);
        }
        return respond(&LiveBody::new(inputs.build(true, now), services.shedding.clone()));
    }
    let deadline = Instant::now() + LIVE_BUILD_WAIT;
    let mut fp = inputs.fingerprint();
    let build = loop {
        let mut guard = services.cache();
        match guard.hit(
            &fp,
            snap.status,
            snap.providers,
            services.snapshot_cache_ttl,
            services.snapshot_stale_window,
        ) {
            Some(Hit::Fresh(body)) => {
                drop(guard);
                return respond(&body);
            }
            Some(Hit::Stale {
                body,
                status_changed,
            }) => {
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
                return respond(current.as_ref().unwrap_or(&body));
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
            return error(503, "live_snapshot_timeout").into();
        }
        let current = inputs.fingerprint();
        if let BuildState::Complete(body) = outcome
            && fp == current
        {
            let mut guard = services.cache();
            if generation == guard.generation {
                guard.hits = guard.hits.saturating_add(1);
                drop(guard);
                return respond(&body);
            }
        }
        // A mutation or a changed file stamp requires a fresh lookup.
        fp = current;
    };
    let body = Arc::new(LiveBody::new(inputs.build(false, now), services.shedding.clone()));
    services.cache().publish(build, &body);
    respond(&body)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_routes::tests::{StubRag, StubServiceProber, http_get};

    fn get(live: &LiveServices, target: &str, headers: &str) -> Response {
        let request = http_get(target, headers);
        let head = fw_http_proto::parse_head(&request).unwrap();
        if head.path == "/v1/fleet/peers" {
            return respond_fleet_peers(&head, None, Some(live));
        }
        let snapshot = Snapshot {
            status: &json!({"ok":true}).into(),
            providers: &json!({"data":"x".repeat(1024)}),
        };
        respond_live(
            &head,
            &snapshot,
            None,
            Some(live),
            None,
            None,
            None,
            None,
            None,
            None,
            Utc::now(),
        ).into_owned()
    }

    fn parse(response: &Response) -> Value {
        assert_eq!(response.status, 200);
        serde_json::from_slice(&response.body).unwrap()
    }

    #[test]
    fn live_projection_shares_snapshot_but_revalidates_selected_bytes() {
        let live = LiveServices::new()
            .with_service_prober(Arc::new(StubServiceProber))
            .with_rag(Arc::new(StubRag))
            .with_snapshot_cache_ttl(Duration::from_secs(60));
        let full = get(&live, "/v1/live", "");
        assert_eq!(full.body, get(&live, "/v1/live?view=full", "").body);
        let original = parse(&full);
        let summary = get(&live, "/v1/live?view=summary", "");
        for flag in ["compact=1", "summary=1"] {
            let short = get(&live, &format!("/v1/live?{flag}"), "");
            assert_eq!(short.body, summary.body);
            assert!(short.body.len() < full.body.len());
            for (section, list) in [
                ("open_prs", "items"),
                ("merged_prs", "items"),
                ("gate_queue", "running"),
            ] {
                assert!(original[section][list].is_array());
                assert!(parse(&short)[section].get(list).is_none());
            }
        }
        let target = "/v1/live?fields=open_prs%2Cgate_queue&compact=1";
        let selected = get(&live, target, "");
        let overview = parse(&summary);
        assert_eq!(
            parse(&selected),
            json!({"schema_version":SCHEMA_VERSION,
            "open_prs":overview["open_prs"], "gate_queue":overview["gate_queue"]})
        );
        assert!(selected.body.len() < summary.body.len());
        let tag = selected.header("ETag").unwrap();
        let headers = format!("If-None-Match: {tag}\r\n");
        assert_eq!(get(&live, target, &headers).status, 304);
        assert_eq!(get(&live, "/v1/live", &headers).body, full.body);
        assert_eq!(
            parse(&get(&live, "/v1/live?fields=open_prs", ""))["open_prs"],
            original["open_prs"]
        );
    }

    #[test]
    fn peers_keep_both_default_lists_and_offer_count_or_selection() {
        let peer = crate::live_routes::FleetPeer {
            host: "example".into(),
            online: true,
            ..Default::default()
        };
        let live = LiveServices::new().with_fleet_peers(Arc::new(
            crate::live_routes::tests::StubFleetPeers(vec![peer]),
        ));
        let full = get(&live, "/v1/fleet/peers", "");
        let original = parse(&full);
        assert_eq!(original["nodes"][0]["host"], "example");
        assert_eq!(original["peers"], original["nodes"]);
        for flag in ["compact=1", "summary=1"] {
            let short = get(&live, &format!("/v1/fleet/peers?{flag}"), "");
            assert_eq!(parse(&short)["nodes"], 1);
            assert!(parse(&short).get("peers").is_none());
            assert!(short.body.len() < full.body.len());
        }
        let selected = get(&live, "/v1/fleet/peers?fields=ok", "");
        assert_eq!(
            parse(&selected),
            json!({"schema_version":SCHEMA_VERSION, "ok":true})
        );
        assert!(selected.body.len() < full.body.len());
    }

    #[test]
    fn invalid_queries_fail_before_building_a_snapshot() {
        let live = LiveServices::new();
        for path in ["/v1/live", "/v1/fleet/peers"] {
            for query in [
                "fields=",
                "fields=unknown",
                "fields=*",
                "fields=schema_version,",
                "fields=schema_version%26refresh%3D1",
                "fields=schema_version,schema_version",
                "fields=schema_version&fields=schema_version",
                "summary=yes",
                "compact=1&summary=0",
                &format!("fields={}", "x".repeat(513)),
            ] {
                assert_eq!(
                    get(&live, &format!("{path}?{query}"), "").status,
                    400,
                    "{query}"
                );
            }
        }
        assert_eq!(live.snapshot_cache_stats(), (0, 0));
    }
}
