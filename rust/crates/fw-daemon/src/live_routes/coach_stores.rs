//! Coach loop tick/projection and local daemon store summaries.
use super::colab::ColabProfileSummary;
use super::helpers::{
    KIB_BYTES, has_parent_dir, read_bounded_json_object, system_time_to_rfc3339, truncate_chars,
};
use crate::runtime::coach::{AUTO_DETAIL_FILE, AUTO_FILE, MANUAL_FILE, TICK_VERSION, TickError};
use crate::{
    coach_lessons::{
        CoachLessonView, CoachLessonsSnapshot, load_snapshot_for_dirs, load_snapshot_from_path,
    },
    http::{Response, error, json_response},
    storage::{regular_exists_no_follow, verify_dir_no_reparse, verify_parent_no_reparse},
};
use chrono::{DateTime, Utc};
use fw_core::secrets::redact_string;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const MAX_COACH_TICK_FILE_BYTES: usize = 64 * KIB_BYTES;
const MAX_COACH_CONFIG_FILE_BYTES: usize = 256 * KIB_BYTES;
pub(super) const MAX_COACH_LIVE_LESSONS: usize = 100;
const MAX_COACH_LIVE_PENDING_L2: usize = 20;

fn read_coach_lessons_sqlite(fw_dir: &Path) -> Option<CoachLessonsSnapshot> {
    crate::coach_lessons::load_sqlite_snapshot_in_dir(fw_dir, None)
        .ok()
        .flatten()
}

fn project_coach_lesson_live(view: &CoachLessonView) -> Value {
    let label = if view.category.is_empty() {
        "general".to_owned()
    } else {
        view.category.clone()
    };
    json!({
        "id": view.id,
        "title": view.title,
        "claim": view.claim,
        "category": label,
        "tier": view.tier,
        "state": view.state,
        "nodes": view.nodes,
        "note": view.note,
        "file": format!("{} · {}", view.id, label),
    })
}

// Three missed five-minute Coach intervals mean we no longer have evidence of activity.
pub(super) const COACH_TICK_STALE_SECS: f64 = 900.0;
const COACH_TICK_JSON_DEPTH: usize = 16;
const MICROS_PER_SECOND: f64 = 1_000_000.0;

pub(super) fn read_coach_tick(dir: &Path) -> Value {
    // Only the intake scheduler owns coach_tick.json. Never mask its failures.
    read_bounded_json_object(
        &dir.join(AUTO_FILE),
        MAX_COACH_TICK_FILE_BYTES,
        COACH_TICK_JSON_DEPTH,
    )
    .map(|tick| {
        if tick["source"] == "manual" {
            // Older versions stored manual refreshes in the scheduler file.
            read_manual_tick(dir).unwrap_or(tick)
        } else {
            tick
        }
    })
    .or_else(|| read_manual_tick(dir))
    .unwrap_or_default()
}

fn read_manual_tick(dir: &Path) -> Option<Value> {
    read_bounded_json_object(
        &dir.join(MANUAL_FILE),
        MAX_COACH_TICK_FILE_BYTES,
        COACH_TICK_JSON_DEPTH,
    )
    .filter(|tick| tick["source"] == "manual")
}

pub(crate) fn run_coach_tick(services: Option<&super::LiveServices>) -> Response {
    let Some((runner, fw)) = services.and_then(|s| s.coach.as_ref().zip(s.fw_dir.as_deref()))
    else {
        return error(503, "coach_unavailable");
    };
    match runner.manual(fw) {
        Ok(tick) => json_response(if tick["ok"] == true { 200 } else { 503 }, &tick),
        Err(TickError::Busy) => error(409, "coach_busy"),
        Err(TickError::Unavailable) => error(503, "coach_unavailable"),
        Err(TickError::Write) => error(503, "coach_tick_write_failed"),
    }
}

