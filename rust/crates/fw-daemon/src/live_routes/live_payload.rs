//! Builds the `/v1/live` payload: every probe, file read and process call the route needs.
use super::backlog_schedules::{live_backlog, read_scheduled_tasks};
use super::coach_stores::{build_coach_loop_projection, read_local_stores};
use super::colab::{build_live_colab_pacing, live_profiles};
use super::gate_queue::{GateQueueSummary, read_gate_queue_summary, read_team_gate};
use super::hardware::{HardwareProbeBackend, LocalHardwareProber};
use super::live_cache::LiveBody;
use super::probes::{LocalServiceProber, ServiceProbeBackend};
use super::prs::{PrSnapshots, read_pr_snapshots_from_cache_files};
use super::rag::{LocalRagBackend, RagBackend};
use super::rag_vectors::populate_vector_stats;
use super::services::{
    LiveServices, LiveSnapshotFingerprint, SnapshotBuild, build_live_snapshot_fingerprint,
};
use super::workspace::{
    build_live_worktrees, default_worktree_roots, read_live_collab, scan_installed_skills,
};
use crate::{
    http::SCHEMA_VERSION,
    resource_telemetry::{
        CPU_RAM_TTL_SECS, DISK_TTL_SECS, GPU_TTL_SECS, HostSensorEnvelopes, SensorEnvelope,
        from_pct_age,
    },
    schedules::{ScheduleAccess, ScheduleStatus},
    toggles::{ToggleState, ToggleStore},
    web_host_routes::read_hooks_status,
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn hardware_sensor_envelopes(
    hardware: &super::hardware::HardwareReport,
    now_ms: u64,
    wave_inhibit: bool,
) -> HostSensorEnvelopes {
    let pct_env = |pct: Option<f64>, ttl_secs: u64| match pct {
        Some(v) => from_pct_age(Some(v), Some(Duration::ZERO), Some(now_ms), ttl_secs, false),
        None => SensorEnvelope::unknown(ttl_secs),
    };
    HostSensorEnvelopes {
        cpu: pct_env(hardware.cpu_pct, CPU_RAM_TTL_SECS),
        ram: pct_env(hardware.ram.used_pct, CPU_RAM_TTL_SECS),
        disk: pct_env(hardware.disk_c.used_pct, DISK_TTL_SECS),
        gpu: SensorEnvelope::unknown(GPU_TTL_SECS),
        wave_inhibit,
    }
}

/// What a list needs of one schedule. `ui:read` tokens reach this view, so the prompt and the
/// monitor command stay behind `/v1/schedules/{id}`.
fn compact_schedule(row: &mut Value) {
    let Some(row) = row.as_object_mut() else {
        return;
    };
    for private in ["prompt", "monitor", "stall"] {
        row.remove(private);
    }
    if let Some(runs) = row.get_mut("run_history").and_then(Value::as_array_mut) {
        // Clients offer "Run now" only when no occurrence is pending.
        let latest = runs.len().saturating_sub(1);
        let mut index = 0;
        runs.retain(|run| {
            let keep = index == latest || run["status"] == "pending";
            index += 1;
            keep
        });
    }
}

/// Resolved inputs of one snapshot. Borrowed, so a cache hit clones nothing.
#[derive(Clone, Copy)]
pub(super) struct LiveInputs<'a> {
    pub(super) status: &'a Value,
    pub(super) providers: &'a Value,
    pub(super) toggles: Option<&'a ToggleStore>,
    pub(super) active_prompts: Option<usize>,
    pub(super) live: Option<&'a LiveServices>,
    pub(super) daemon_dir: Option<&'a Path>,
    pub(super) skill_dir: Option<&'a Path>,
    pub(super) fw_dir: Option<&'a Path>,
    pub(super) lessons_path: Option<&'a Path>,
    pub(super) schedules: Option<&'a ScheduleAccess>,
    pub(super) policy_dir: Option<&'a Path>,
}

fn burn_status(
    status: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
    now: DateTime<Utc>,
) -> Value {
    let mut status = status.clone();
    if let Some(state) = toggles {
        crate::dispatch_eval::overlay_pre_reset_burn_windows(&mut status, state);
        crate::runtime::overlay_persisted_pacing_modes(&mut status, &Value::Null, Some(state));
    }
    crate::dispatch_eval::pre_reset_burn_status(&status, providers, now)
}

