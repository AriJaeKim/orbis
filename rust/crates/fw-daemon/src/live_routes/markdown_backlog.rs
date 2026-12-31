//! Markdown work-queue parser, kept for tests only.
//! The export is independent and read-only. It cannot establish queue state.
use super::backlog_schedules::{MAX_BACKLOG_ITEMS, MAX_TITLE_CHARS};
use super::helpers::{KIB_BYTES, has_parent_dir};
use super::prs::{CachePresence, inspect_daemon_cache_file};
use crate::storage::{read as storage_read, verify_dir_no_reparse};
use fw_core::secrets::redact_string;
use serde::Serialize;
use std::path::Path;

/// Maximum byte size read for `<skill_dir>/work-queue.md` or `active-queue.md` (128 KiB).
pub(super) const MAX_BACKLOG_FILE_BYTES: usize = 128 * KIB_BYTES;

/// Staged local git branch entry projected into `backlog.staged_branches`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(super) struct BacklogBranchItem {
    pub(super) name: String,
    pub(super) sha: String,
    pub(super) ahead: u64,
    pub(super) subject: String,
}

/// Queued To-Do item projected into `backlog.queue_items`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(super) struct BacklogTodoItem {
    pub(super) title: String,
    pub(super) status: String,
    pub(super) tag: String,
}

/// Backlog projection for `/v1/live`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(super) struct BacklogReport {
    pub(super) count: usize,
    pub(super) staged_count: usize,
    pub(super) queue_count: usize,
    pub(super) staged_branches: Vec<BacklogBranchItem>,
    pub(super) queue_items: Vec<BacklogTodoItem>,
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
        let title: String = redact_string(raw_title)
            .chars()
            .take(MAX_TITLE_CHARS)
            .collect();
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
pub(super) fn read_backlog_summary(skill_dir: Option<&Path>) -> BacklogReport {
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
                let queue_items = parse_backlog_markdown(&text, is_active_queue);
                let queue_count = queue_items.len();
                return Some(BacklogReport {
                    count: queue_count,
                    staged_count: 0,
                    queue_count,
                    staged_branches: Vec::new(),
                    queue_items,
                });
            }
        }
    }
    None
}
