//! Backlog items for schedules routed to `backlog`. These occurrences start no
//! AI run. Each one creates or refreshes one active `todo` item whose provenance
//! is `source = "schedule:<schedule_id>"`. Repeated ticks refresh that item
//! instead of adding duplicates. Terminal items are never changed, and no
//! branch or PR number is ever invented.

use super::*;
use crate::schedules::DueScheduleRun;

/// Provenance stored in `backlog_items.source` for a schedule's item.
#[must_use]
pub fn schedule_source(schedule_id: &str) -> String {
    format!("schedule:{schedule_id}")
}

fn bounded(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Outcome of one backlog-routed occurrence.
#[derive(Debug, PartialEq, Eq)]
pub struct Backlogged {
    pub id: String,
    pub refreshed: bool,
}

impl Ledger {
    /// Create the schedule's active item, or refresh the one that already exists.
    /// An active item in the same repo with the same title also counts as a match,
    /// so two schedules with the same prompt share one item.
    pub fn schedule_item(&mut self, repo: &str, run: &DueScheduleRun) -> Result<Backlogged> {
        let repo = normalize_repo(repo)?;
        let source = schedule_source(&run.schedule_id);
        if source.len() > MAX_SOURCE_BYTES {
            return Err(Error::Invalid);
        }
        let title = bounded(
            &format!("[Sched] {}: {}", run.name.trim(), run.prompt.trim()),
            MAX_TITLE_BYTES,
        );
        let notes = bounded(
            &format!(
                "Scheduled occurrence {} (run #{}).",
                run.occurrence_id, run.run_number
            ),
            MAX_NOTES_BYTES,
        );
        self.write(|tx| {
            let now = Utc::now().to_rfc3339();
            let found: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT id,source FROM backlog_items
                     WHERE terminal_receipt_json IS NULL AND repo=?1 AND (source=?2 OR title=?3)
                     ORDER BY source IS ?2 DESC, seq DESC LIMIT 1",
                    params![repo, source, title],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((id, existing_source)) = found {
                if existing_source.as_deref() == Some(source.as_str()) {
                    tx.execute(
                        "UPDATE backlog_items SET title=?1,notes=?2,updated_at=?3
                         WHERE id=?4 AND terminal_receipt_json IS NULL",
                        params![title, notes, now, id],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE backlog_items SET updated_at=?1
                         WHERE id=?2 AND terminal_receipt_json IS NULL",
                        params![now, id],
                    )?;
                }
                event(tx, &id, &now, "schedule_refresh")?;
                return Ok(Backlogged {
                    id,
                    refreshed: true,
                });
            }
            let entry = Entry {
                repo,
                title,
                status: Some("todo".into()),
                source: Some(source),
                notes: Some(notes),
                ..Entry::default()
            };
            let id = merge(tx, &entry, &now, "schedule")?;
            Ok(Backlogged {
                id,
                refreshed: false,
            })
        })
    }
}

/// Route one due occurrence to the backlog ledger in `dir` and return a short
/// outcome such as `backlogged: BL-0007`.
///
/// # Errors
/// Returns a stable code when the ledger is missing, full or rejects the item.
pub fn enqueue_scheduled(
    dir: Option<&Path>,
    run: &DueScheduleRun,
) -> std::result::Result<String, String> {
    let dir = dir.ok_or("backlog_unavailable")?;
    let repo = run
        .routing
        .backlog_repo
        .as_deref()
        .ok_or("backlog_repo_missing")?;
    let done = Ledger::open(dir)
        .and_then(|mut ledger| ledger.schedule_item(repo, run))
        .map_err(|err| match err {
            Error::Invalid => "backlog_invalid",
            Error::Conflict => "backlog_conflict",
            Error::Missing | Error::Unavailable => "backlog_unavailable",
        })?;
    Ok(if done.refreshed {
        format!("backlogged: {} (refreshed)", done.id)
    } else {
        format!("backlogged: {}", done.id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedules::{ExecutionMode, RunRoute, ScheduleCategory, ScheduleRouting};

    fn run(schedule_id: &str, prompt: &str, occurrence: &str) -> DueScheduleRun {
        DueScheduleRun {
            compute: None,
            legacy_target: false,
            execution_mode: ExecutionMode::Console,
            routing: ScheduleRouting {
                route: RunRoute::Backlog,
                backlog_repo: Some("Owner/Repo.git".into()),
            },
            core_id: None,
            category: ScheduleCategory::Custom,
            schedule_id: schedule_id.into(),
            name: "Weekly audit".into(),
            prompt: prompt.into(),
            target_thread_id: None,
            provider: None,
            model: None,
            reasoning_effort: None,
            scheduled_for_ms: 0,
            run_number: 1,
            occurrence_id: occurrence.into(),
        }
    }

    fn dir() -> std::path::PathBuf {
        crate::storage::tests::temp_root("fw-backlog-scheduled")
    }

    /// id, status, source, branch, pr_number.
    type Row = (String, String, String, Option<String>, Option<i64>);

    fn rows(dir: &Path) -> Vec<Row> {
        let ledger = Ledger::open(dir).unwrap();
        let mut stmt = ledger
            .0
            .prepare("SELECT id,status,source,branch,pr_number FROM backlog_items ORDER BY seq")
            .unwrap();
        stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    }

    #[test]
    fn repeated_ticks_refresh_one_todo_with_schedule_provenance() {
        let dir = dir();
        let first = enqueue_scheduled(Some(&dir), &run("sched-1", "Audit deps", "o1")).unwrap();
        assert_eq!(first, "backlogged: BL-0001");
        let again = enqueue_scheduled(Some(&dir), &run("sched-1", "Audit deps v2", "o2")).unwrap();
        assert_eq!(again, "backlogged: BL-0001 (refreshed)");
        let all = rows(&dir);
        assert_eq!(all.len(), 1);
        let (_, status, source, branch, pr) = &all[0];
        assert_eq!(
            (status.as_str(), source.as_str()),
            ("todo", "schedule:sched-1")
        );
        assert!(branch.is_none() && pr.is_none());
        let ledger = Ledger::open(&dir).unwrap();
        let (repo, title): (String, String) = ledger
            .0
            .query_row("SELECT repo,title FROM backlog_items", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(repo, "owner/repo");
        assert_eq!(title, "[Sched] Weekly audit: Audit deps v2");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn same_content_from_another_schedule_is_deduplicated() {
        let dir = dir();
        enqueue_scheduled(Some(&dir), &run("sched-1", "Same", "o1")).unwrap();
        let other = enqueue_scheduled(Some(&dir), &run("sched-2", "Same", "o2")).unwrap();
        assert_eq!(other, "backlogged: BL-0001 (refreshed)");
        assert_eq!(rows(&dir)[0].2, "schedule:sched-1");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn terminal_items_are_never_touched_and_a_new_todo_is_opened() {
        let dir = dir();
        enqueue_scheduled(Some(&dir), &run("sched-1", "Rotate keys", "o1")).unwrap();
        let mut ledger = Ledger::open(&dir).unwrap();
        ledger
            .close(
                "BL-0001",
                Close {
                    status: "dropped".into(),
                    receipt: TerminalReceipt {
                        kind: "dropped_by_ariel".into(),
                        reference: "manual".into(),
                        at: Utc::now(),
                        note: "not needed".into(),
                    },
                },
            )
            .unwrap();
        let next = enqueue_scheduled(Some(&dir), &run("sched-1", "Rotate keys", "o2")).unwrap();
        assert_eq!(next, "backlogged: BL-0002");
        let all = rows(&dir);
        assert_eq!(all[0].1, "dropped");
        assert_eq!(all[1].1, "todo");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_dir_or_repo_fails_closed() {
        let mut r = run("sched-1", "x", "o1");
        assert_eq!(
            enqueue_scheduled(None, &r).unwrap_err(),
            "backlog_unavailable"
        );
        r.routing.backlog_repo = None;
        let dir = dir();
        assert_eq!(
            enqueue_scheduled(Some(&dir), &r).unwrap_err(),
            "backlog_repo_missing"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
