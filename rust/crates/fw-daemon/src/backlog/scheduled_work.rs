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

/// Longest title kept for a schedule's item; the full prompt lives in `notes`.
const SCHEDULE_TITLE_BYTES: usize = 160;

/// Concise title: `[Sched] <name>: <first non-empty prompt line>`.
fn schedule_title(name: &str, prompt: &str) -> String {
    let first = prompt
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    let clean: String = format!("[Sched] {}: {first}", name.trim())
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    bounded(&clean, SCHEDULE_TITLE_BYTES.min(MAX_TITLE_BYTES))
}

/// `prompt-sha256:<hex>` over the whole trimmed prompt.
fn prompt_fingerprint(prompt: &str) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "prompt-sha256:{}",
        hex::encode(Sha256::digest(prompt.trim().as_bytes()))
    )
}

/// Prompt fingerprint at byte 0, occurrence metadata, then the full prompt.
fn schedule_notes(run: &DueScheduleRun, fingerprint_line: &str) -> String {
    let head = format!(
        "{fingerprint_line}Scheduled occurrence {} (run #{}).\n\n",
        run.occurrence_id, run.run_number
    );
    bounded(&format!("{head}{}", run.prompt.trim()), MAX_NOTES_BYTES)
}

/// Outcome of one backlog-routed occurrence.
#[derive(Debug, PartialEq, Eq)]
pub struct Backlogged {
    pub id: String,
    pub refreshed: bool,
}

