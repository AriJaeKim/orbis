//! SQLite and Markdown work-queue backlog and T3 scheduled task projections.
use super::helpers::{KIB_BYTES, has_parent_dir, truncate_chars};
use super::prs::{CachePresence, inspect_daemon_cache_file};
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

/// Maximum byte size read for `<skill_dir>/work-queue.md` or `active-queue.md` (128 KiB).
pub const MAX_BACKLOG_FILE_BYTES: usize = 128 * KIB_BYTES;
/// Maximum queued To-Do items returned in the live `backlog` projection.
pub const MAX_BACKLOG_ITEMS: usize = 200;
/// Maximum byte size read for T3 Code's local schedules file (256 KiB).
pub const MAX_T3_SCHEDULES_FILE_BYTES: usize = 256 * KIB_BYTES;
const MAX_T3_SCHEDULE_ITEMS: usize = 128;

/// Staged local git branch entry projected into `backlog.staged_branches`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklogBranchItem {
    pub name: String,
    pub sha: String,
    pub ahead: u64,
    pub subject: String,
}

/// Queued To-Do item projected into `backlog.todo_items` and `backlog.queue_items`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklogTodoItem {
    pub title: String,
    pub status: String,
    pub tag: String,
}

/// Backlog projection for `/v1/live`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklogReport {
    pub count: usize,
    pub staged_count: usize,
    pub queue_count: usize,
    pub staged_branches: Vec<BacklogBranchItem>,
    pub todo_items: Vec<BacklogTodoItem>,
    pub queue_items: Vec<BacklogTodoItem>,
}