fn coach_tick_source(tick: &Value) -> Option<&'static str> {
    if tick["source"] == "manual" {
        return Some("manual");
    }
    // Version 1 scheduler snapshots originally omitted source. Explicit null is invalid.
    if (tick["version"] == 1
        || (tick["version"] == TICK_VERSION
            && tick
                .get("elapsed_s")
                .is_some_and(|v| v.is_null() || v.as_f64().is_some_and(|n| n >= 0.0))))
        && (tick.get("source").is_none() || tick["source"] == "auto")
    {
        return Some("auto");
    }
    None
}

pub(super) fn coach_tick_state(tick: &Value, now: DateTime<Utc>, configured: bool) -> &'static str {
    if tick["outcome"] == "off" {
        return "off";
    }
    let fresh = |timestamp: &Value| {
        timestamp.as_f64().is_some_and(|t| {
            t > 0.0
                && (0.0..COACH_TICK_STALE_SECS)
                    .contains(&(now.timestamp_micros() as f64 / MICROS_PER_SECOND - t))
        })
    };
    if tick["outcome"] != "success" {
        return "idle";
    }
    if !fresh(&tick["attempt_at"]) || !fresh(&tick["last_success_at"]) {
        return "stale";
    }
    match coach_tick_source(tick) {
        Some("manual") => "manual",
        Some("auto") if configured => "active",
        _ => "idle",
    }
}