/// Fleet energy from this snapshot's own readings. A meter that is missing, stale or
/// invalid adds no band, and a reading nobody took stays null instead of zero.
fn pulse(
    status: &Value,
    burn: &Value,
    active_prompts: Option<usize>,
    now: DateTime<Utc>,
) -> Value {
    use crate::dispatch_eval::{MeterReading, ProviderKind, read_cloud_meter};
    use fw_core::pulse_spectrum::{PulseBandObservation, PulseSpectrumTelemetry, pulse_spectrum};
    const CLOUD: [(ProviderKind, &str); 3] = [
        (ProviderKind::Claude, "Claude"),
        (ProviderKind::Codex, "Codex"),
        (ProviderKind::Antigravity, "Antigravity"),
    ];
    let burning = |id: &str| burn["providers"][id]["pre_reset_burn_active"].as_bool();
    let mut observations = Vec::new();
    for (kind, label) in CLOUD {
        let MeterReading::Known { session, weekly, .. } = read_cloud_meter(status, kind, now)
        else {
            continue;
        };
        let id = kind.as_str();
        // The fullest window is the one that limits work.
        let pct = session.into_iter().chain(weekly).map(|window| window.pct).reduce(f64::max);
        observations.push(PulseBandObservation {
            provider_id: id,
            id,
            label,
            intensity: pct.map(|pct| (pct / 100.0).clamp(0.0, 1.0)),
            firing: burning(id) == Some(true),
        });
    }
    // Share of the providers with a known burn state that are burning now.
    let states: Vec<bool> = observations.iter().filter_map(|band| burning(band.id)).collect();
    let burn_intensity = (!states.is_empty())
        .then(|| states.iter().filter(|on| **on).count() as f64 / states.len() as f64);
    json!(pulse_spectrum(PulseSpectrumTelemetry {
        total_providers: CLOUD.len(),
        active_agents: active_prompts,
        // The daemon has no cache-hit reading for this window.
        cache_hit_pct: None,
        burn_intensity,
        observations: &observations,
    }))
}