// Markdown is an independent, read-only export. It cannot establish queue state.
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
        "SELECT count(*) FROM backlog_items WHERE terminal_receipt_json IS NULL AND status != 'proposed'",
        [],
        |r| r.get(0),
    )?;
    let mut stmt = tx.prepare(
        "SELECT id,title,status,priority,repo,source FROM backlog_items
         WHERE terminal_receipt_json IS NULL AND status != 'proposed' ORDER BY priority,seq LIMIT ?",
    )?;
    let items = stmt.query_map([i64::try_from(MAX_BACKLOG_ITEMS)?], |row| {
        let title: String = row.get(1)?;
        let repo = redact_string(&row.get::<_, String>(4)?);
        let source = row.get::<_, Option<String>>(5)?.map(|s| redact_string(&s));
        Ok(json!({
            "id": row.get::<_, String>(0)?, "title": redact_string(&title).chars().take(120).collect::<String>(),
            "status": row.get::<_, String>(2)?, "priority": row.get::<_, String>(3)?,
            "repo":repo, "tag":repo, "source":source
        }))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(
        json!({"count":count,"queue_count":count,"staged_count":null,
        "staged_branches":[],"todo_items":items,"queue_items":items}),
    )
}

#[test]
fn live_backlog_excludes_proposals_before_limiting_the_queue() {
    let dir = crate::storage::tests::TempDir::new("live-backlog-intake");
    let db = rusqlite::Connection::open(dir.path().join("backlog.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TABLE backlog_items(seq INTEGER PRIMARY KEY, id, title, status, priority, repo, source, terminal_receipt_json);
         INSERT INTO backlog_items VALUES (1,'a','Review','proposed','P0','app','manual',NULL),
                                          (2,'b','Run','todo','P2','app','manual',NULL);",
    ).unwrap();
    let report = live_backlog(Some(dir.path()));
    for key in ["count", "queue_count"] {
        assert_eq!(report[key], 1);
    }
    for key in ["todo_items", "queue_items"] {
        assert_eq!(report[key].as_array().unwrap().len(), 1);
        assert_eq!(report[key][0]["id"], "b");
    }
}

fn extract_backlog_status(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let Some(idx) = lower.find("state:") else {
        return "To-Do".to_owned();
    };
    let after = &line[idx + "state:".len()..];
    let raw = after
        .split(['·', '\n', '\r'])
        .next()
        .unwrap_or_default()
        .trim();
    let low = raw.to_ascii_lowercase();
    if low.starts_with("done") || low.get(..24).unwrap_or(&low).contains("merged") {
        return "Done".to_owned();
    }
    if low.starts_with("dropped") {
        return "Dropped".to_owned();
    }
    if low.starts_with("hold") {
        return "HOLD".to_owned();
    }
    if low.starts_with("needs review") {
        return "Needs Review".to_owned();
    }
    if low.starts_with("in progress") {
        return "In Progress".to_owned();
    }
    if low.starts_with("backlog") {
        return "Backlog".to_owned();
    }
    if low.starts_with("to-do") || low.starts_with("todo") {
        return "To-Do".to_owned();
    }
    if low.starts_with("reserved") {
        return "Reserved".to_owned();
    }
    let short = raw.split([';', '(', ',']).next().unwrap_or_default().trim();
    if short.is_empty() {
        "To-Do".to_owned()
    } else {
        short.chars().take(28).collect()
    }
}

fn parse_backlog_markdown(text: &str, is_active_queue: bool) -> Vec<BacklogTodoItem> {
    let has_h1 = text.lines().any(|l| l.trim_start().starts_with("# "));
    let mut in_todo = is_active_queue || !has_h1;
    let mut saw_todo_heading = false;
    let mut current_tag = "Queue".to_owned();
    let mut items = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("# ") {
            let heading = rest.trim().to_ascii_lowercase();
            if heading.starts_with("to-do") || heading.starts_with("todo") {
                in_todo = true;
                saw_todo_heading = true;
                current_tag = "Queue".to_owned();
                continue;
            } else if saw_todo_heading {
                break;
            }
            continue;
        }
        if !in_todo {
            continue;
        }
        if let Some(rest) = line.strip_prefix("## ") {
            let tag = redact_string(rest.trim());
            let truncated: String = tag.chars().take(24).collect();
            current_tag = if truncated.is_empty() {
                "Queue".to_owned()
            } else {
                truncated
            };
            continue;
        }
        let Some(after_bullet) = line.strip_prefix("- ") else {
            continue;
        };
        let raw_title = if let Some(rest) = after_bullet.trim_start().strip_prefix("**")
            && let Some((bold, _)) = rest.split_once("**")
        {
            bold.trim()
        } else {
            after_bullet.split('·').next().unwrap_or_default().trim()
        };
        if raw_title.chars().count() < 3 {
            continue;
        }
        let status = extract_backlog_status(line);
        if matches!(status.as_str(), "Done" | "Dropped") {
            continue;
        }
        let title: String = redact_string(raw_title).chars().take(120).collect();
        items.push(BacklogTodoItem {
            title,
            status,
            tag: current_tag.clone(),
        });
        if items.len() >= MAX_BACKLOG_ITEMS {
            break;
        }
    }
    items
}

/// Read optional `<skill_dir>/work-queue.md` or `active-queue.md` fail-closed
/// (no reparse/symlink, bounded 128 KiB) into a structured [`BacklogReport`].
#[must_use]
pub fn read_backlog_summary(skill_dir: Option<&Path>) -> BacklogReport {
    markdown_backlog(skill_dir).unwrap_or_default()
}

fn markdown_backlog(skill_dir: Option<&Path>) -> Option<BacklogReport> {
    let dir = skill_dir?;
    if dir.as_os_str().is_empty() || has_parent_dir(dir) || verify_dir_no_reparse(dir).is_err() {
        return None;
    }
    for (file_name, is_active_queue) in [("active-queue.md", true), ("work-queue.md", false)] {
        match inspect_daemon_cache_file(dir, file_name) {
            CachePresence::Missing => continue,
            CachePresence::Invalid => return None,
            CachePresence::Present(path) => {
                let Ok(bytes) = storage_read(&path, MAX_BACKLOG_FILE_BYTES) else {
                    return None;
                };
                let text = String::from_utf8_lossy(&bytes);
                let todo_items = parse_backlog_markdown(&text, is_active_queue);
                let queue_count = todo_items.len();
                return Some(BacklogReport {
                    count: queue_count,
                    staged_count: 0,
                    queue_count,
                    staged_branches: Vec::new(),
                    todo_items: todo_items.clone(),
                    queue_items: todo_items,
                });
            }
        }
    }
    None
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
            .map(|s| truncate_chars(&redact_string(s.trim()), 120))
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
