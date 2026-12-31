//! SQLite work-queue backlog and T3 scheduled task projections.
use super::helpers::{KIB_BYTES, has_parent_dir, truncate_chars};
use crate::backlog::ACTIVE_ROWS_FILTER;
use crate::storage::{
    read as storage_read, regular_exists_no_follow, verify_dir_no_reparse, verify_parent_no_reparse,
};
use fw_core::{
    json::{Limits, parse_strict},
    secrets::redact_string,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Maximum queued To-Do items returned in the live `backlog` projection.
pub const MAX_BACKLOG_ITEMS: usize = 200;
/// Maximum byte size read for T3 Code's local schedules file (256 KiB).
pub const MAX_T3_SCHEDULES_FILE_BYTES: usize = 256 * KIB_BYTES;
const MAX_T3_SCHEDULE_ITEMS: usize = 128;
/// Longest backlog or schedule title sent to a client.
pub(super) const MAX_TITLE_CHARS: usize = 120;

pub(super) fn live_backlog(daemon: Option<&Path>) -> Value {
    daemon
        .and_then(|dir| sqlite_backlog(dir).ok())
        .unwrap_or(Value::Null)
}

fn sqlite_backlog(dir: &Path) -> Result<Value, Box<dyn std::error::Error>> {
    use rusqlite::{Connection, OpenFlags};
    let path = dir.join("backlog.sqlite3");
    if !regular_exists_no_follow(&path)? {
        return Ok(Value::Null);
    }
    verify_dir_no_reparse(dir)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        regular_exists_no_follow(&dir.join(format!("backlog.sqlite3{suffix}")))?;
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(crate::sqlite_pool::MIN_BUSY_TIMEOUT)?;
    db.pragma_update(None, "trusted_schema", false)?;
    let tx = db.transaction()?;
    let count: i64 = tx.query_row(
        &format!("SELECT count(*) FROM backlog_items WHERE {ACTIVE_ROWS_FILTER}"),
        [],
        |r| r.get(0),
    )?;
    let mut stmt = tx.prepare(&format!(
        "SELECT id,title,status,priority,repo,source FROM backlog_items
         WHERE {ACTIVE_ROWS_FILTER} ORDER BY priority,seq LIMIT ?",
    ))?;
    let items = stmt.query_map([i64::try_from(MAX_BACKLOG_ITEMS)?], |row| {
        let title: String = row.get(1)?;
        let repo = redact_string(&row.get::<_, String>(4)?);
        let source = row.get::<_, Option<String>>(5)?.map(|s| redact_string(&s));
        Ok(json!({
            "id": row.get::<_, String>(0)?, "title": redact_string(&title).chars().take(MAX_TITLE_CHARS).collect::<String>(),
            "status": row.get::<_, String>(2)?, "priority": row.get::<_, String>(3)?,
            "repo":repo, "tag":repo, "source":source
        }))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(
        json!({"count":count,"queue_count":count,"staged_count":null,
        "staged_branches":[],"queue_items":items}),
    )
}

#[test]
fn live_backlog_excludes_proposals_before_limiting_the_queue() {
    let dir = crate::storage::tests::TempDir::new("live-backlog-intake");
    let mut db = crate::backlog::Ledger::open(dir.path()).unwrap();
    db.seed_review_proposal();
    let runnable = db.upsert(&crate::backlog::Entry {
        repo: "orbis".into(),
        title: "Run".into(),
        ..Default::default()
    }).unwrap();
    let report = live_backlog(Some(dir.path()));
    for key in ["count", "queue_count"] {
        assert_eq!(report[key], 1);
    }
    assert_eq!(report["queue_items"].as_array().unwrap().len(), 1);
    assert_eq!(report["queue_items"][0]["id"], runnable);
    assert!(report.get("todo_items").is_none(), "the queue is sent once");
}

/// Redacted, bounded projection of one T3 Code scheduled task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledTaskSummary {
    pub task_id: String,
    pub title: String,
    pub enabled: bool,
    pub schedule: Value,
    pub next_run_at: Option<String>,
    pub last_run_at: Option<String>,
    pub last_run_status: Option<String>,
    pub run_count: Option<u64>,
    pub thread_mode: Option<String>,
    pub thread_id: Option<String>,
    pub output_thread: Option<String>,
}

fn default_t3_schedules_candidates(daemon_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))
    {
        let t3 = PathBuf::from(home).join(".t3");
        out.push(t3.join("userdata").join("scheduled-tasks.json"));
        out.push(t3.join("userdata").join("schedules.json"));
        out.push(t3.join("schedules.json"));
    }
    if let Some(dir) = daemon_dir {
        out.push(dir.join("t3_schedules.json"));
    }
    out
}