impl LiveInputs<'_> {
    pub(super) fn fingerprint(&self) -> LiveSnapshotFingerprint {
        let toggle_dir = self.toggles.and_then(|t| t.path().parent().map(Path::to_path_buf));
        let effective_policy_dir = self.policy_dir.or(self.daemon_dir).or(toggle_dir.as_deref());
        build_live_snapshot_fingerprint(
            self.daemon_dir,
            self.skill_dir,
            self.fw_dir,
            self.lessons_path,
            effective_policy_dir,
            self.toggles,
            self.live,
            self.schedules,
            self.active_prompts,
        )
    }

    /// Null when the settings cannot be read.
    pub(super) fn pre_reset_burn(&self, now: DateTime<Utc>) -> Value {
        match self.toggles.map(ToggleStore::load).transpose() {
            Ok(state) => burn_status(self.status, self.providers, state.as_ref(), now),
            Err(_) => Value::Null,
        }
    }

    /// Rerun the probes off the request thread. If the thread cannot start or panics,
    /// dropping `build` releases its waiters and a later poll tries again.
    pub(super) fn rebuild_in_background(
        &self,
        services: &LiveServices,
        build: Arc<SnapshotBuild>,
        previous: Arc<LiveBody>,
    ) {
        let active_prompts = self.active_prompts;
        let (status, providers) = (self.status.clone(), self.providers.clone());
        let (toggles, live, schedules) =
            (self.toggles.cloned(), services.clone(), self.schedules.cloned());
        let [daemon_dir, skill_dir, fw_dir, lessons_path, policy_dir] = [
            self.daemon_dir,
            self.skill_dir,
            self.fw_dir,
            self.lessons_path,
            self.policy_dir,
        ]
        .map(|path| path.map(Path::to_path_buf));
        let _ = std::thread::Builder::new()
            .name("fw-live-refresh".into())
            .spawn(move || {
                let inputs = LiveInputs {
                    status: &status,
                    providers: &providers,
                    toggles: toggles.as_ref(),
                    live: Some(&live),
                    active_prompts,
                    daemon_dir: daemon_dir.as_deref(),
                    skill_dir: skill_dir.as_deref(),
                    fw_dir: fw_dir.as_deref(),
                    lessons_path: lessons_path.as_deref(),
                    schedules: schedules.as_ref(),
                    policy_dir: policy_dir.as_deref(),
                };
                let body = Arc::new(LiveBody::new(inputs.build(false, Utc::now()), live.shedding.clone()));
                body.prepare_like(&previous);
                live.cache().publish(build, &body);
                // Pressure may have started between pre-encoding and publication.
                body.trim_if_held();
            });
    }

    pub(super) fn build(&self, refresh: bool, now: DateTime<Utc>) -> Map<String, Value> {
        let &Self {
            status,
            providers,
            toggles,
            live,
            active_prompts,
            daemon_dir: effective_daemon_dir,
            skill_dir: effective_skill_dir,
            fw_dir: effective_fw_dir,
            lessons_path: effective_lessons_path,
            schedules,
            policy_dir,
        } = self;
        let toggle_state = toggles.map(ToggleStore::load).transpose();
        let pre_reset_burn = toggle_state.as_ref().map_or(Value::Null, |state| {
            burn_status(status, providers, state.as_ref(), now)
        });
        let burn_goal_status = toggle_state
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .map(|state| {
                json!(crate::dispatch_eval::burn_goals::evaluate_burn_goals(
                    &state.burn_goals,
                    status,
                    providers,
                    now,
                ))
            })
            .unwrap_or(Value::Null);
        let toggles_val = toggle_state
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .map(|state| serde_json::to_value(state).unwrap_or(Value::Null))
            .unwrap_or(Value::Null);

        let rag_root = live.map_or(effective_fw_dir, LiveServices::rag_root);
        let (rag_report, rag_db_path) = if let Some(rag) = live.and_then(|s| s.rag.as_ref()) {
            (
                Some(rag.contents(refresh)),
                rag.sync_path().map(Path::to_path_buf),
            )
        } else if let Some(fdir) = rag_root {
            let candidate = fdir.join("index").join("symbols.sqlite3");
            let report = LocalRagBackend::new(&candidate).contents(refresh);
            (report.available.then_some(report), Some(candidate))
        } else {
            (None, None)
        };

        let toggle_dir = toggles.and_then(|t| t.path().parent().map(Path::to_path_buf));
        let effective_policy_dir = policy_dir.or(effective_daemon_dir).or(toggle_dir.as_deref());
        let (rag, rag_contents, rag_server) = match rag_report {
            Some(mut report) if report.available => {
                populate_vector_stats(&mut report, rag_root);
                if let Some(policy) =
                    crate::file_policy::Disclosure::current(effective_policy_dir, rag_db_path.as_deref())
                {
                    let before = report.files.len();
                    report.files.retain(|file| {
                        file["path"].as_str().is_some_and(|path| {
                            policy.allows(file["source"].as_str().unwrap_or_default(), path)
                        })
                    });
                    if policy.restricted() || before != report.files.len() {
                        // Aggregate labels and the index name can contain hidden paths.
                        report.index_path = None;
                        report.sources.clear();
                        report.collections.clear();
                    }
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
                } else {
                    (Value::Null, Value::Null, Value::Null)
                }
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

        let fleet_sharing = match toggle_state.as_ref() {
            Ok(Some(state)) => state.fleet_sharing.clone(),
            _ => crate::toggles::FleetSharingConfig::from_store(None),
        };
        let mut fleet_nodes = live
            .and_then(|s| s.fleet_peers.as_ref())
            .map(|backend| backend.list_peers())
            .unwrap_or_default();
        for node in &mut fleet_nodes {
            if !super::fleet_peers::effective_peer_local_llms(&fleet_sharing, node) {
                node.local_llms.clear();
            }
        }
        let fleet = json!({
            "ok": !fleet_nodes.is_empty(),
            "nodes": fleet_nodes,
        });

        let colab_profiles = effective_fw_dir
            .map(live_profiles)
            .unwrap_or_default();
        let mut colab_pacing = build_live_colab_pacing(
            effective_fw_dir,
            effective_daemon_dir,
            toggle_state.as_ref().ok().and_then(Option::as_ref),
            now,
        );
        crate::colab_routes::project_fleet(&mut colab_pacing,live.and_then(|s|s.colab.as_ref()));
        let mut providers_val = crate::http::sanitize(providers);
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
        let gate_wave_active = gate_queue.available
            && (gate_queue.core_workers > 0 || !gate_queue.running.is_empty());
        let now_ms = now.timestamp_millis().max(0) as u64;
        let sensor_envelopes = if let Some(telemetry) =
            live.and_then(|s| s.resource_telemetry.as_ref())
        {
            if effective_daemon_dir.is_some() {
                telemetry.set_wave_inhibit(gate_wave_active);
            }
            telemetry.sensor_envelopes_at(Instant::now())
        } else {
            hardware_sensor_envelopes(&hardware, now_ms, gate_wave_active)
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
                        let rows = items
                            .iter()
                            .map(|item| {
                                let mut row = json!(item);
                                annotate(&mut row);
                                compact_schedule(&mut row);
                                row
                            })
                            .collect::<Vec<_>>();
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
        payload.insert("status".into(), crate::http::sanitize(status));
        payload.insert("active_prompts".into(), json!(active_prompts));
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
            "pulse_spectrum".into(),
            pulse(status, &pre_reset_burn, active_prompts, now),
        );
        payload.insert("pre_reset_burn".into(), pre_reset_burn);
        payload.insert("burn_goal_status".into(), burn_goal_status);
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
        payload.insert("wave_inhibit".into(), json!(sensor_envelopes.wave_inhibit));
        payload.insert(
            "sensor_envelopes".into(),
            serde_json::to_value(sensor_envelopes).unwrap_or(Value::Null),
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
        payload
    }
}