impl Ledger {
    /// Create the schedule's active item, or refresh the one that already exists.
    /// An active item in the same repo with the same title and prompt
    /// fingerprint also counts as a match, so two schedules with the same name
    /// and prompt share one item.
    pub fn schedule_item(&mut self, repo: &str, run: &DueScheduleRun) -> Result<Backlogged> {
        let repo = normalize_repo(repo)?;
        let source = schedule_source(&run.schedule_id);
        if source.len() > MAX_SOURCE_BYTES {
            return Err(Error::Invalid);
        }
        let title = schedule_title(&run.name, &run.prompt);
        let fingerprint_line = format!("{}\n", prompt_fingerprint(&run.prompt));
        let notes = schedule_notes(run, &fingerprint_line);
        self.write(|tx| {
            let now = Utc::now().to_rfc3339();
            // Another schedule's item matches only when the title and the
            // leading prompt-fingerprint header line both agree, so prompts
            // that share a long prefix or mention another fingerprint never
            // collapse into one item.
            let found: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT id,source FROM backlog_items
                     WHERE terminal_receipt_json IS NULL AND status!='proposed' AND repo=?1
                       AND (source=?2 OR (title=?3 AND substr(notes, 1, length(?4)) = ?4))
                     ORDER BY source IS ?2 DESC, seq DESC LIMIT 1",
                    params![repo, source, title, fingerprint_line],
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
    let done = Ledger::open_fenced(dir, run.routing.fence_epoch)
        .and_then(|mut ledger| ledger.schedule_item(repo, run))
        .map_err(|err| match err {
            Error::Invalid => "backlog_invalid",
            Error::Conflict => "backlog_conflict",
            Error::StaleFencingToken => "stale_fencing_token",
            Error::StaleFenceEpoch(_) => "stale_fence_epoch",
            Error::Missing | Error::Unavailable => "backlog_unavailable",
        })?;
    Ok(if done.refreshed {
        format!("backlogged: {} (refreshed)", done.id)
    } else {
        format!("backlogged: {}", done.id)
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::schedules::{ExecutionMode, RunRoute, ScheduleCategory, ScheduleRouting};

    pub(in crate::backlog) fn run(schedule_id: &str, prompt: &str, occurrence: &str) -> DueScheduleRun {
        DueScheduleRun {
            compute: None,
            legacy_target: false,
            execution_mode: ExecutionMode::Console,
            use_schedule_provider: false,
            routing: ScheduleRouting {
                fence_epoch: 0,
                read_only: false, target_node: None,
                route: RunRoute::Backlog,
                actions_mode: Default::default(),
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
    fn matching_proposal_does_not_suppress_scheduled_work() {
        let dir = crate::storage::tests::TempDir::new("scheduled-intake");
        let mut db = Ledger::open(dir.path()).unwrap();
        let run = run("sched-1", "Audit deps", "o1");
        let proposal = serde_json::json!({
            "source": "manual", "title": schedule_title(&run.name, &run.prompt),
            "description": format!("{}\n", prompt_fingerprint(&run.prompt))
        });
        db.propose(serde_json::from_value(proposal).unwrap()).unwrap();
        let created = db.schedule_item("orbis", &run).unwrap();
        assert!(!created.refreshed);
        assert_eq!(created.id, "BL-0002");
        assert!(db.schedule_item("orbis", &run).unwrap().refreshed);
        assert_eq!(db.0.query_row("SELECT status FROM backlog_items WHERE id='BL-0002'",
            [], |r| r.get::<_, String>(0)).unwrap(), "todo");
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
    fn long_prompts_sharing_a_prefix_stay_distinct_and_keep_their_text() {
        let dir = dir();
        // Near the 8 KiB prompt cap: the old `[Sched] <name>: <prompt>` title
        // truncated both prompts to the same text.
        let prefix = "Review every open PR and summarize risk. ".repeat(199);
        let a = format!("{prefix}Then post to channel A.");
        let b = format!("{prefix}Then post to channel B.");
        assert!(a.len() <= crate::schedules::MAX_PROMPT_BYTES);
        let old_title = |p: &str| bounded(&format!("[Sched] Weekly audit: {p}"), MAX_TITLE_BYTES);
        assert_eq!(old_title(&a), old_title(&b));
        let first = enqueue_scheduled(Some(&dir), &run("sched-1", &a, "o1")).unwrap();
        let second = enqueue_scheduled(Some(&dir), &run("sched-2", &b, "o2")).unwrap();
        assert_eq!(first, "backlogged: BL-0001");
        assert_eq!(second, "backlogged: BL-0002");
        let ledger = Ledger::open(&dir).unwrap();
        let mut stmt = ledger
            .0
            .prepare("SELECT title,notes FROM backlog_items ORDER BY seq")
            .unwrap();
        let items: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        for ((title, notes), prompt) in items.iter().zip([&a, &b]) {
            assert!(title.len() <= SCHEDULE_TITLE_BYTES && title.starts_with("[Sched] "));
            assert!(notes.len() <= MAX_NOTES_BYTES);
            assert!(notes.contains(&prompt_fingerprint(prompt)));
            let body = notes.split_once("\n\n").unwrap().1;
            assert!(
                body.len() > 8_000 && prompt.starts_with(body),
                "bounded prompt kept"
            );
        }
        // A short prompt fits in notes whole.
        let short = schedule_notes(&run("sched-3", "Line one\nLine two", "o3"), "fp");
        assert!(short.ends_with("Line one\nLine two"));
        assert_eq!(
            schedule_title("Weekly audit", "\n Line one\nLine two"),
            "[Sched] Weekly audit: Line one"
        );
        assert_eq!(items[0].0, items[1].0, "titles alone would have collided");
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
                    claim_fence_epoch: None,
                    status: "dropped".into(),
                    receipt: TerminalReceipt {
                        kind: "dropped_by_owner".into(),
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

    #[test]
    fn max_prompt_is_not_truncated_and_body_fingerprint_does_not_collide() {
        let dir = dir();
        let max_len = crate::schedules::MAX_PROMPT_BYTES;
        let tail = "-END-MARKER";
        let full_prompt = format!("First line\n{}{tail}", "a".repeat(max_len - "First line\n".len() - tail.len()));
        assert_eq!(full_prompt.len(), max_len);
        assert_eq!(
            enqueue_scheduled(Some(&dir), &run("sched-max", &full_prompt, "o1")).unwrap(),
            "backlogged: BL-0001"
        );
        let ledger = Ledger::open(&dir).unwrap();
        let notes: String = ledger
            .0
            .query_row("SELECT notes FROM backlog_items WHERE id='BL-0001'", [], |r| r.get(0))
            .unwrap();
        assert!(notes.ends_with(tail), "full 8 KiB prompt must not be truncated");

        // A second schedule with the same title whose body mentions another prompt's fingerprint
        // must not collapse onto an unrelated item.
        let prompt_b = "Shared title\nRun audit B";
        let fp_b = prompt_fingerprint(prompt_b);
        let prompt_a = format!("Shared title\nMentioning {fp_b} in body");
        assert_eq!(
            enqueue_scheduled(Some(&dir), &run("sched-a", &prompt_a, "o2")).unwrap(),
            "backlogged: BL-0002"
        );
        assert_eq!(
            enqueue_scheduled(Some(&dir), &run("sched-b", prompt_b, "o3")).unwrap(),
            "backlogged: BL-0003"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