/// Fail-closed reader for T3 Code's local schedules JSON file (bounded 256 KiB, no reparse/symlink).
///
/// Returns `[]` if absent, redirected, oversized, or unreadable/corrupt.
#[must_use]
pub fn read_scheduled_tasks(
    explicit_path: Option<&Path>,
    daemon_dir: Option<&Path>,
) -> Vec<ScheduledTaskSummary> {
    let candidates: Vec<PathBuf> = match explicit_path {
        Some(p) => vec![p.to_path_buf()],
        None => default_t3_schedules_candidates(daemon_dir),
    };

    let mut parsed: Option<Value> = None;
    for path in candidates {
        if path.as_os_str().is_empty() || has_parent_dir(&path) {
            return Vec::new();
        }
        if verify_parent_no_reparse(&path).is_err() {
            return Vec::new();
        }
        match regular_exists_no_follow(&path) {
            Ok(true) => {
                let Ok(bytes) = storage_read(&path, MAX_T3_SCHEDULES_FILE_BYTES) else {
                    return Vec::new();
                };
                let Ok(val) = parse_strict(
                    &bytes,
                    Limits {
                        max_bytes: MAX_T3_SCHEDULES_FILE_BYTES,
                        max_depth: 16,
                    },
                ) else {
                    return Vec::new();
                };
                parsed = Some(val);
                break;
            }
            Ok(false) => continue,
            Err(_) => return Vec::new(),
        }
    }

    let Some(val) = parsed else {
        return Vec::new();
    };
    let items: &[Value] = match &val {
        Value::Array(arr) => arr.as_slice(),
        Value::Object(map) => match map
            .get("items")
            .or_else(|| map.get("tasks"))
            .or_else(|| map.get("schedules"))
        {
            Some(Value::Array(arr)) => arr.as_slice(),
            _ => return Vec::new(),
        },
        _ => return Vec::new(),
    };

    let mut out = Vec::with_capacity(items.len().min(MAX_T3_SCHEDULE_ITEMS));
    for item in items.iter().take(MAX_T3_SCHEDULE_ITEMS) {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let task_id = obj
            .get("task_id")
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s.trim()), 160))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("task-{}", out.len() + 1));
        let title = obj
            .get("title")
            .or_else(|| obj.get("name"))
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s.trim()), MAX_TITLE_CHARS))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| task_id.clone());
        let enabled = obj
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| {
                obj.get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.eq_ignore_ascii_case("active"))
            });
        let schedule = obj
            .get("schedule")
            .or_else(|| obj.get("cadence"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let next_run_at = obj
            .get("next_run_at")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s), 64));
        let last_run_at = obj
            .get("last_run_at")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s), 64));
        let last_run_status = obj
            .get("last_run_status")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s), 32));
        let run_count = obj.get("run_count").and_then(Value::as_u64);
        let thread_mode = obj
            .get("thread_mode")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s), 32));
        let thread_id = obj
            .get("thread_id")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s), 128));
        let output_thread = obj
            .get("output_thread")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s), 120));

        out.push(ScheduledTaskSummary {
            task_id,
            title,
            enabled,
            schedule,
            next_run_at,
            last_run_at,
            last_run_status,
            run_count,
            thread_mode,
            thread_id,
            output_thread,
        });
    }
    out
}
