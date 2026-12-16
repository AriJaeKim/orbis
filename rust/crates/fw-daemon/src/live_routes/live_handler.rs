//! HTTP handlers for `/v1/live` and `/v1/fleet/peers`.
use super::backlog_schedules::{live_backlog, read_scheduled_tasks};
use super::coach_stores::{build_coach_loop_projection, read_local_stores};
use super::colab::{build_live_colab_pacing, scan_colab_profiles};
use super::fleet_peers::effective_peer_local_llms;
use super::gate_queue::{GateQueueSummary, read_gate_queue_summary, read_team_gate};
use super::hardware::{HardwareProbeBackend, LocalHardwareProber};
use super::helpers::default_fw_dir;
use super::probes::{LocalServiceProber, ServiceProbeBackend};
use super::prs::{PrSnapshots, read_pr_snapshots_from_cache_files};
use super::rag::{LocalRagBackend, RagBackend};
use super::rag_vectors::populate_vector_stats;
use super::services::{
    CachedLiveSnapshot, LiveServices, MAX_LIVE_SNAPSHOT_CACHE_BYTES,
    build_live_snapshot_fingerprint,
};
use super::workspace::{
    build_live_worktrees, default_worktree_roots, read_live_collab, scan_installed_skills,
};
use crate::{
    http::{Head, Response, SCHEMA_VERSION, Snapshot, error, json_response, tagged_json},
    schedules::{ScheduleAccess, ScheduleStatus},
    toggles::ToggleStore,
    web_host_routes::read_hooks_status,
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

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
    now: DateTime<Utc>,
) -> Response {
    if crate::demo::is_demo_snapshot(snap.status) || crate::demo::is_demo_query(head.query) {
        for pair in head.query.unwrap_or_default().split('&') {
            if !crate::demo::is_demo_query(Some(pair))
                && let Err(response) = parse_refresh_query(Some(pair))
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
    // The snapshot cache is shared across connections. Attach the group only
    // to the outgoing JSON object, including on cache hits.
    let respond = |mut body: Vec<u8>| {
        let end = body.pop();
        debug_assert_eq!(end, Some(b'}'));
        body.extend_from_slice(format!(r#","tls_group":"{}"}}"#, head.tls_group).as_bytes());
        tagged_json(head, body, "no-store")
    };
    let refresh = match parse_refresh_query(head.query) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let effective_daemon_dir = daemon_dir.or_else(|| live.and_then(|s| s.daemon_dir.as_deref()));
    let effective_skill_dir = skill_dir
        .or_else(|| live.and_then(|s| s.skill_dir.as_deref()))
        .or_else(|| effective_daemon_dir.and_then(Path::parent));
    let default_fw = default_fw_dir();
    let effective_fw_dir = live
        .and_then(|s| s.fw_dir.as_deref())
        .or(default_fw.as_deref());
    let effective_lessons_path =
        coach_lessons_path.or_else(|| live.and_then(|s| s.coach_lessons_path.as_deref()));

    let fingerprint = || {
        live.map(|_| {
            build_live_snapshot_fingerprint(
                effective_daemon_dir,
                effective_skill_dir,
                effective_fw_dir,
                effective_lessons_path,
                toggles,
                live,
                schedules,
            )
        })
    };
    let mut cache_fingerprint = fingerprint();
    let build;
    let _producer;
    let cache_generation = if let Some(services) = live {
        if refresh {
            let mut guard = services
                .snapshot_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.generation = guard.generation.wrapping_add(1);
            guard.entry = None;
            guard.misses = guard.misses.saturating_add(1);
            Some(guard.generation)
        } else if let Some(ref fp) = cache_fingerprint {
            let mut guard = services
                .snapshot_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(body) =
                guard.hit(fp, snap.status, snap.providers, services.snapshot_cache_ttl)
            {
                drop(guard);
                return respond(body.to_vec());
            }
            build = guard.build(fp, snap.status, snap.providers);
            drop(guard);
            _producer = match build.gate.try_lock() {
                Ok(permit) => permit,
                Err(_) => {
                    let permit = build.gate.lock().unwrap_or_else(|e| e.into_inner());
                    cache_fingerprint = fingerprint();
                    permit
                }
            };
            let mut guard = services
                .snapshot_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(body) = cache_fingerprint.as_ref().and_then(|fp| {
                guard.hit(fp, snap.status, snap.providers, services.snapshot_cache_ttl)
            }) {
                drop(guard);
                return respond(body.to_vec());
            }
            guard.misses = guard.misses.saturating_add(1);
            // Invalidation during a wait must not let the earlier request
            // publish its snapshot under a newer generation.
            Some(build.generation)
        } else {
            None
        }
    } else {
        None
    };

    let toggle_state = toggles.map(ToggleStore::load).transpose();
    let pre_reset_burn = toggle_state.as_ref().ok().map(|state| {
        let mut status = snap.status.clone();
        if let Some(state) = state {
            crate::dispatch_eval::overlay_pre_reset_burn_windows(&mut status, state);
            crate::runtime::overlay_persisted_pacing_modes(&mut status, &Value::Null, Some(state));
        }
        crate::dispatch_eval::pre_reset_burn_status(&status, snap.providers, now)
    });
    let toggles_val = toggle_state
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .map(|state| serde_json::to_value(state).unwrap_or(Value::Null))
        .unwrap_or(Value::Null);

    let rag_report = if let Some(rag) = live.and_then(|s| s.rag.as_ref()) {
        Some(rag.contents(refresh))
    } else if let Some(fdir) = effective_fw_dir {
        let candidate = fdir.join("index").join("symbols.sqlite3");
        let report = LocalRagBackend::new(candidate).contents(refresh);
        report.available.then_some(report)
    } else {
        None
    };

    let vector_fw_dir = if live.and_then(|s| s.rag.as_ref()).is_some() {
        live.and_then(|s| s.fw_dir.as_deref())
    } else {
        effective_fw_dir
    };
    let (rag, rag_contents, rag_server) = match rag_report {
        Some(mut report) if report.available => {
            populate_vector_stats(&mut report, vector_fw_dir);
            let sources_val = if report.sources.is_empty() && report.total_files.is_none() {
                Value::Null
            } else {
                Value::Array(report.sources.clone())
            };
            let rag_val = json!({
                "healthy": true,
                "on_disk_bytes": report.size_bytes,
                "files_indexed": report.total_files,
                "chunks": report.total_chunks,
                "vectors": report.vectors,
                "vector_collections": report.collections,
                "sources": sources_val,
                "languages": report.languages,
                "updated_at": report.updated_at,
                "backend": report.backend,
            });
            let server_val = json!({
                "status": "idle",
                "endpoint": Value::Null,
                "port": Value::Null,
                "indexed_docs": report.total_files,
                "indexed_chunks": report.total_chunks,
                "corpus_updated_at": report.updated_at,
                "last_query_ms": Value::Null,
                "backend": report.backend,
                "mode": "in_process",
            });
            let contents_val = serde_json::to_value(report).unwrap_or(Value::Null);
            (rag_val, contents_val, server_val)
        }
        _ => (Value::Null, Value::Null, Value::Null),
    };

    let services_map = match live.and_then(|s| s.service_prober.as_ref()) {
        Some(prober) => prober.probe_services(),
        None => LocalServiceProber.probe_services(),
    };
    let mut services_obj = match serde_json::to_value(services_map) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    };
    services_obj.insert(
        "usage_daemon".into(),
        json!({
            "up": true,
            "pid": std::process::id(),
            "age_s": 0,
        }),
    );

    let fleet_nodes = live
        .and_then(|s| s.fleet_peers.as_ref())
        .map(|backend| backend.list_peers())
        .unwrap_or_default();
    let fleet = json!({
        "ok": !fleet_nodes.is_empty(),
        "nodes": fleet_nodes,
    });

    let colab_profiles = effective_fw_dir
        .map(scan_colab_profiles)
        .unwrap_or_default();
    let colab_pacing = build_live_colab_pacing(
        effective_fw_dir,
        effective_daemon_dir,
        toggle_state.as_ref().ok().and_then(Option::as_ref),
        now,
    );
    let mut providers_val = snap.providers.clone();
    if let Some(map) = providers_val.as_object_mut()
        && (!map.contains_key("colab") || map.get("colab").is_some_and(Value::is_null))
    {
        map.insert("colab".into(), colab_pacing.clone());
    }
    let pr_snapshots = match live.and_then(|s| s.pr_snapshot.as_ref()) {
        Some(backend) => backend.pr_snapshot(effective_daemon_dir, now, refresh),
        None => effective_daemon_dir
            .and_then(|dir| read_pr_snapshots_from_cache_files(dir, now))
            .unwrap_or_else(PrSnapshots::unavailable),
    };
    let backlog = live_backlog(effective_daemon_dir);
    let coach_loop = build_coach_loop_projection(
        now,
        effective_daemon_dir,
        effective_skill_dir,
        live.and_then(|s| s.fw_dir.as_deref()),
        effective_lessons_path,
        colab_profiles,
    );
    let gate_queue = effective_daemon_dir
        .map(|dir| read_gate_queue_summary(dir, now))
        .unwrap_or_else(GateQueueSummary::unavailable);
    let team_gate = effective_daemon_dir
        .and_then(read_team_gate)
        .unwrap_or(Value::Null);
    let scheduled_tasks_items = read_scheduled_tasks(
        live.and_then(|s| s.t3_schedules_path.as_deref()),
        effective_daemon_dir,
    );
    let scheduled_tasks_enabled = scheduled_tasks_items.iter().filter(|t| t.enabled).count();
    let scheduled_tasks = json!({
        "source": if scheduled_tasks_items.is_empty() { Value::Null } else { json!("t3_schedules_file") },
        "count": scheduled_tasks_items.len(),
        "enabled_count": scheduled_tasks_enabled,
        "items": scheduled_tasks_items,
    });
    let hardware = match live.and_then(|s| s.hardware_prober.as_ref()) {
        Some(prober) => prober.probe_hardware(),
        None => LocalHardwareProber.probe_hardware(),
    };
    let hooks = read_hooks_status(effective_daemon_dir, effective_fw_dir);
    let local_stores = read_local_stores(effective_daemon_dir, effective_fw_dir, now);
    let skills = if let Some(dirs) =
        live.and_then(|s| (!s.skills_dirs.is_empty()).then_some(s.skills_dirs.as_slice()))
    {
        scan_installed_skills(dirs)
    } else if let Some(sdir) = effective_skill_dir {
        scan_installed_skills(&[sdir.join(".agents").join("skills")])
    } else {
        Vec::new()
    };
    let scheduler = schedules.map_or_else(
        crate::schedules::SchedulerStatus::unavailable,
        ScheduleAccess::scheduler_status,
    );
    let fw_schedules = match schedules {
        Some(ScheduleAccess::Ready(service) | ScheduleAccess::EditOnly(service)) => {
            match service.store().list() {
                Ok(items) => {
                    let with_status = |status| items.iter().filter(|s| s.status == status).count();
                    let annotate = service.run_annotator();
                    let rows = items.iter().map(|item| {
                        let mut row = json!(item);
                        annotate(&mut row);
                        row
                    }).collect::<Vec<_>>();
                    json!({
                        "available": true,
                        "executes": scheduler.executes,
                        "scheduler": scheduler,
                        "items": rows,
                        "counts": {
                            "total": items.len(),
                            "active": with_status(ScheduleStatus::Active),
                            "paused": with_status(ScheduleStatus::Paused),
                            "completed": with_status(ScheduleStatus::Completed),
                        },
                    })
                }
                Err(_) => json!({ "available": false, "executes": false, "items": [] }),
            }
        }
        _ => json!({
            "available": false,
            "executes": false,
            "scheduler": scheduler,
            "items": [],
        }),
    };

    let mut payload = Map::new();
    payload.insert("schema_version".into(), json!(SCHEMA_VERSION));
    let registry = effective_daemon_dir
        .and_then(|dir| crate::model_registry::ModelRegistry::new(dir).summary(now));
    payload.insert("model_registry".into(), json!(registry));
    payload.insert("mode".into(), json!("NATIVE_RUST"));
    payload.insert("generated_at".into(), json!(now.to_rfc3339()));
    payload.insert("refresh".into(), json!(refresh));
    payload.insert("status".into(), snap.status.clone());
    payload.insert("providers".into(), providers_val);
    payload.insert("colab".into(), colab_pacing);
    if let Some(dir) = effective_daemon_dir {
        payload.insert(
            "slot_refill".into(),
            crate::slot_refill_publisher::live::summary(dir),
        );
    }
    payload.insert("toggles".into(), toggles_val);
    payload.insert(
        "pre_reset_burn".into(),
        pre_reset_burn.unwrap_or(Value::Null),
    );
    payload.insert("rag".into(), rag);
    payload.insert("rag_contents".into(), rag_contents);
    payload.insert("rag_server".into(), rag_server);
    payload.insert("services".into(), Value::Object(services_obj));
    payload.insert("fleet".into(), fleet);
    payload.insert("coach_loop".into(), coach_loop);
    payload.insert(
        "gate_queue".into(),
        serde_json::to_value(gate_queue).unwrap_or(Value::Null),
    );
    payload.insert("team_gate".into(), team_gate);
    payload.insert("scheduled_tasks".into(), scheduled_tasks);
    payload.insert("fw_schedules".into(), fw_schedules);
    payload.insert(
        "open_prs".into(),
        serde_json::to_value(&pr_snapshots.open_prs).unwrap_or(Value::Null),
    );
    payload.insert(
        "merged_prs".into(),
        serde_json::to_value(&pr_snapshots.merged_prs).unwrap_or(Value::Null),
    );
    payload.insert("backlog".into(), backlog);
    payload.insert(
        "hardware".into(),
        serde_json::to_value(hardware).unwrap_or(Value::Null),
    );
    payload.insert(
        "hooks".into(),
        serde_json::to_value(hooks).unwrap_or(Value::Null),
    );
    let worktree_roots = live
        .and_then(|s| (!s.worktree_roots.is_empty()).then_some(s.worktree_roots.clone()))
        .unwrap_or_else(|| default_worktree_roots(effective_fw_dir));
    let worktrees = build_live_worktrees(&worktree_roots);
    let explicit_collab_path = live
        .and_then(|s| s.collab_md_path.as_deref())
        .or_else(|| {
            live.and_then(|s| s.export_import.as_ref())
                .and_then(|cfg| cfg.collab_md_path.as_deref())
        });
    let collab = read_live_collab(explicit_collab_path, effective_skill_dir);

    payload.insert("local_stores".into(), Value::Array(local_stores));
    payload.insert("skills".into(), Value::Array(skills));
    payload.insert("worktrees".into(), worktrees);
    payload.insert("collab".into(), collab);
    let body = serde_json::to_vec(&Value::Object(payload)).expect("serializable JSON response");
    if !refresh
        && body.len() <= MAX_LIVE_SNAPSHOT_CACHE_BYTES
        && let (Some(services), Some(fingerprint), Some(observed_gen)) =
            (live, cache_fingerprint, cache_generation)
    {
        let entry = CachedLiveSnapshot {
            cached_at: Instant::now(),
            generation: observed_gen,
            fingerprint,
            snap_status: snap.status.clone(),
            snap_providers: snap.providers.clone(),
            body: Arc::from(body.as_slice()),
        };
        let mut guard = services
            .snapshot_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.generation == observed_gen {
            let previous = guard.entry.replace(entry);
            drop(guard);
            drop(previous);
        }
    }
    respond(body)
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