pub(super) fn build_coach_loop_projection(
    now: DateTime<Utc>,
    daemon_dir: Option<&Path>,
    skill_dir: Option<&Path>,
    fw_dir: Option<&Path>,
    explicit_lessons_path: Option<&Path>,
    colab_profiles: BTreeMap<String, ColabProfileSummary>,
) -> Value {
    let mut mode = "off".to_owned();
    let mut tick_enabled = false;
    let mut refresh_enabled = false;
    let mut lessons_enabled = false;

    let effective_skill_dir = skill_dir
        .map(Path::to_path_buf)
        .or_else(|| daemon_dir.and_then(Path::parent).map(Path::to_path_buf))
        .or_else(|| fw_dir.map(Path::to_path_buf));

    if let Some(sdir) = effective_skill_dir.as_deref()
        && verify_dir_no_reparse(sdir).is_ok()
        && let Some(cfg) =
            read_bounded_json_object(&sdir.join("config.json"), MAX_COACH_CONFIG_FILE_BYTES, 16)
        && let Some(wr) = cfg.get("workflow_rules").and_then(Value::as_object)
    {
        if let Some(coach) = wr.get("coach").and_then(Value::as_object) {
            if let Some(m) = coach.get("mode").and_then(Value::as_str) {
                let cleaned = m.trim().to_ascii_lowercase();
                if !cleaned.is_empty() {
                    mode = truncate_chars(&redact_string(&cleaned), 32);
                }
            }
            if let Some(loop_obj) = coach.get("loop").and_then(Value::as_object) {
                tick_enabled = loop_obj
                    .get("tick_enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                refresh_enabled = loop_obj
                    .get("refresh_enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            }
        }
        lessons_enabled = wr
            .get("local_embeddings")
            .and_then(Value::as_object)
            .and_then(|le| le.get("lessons"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
    }

    let tick = daemon_dir
        .filter(|dir| verify_dir_no_reparse(dir).is_ok())
        .map(read_coach_tick)
        .unwrap_or_default();
    let detail = if coach_tick_source(&tick) == Some("auto") && tick["outcome"] != "success" {
        daemon_dir
            .and_then(|dir| {
                read_bounded_json_object(
                    &dir.join(AUTO_DETAIL_FILE),
                    MAX_COACH_TICK_FILE_BYTES,
                    COACH_TICK_JSON_DEPTH,
                )
            })
            .filter(|doc| {
                doc["attempt_at"] == tick["attempt_at"] && doc["outcome"] == tick["outcome"]
            })
    } else {
        None
    };
    let last_error = detail.as_ref().unwrap_or(&tick)["error"]
        .as_str()
        .map(crate::runtime::coach::diagnostic);
    let last_outcome = truncate_chars(
        &redact_string(tick["outcome"].as_str().unwrap_or("unknown")),
        64,
    );
    let tick_state = coach_tick_state(&tick, now, mode != "off" && tick_enabled && refresh_enabled);

    let lessons_snap = if let Some(path) = explicit_lessons_path {
        load_snapshot_from_path(path, None).unwrap_or_else(|_| CoachLessonsSnapshot::unavailable())
    } else if let Some(snap) = fw_dir.and_then(read_coach_lessons_sqlite) {
        snap
    } else if let (Some(ddir), Some(sdir)) = (daemon_dir, effective_skill_dir.as_deref()) {
        load_snapshot_for_dirs(ddir, sdir, None)
            .unwrap_or_else(|_| CoachLessonsSnapshot::unavailable())
    } else {
        CoachLessonsSnapshot::unavailable()
    };

    if lessons_snap.available && !lessons_enabled {
        lessons_enabled = true;
    }
    let enabled = mode != "off";
    let lessons: Vec<Value> = lessons_snap
        .lessons
        .iter()
        .filter(|l| matches!(l.state.as_str(), "active" | "approved"))
        .take(MAX_COACH_LIVE_LESSONS)
        .map(project_coach_lesson_live)
        .collect();
    let pending_l2: Vec<Value> = lessons_snap
        .pending_l2
        .iter()
        .take(MAX_COACH_LIVE_PENDING_L2)
        .map(project_coach_lesson_live)
        .collect();

    json!({
        "enabled": enabled,
        "mode": mode,
        "closed_loop": tick_state == "active",
        "tick_state": tick_state,
        "tick_source": coach_tick_source(&tick),
        "last_success_at": tick["last_success_at"].as_f64(),
        "lessons_enabled": lessons_enabled,
        "tick_enabled": tick_enabled,
        "refresh_enabled": refresh_enabled,
        "last_outcome": last_outcome,
        "last_error": last_error,
        "lessons_available": lessons_snap.available,
        "active_count": lessons_snap.active_count,
        "approved_count": lessons_snap.approved_count,
        "pending_l2_count": lessons_snap.pending_l2_count,
        "lessons": lessons,
        "pending_l2": pending_l2,
        "colab_profiles": colab_profiles,
    })
}

pub(super) fn read_local_stores(
    daemon_dir: Option<&Path>,
    fw_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Vec<Value> {
    let mut targets: Vec<(&str, &str, PathBuf)> = Vec::new();
    if let Some(ddir) = daemon_dir {
        targets.push((
            "status.json",
            "Usage Ledger Daemon Snapshot",
            ddir.join("status.json"),
        ));
        targets.push((
            "team_gate.json",
            "Team Gate Pools & Toggles",
            ddir.join("team_gate.json"),
        ));
        targets.push((
            "gates/queue.json",
            "CORE Verification Queue",
            ddir.join("gates").join("queue.json"),
        ));
    }
    if let Some(fdir) = fw_dir {
        targets.push((
            "hooks-config.json",
            "Coordinator Hook Policy",
            fdir.join("hooks-config.json"),
        ));
        targets.push((
            "run-log.jsonl",
            "Gate & Breaker Audit Stream",
            fdir.join("run-log.jsonl"),
        ));
    }

    let now_epoch = now.timestamp();
    let mut out = Vec::with_capacity(targets.len());
    for (name, desc, path) in targets {
        let entry = if !has_parent_dir(&path)
            && verify_parent_no_reparse(&path).is_ok()
            && matches!(regular_exists_no_follow(&path), Ok(true))
            && let Ok(meta) = std::fs::metadata(&path)
        {
            let modified = meta.modified().ok();
            let age_s = modified
                .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
                .map(|dur| now_epoch.saturating_sub(dur.as_secs() as i64).max(0));
            let updated_at = modified.and_then(system_time_to_rfc3339);
            json!({
                "name": name,
                "desc": desc,
                "available": true,
                "bytes": meta.len(),
                "age_s": age_s,
                "updated_at": updated_at,
            })
        } else {
            json!({
                "name": name,
                "desc": desc,
                "available": false,
                "bytes": Value::Null,
                "age_s": Value::Null,
                "updated_at": Value::Null,
            })
        };
        out.push(entry);
    }
    out
}
