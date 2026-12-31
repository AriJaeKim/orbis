use super::*;
use crate::schedules::{ActionsMode, DueScheduleRun, MAX_OUTCOME_LEN, RunRoute};
use fw_core::schedule_actions::{
    ActionPolicyConfig, Decision, ProposedAction, content_fingerprint, evaluate_action_policy,
    parse_action_envelopes,
};

#[derive(Default)]
pub(crate) struct Receipt {
    todo: usize,
    review: usize,
    failed: bool,
}

impl Receipt {
    pub(crate) fn append_to(self, mut text: String) -> String {
        let suffix = if self.failed {
            " | actions: storage unavailable".to_owned()
        } else if self.todo + self.review == 0 {
            return text;
        } else {
            format!(" | actions: +{} todo, +{} approval", self.todo, self.review)
        };
        let mut end = text.len().min(MAX_OUTCOME_LEN.saturating_sub(suffix.len()));
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str(&suffix);
        text
    }
}

pub(crate) fn materialize_reply_actions(
    dir: Option<&Path>,
    run: &DueScheduleRun,
    reply: &str,
) -> Receipt {
    if run.routing.actions_mode.is_off() || run.routing.route == RunRoute::Backlog {
        return Receipt::default();
    }
    let actions = parse_action_envelopes(reply, &run.schedule_id).accepted;
    if actions.is_empty() {
        return Receipt::default();
    }
    let config = ActionPolicyConfig {
        allow_auto_queue: run.routing.actions_mode == ActionsMode::Backlog,
        ..Default::default()
    };
    dir.ok_or(Error::Unavailable)
        .and_then(|dir| Ledger::open_fenced(dir, run.routing.fence_epoch))
        .and_then(|mut ledger| materialize(&mut ledger, run, actions, &config))
        .unwrap_or_else(|_| Receipt {
            failed: true,
            ..Default::default()
        })
}

fn materialize(
    ledger: &mut Ledger,
    run: &DueScheduleRun,
    actions: Vec<ProposedAction>,
    config: &ActionPolicyConfig,
) -> Result<Receipt> {
    let source = format!("schedule_action:{}", run.schedule_id);
    ledger.write(|tx| insert_actions(tx, run, actions, config, &source))
}

fn insert_actions(
    tx: &Transaction,
    run: &DueScheduleRun,
    actions: Vec<ProposedAction>,
    config: &ActionPolicyConfig,
    source: &str,
) -> Result<Receipt> {
    // The immediate transaction serializes both budget and identity checks.
    let now = Utc::now();
    let recent: u32 = tx.query_row(
        "SELECT count(*) FROM backlog_events e JOIN backlog_items i ON i.id=e.item_id
             WHERE i.source=?1 AND e.at>=?2 AND e.event_kind IN
             ('schedule_action_created','schedule_action_needs_approval')",
        params![source, (now - chrono::Duration::hours(1)).to_rfc3339()],
        |r| r.get(0),
    )?;
    let now = now.to_rfc3339();
    let mut receipt = Receipt::default();
    for mut action in actions {
        let configured = run.routing.backlog_repo.as_deref();
        let Some(raw) = action.repo.as_deref().or(configured) else {
            continue;
        };
        let Ok(repo) = normalize_repo(raw) else {
            continue;
        };
        if configured.is_some_and(|target| target != repo) {
            continue;
        }
        action.repo = Some(repo.clone());
        let header = format!(
            "action-sha256:{}\n",
            content_fingerprint(&action, &run.schedule_id)
        );
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM backlog_items
             WHERE source=?1 AND substr(notes,1,length(?2))=?2)",
            params![source, header],
            |r| r.get::<_, bool>(0),
        )? {
            continue;
        }
        let admitted = receipt.todo + receipt.review;
        let remaining = config
            .max_actions_per_window
            .saturating_sub(recent as usize + admitted);
        let (status, priority, kind, notice) =
            match evaluate_action_policy(&action, config, admitted, remaining) {
                Decision::Rejected(_) => continue,
                Decision::AutoQueue { priority } => {
                    receipt.todo += 1;
                    ("todo", priority, "schedule_action_created", String::new())
                }
                Decision::NeedsApproval(reason) => {
                    receipt.review += 1;
                    (
                        "blocked",
                        action.priority.max(config.max_priority),
                        "schedule_action_needs_approval",
                        format!("[Needs Approval: {reason}]\n"),
                    )
                }
            };
        let notes = format!(
            "{header}{notice}Scheduled occurrence {}\n{}",
            run.occurrence_id,
            action.notes.unwrap_or_default()
        );
        merge(
            tx,
            &Entry {
                repo,
                title: crate::harness_api::redact_text(&action.title),
                priority: Some(format!("{priority:?}")),
                status: Some(status.into()),
                source: Some(source.to_owned()),
                notes: Some(crate::harness_api::redact_text(&notes)),
                ..Default::default()
            },
            &now,
            kind,
        )?;
    }
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn run() -> DueScheduleRun {
        let mut run = super::super::scheduled_work::tests::run("audit", "check", "first");
        run.routing.route = RunRoute::Thread;
        run.routing.actions_mode = ActionsMode::Backlog;
        run.routing.backlog_repo = Some("owner/repo".into());
        run
    }

    fn reply(titles: &[&str]) -> String {
        let actions: Vec<_> = titles
            .iter()
            .map(|title| serde_json::json!({"kind":"backlog_todo","title":title}))
            .collect();
        format!(
            "```orbis-actions\n{}\n```",
            serde_json::json!({"version":1,"actions":actions})
        )
    }

    #[test]
    fn scheduled_items_and_reply_actions_use_the_admitted_epoch() {
        let dir = crate::storage::tests::TempDir::new("scheduled-backlog-fence");
        let mut action = run();
        action.routing.fence_epoch = 4;
        let mut item = super::super::scheduled_work::tests::run("audit", "check", "second");
        item.routing.fence_epoch = 5;
        let write = |run: &DueScheduleRun| {
            materialize_reply_actions(Some(dir.path()), run, &reply(&["inspect docs"]))
        };
        enqueue_scheduled(Some(dir.path()), &item).unwrap();
        assert!(write(&action).failed);
        action.routing.fence_epoch = 6;
        assert_eq!(write(&action).todo, 1);
        assert_eq!(
            enqueue_scheduled(Some(dir.path()), &item).unwrap_err(),
            "stale_fence_epoch"
        );
    }

    #[test]
    fn credentials_are_redacted_in_sqlite() {
        let dir = crate::storage::tests::temp_root("actions-redaction");
        let key = ["sk-", "proj-", "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"].concat();
        let payload = serde_json::json!({"version":1,"actions":[{"kind":"backlog_todo",
            "title":format!("Check {key}"),"notes":format!("Inspect {key}")}]});
        materialize_reply_actions(
            Some(&dir),
            &run(),
            &format!("```orbis-actions\n{payload}\n```"),
        );
        let (title, notes): (String, String) = Ledger::open(&dir)
            .unwrap()
            .0
            .query_row("SELECT title, notes FROM backlog_items", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert!(!title.contains(&key) && !notes.contains(&key));
        assert!(title.starts_with("Check ") && notes.contains("Inspect "));
    }

    #[test]
    fn risk_review_and_restart_dedup() {
        let dir = crate::storage::tests::temp_root("actions-risk");
        let mut run = run();
        let body = reply(&[
            "delete files",
            "force-push branch",
            "prod-deploy",
            "read secrets",
            "create recurring schedule",
            "inspect docs",
        ]);
        let first = materialize_reply_actions(Some(&dir), &run, &body);
        assert_eq!((first.todo, first.review), (1, 5));
        run.occurrence_id = "later".into();
        let replay = materialize_reply_actions(Some(&dir), &run, &body);
        assert_eq!((replay.todo, replay.review), (0, 0));
        run.routing.actions_mode = ActionsMode::Review;
        assert_eq!(
            materialize_reply_actions(Some(&dir), &run, &reply(&["inspect tests"])).review,
            1
        );
        let ledger = Ledger::open(&dir).unwrap();
        let count: u32 = ledger
            .0
            .query_row(
                "SELECT count(*) FROM backlog_items WHERE status='blocked'
             AND instr(notes,'[Needs Approval: ' )>0 AND branch IS NULL AND pr_number IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 6);
        let total: u32 = ledger
            .0
            .query_row("SELECT count(*) FROM backlog_items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total, 7);
    }

    #[test]
    fn run_and_rolling_window_limits_include_approvals() {
        let dir = crate::storage::tests::temp_root("actions-budget");
        let mut ledger = Ledger::open(&dir).unwrap();
        let mut run = run();
        let config = ActionPolicyConfig {
            max_actions_per_run: 2,
            max_actions_per_window: 3,
            ..Default::default()
        };
        for (id, expected) in [("one", 2), ("two", 1), ("three", 0)] {
            run.occurrence_id = id.into();
            let body = reply(&[id, &format!("{id} more"), &format!("{id} extra")]);
            let actions = parse_action_envelopes(&body, &run.schedule_id).accepted;
            assert_eq!(
                materialize(&mut ledger, &run, actions, &config)
                    .unwrap()
                    .review,
                expected
            );
        }
    }

    #[test]
    fn missing_malformed_off_and_wrong_repo_are_inert() {
        let mut run = run();
        for body in ["plain", "```orbis-actions\n{bad}\n```"] {
            assert!(!materialize_reply_actions(None, &run, body).failed);
        }
        run.routing.actions_mode = ActionsMode::Off;
        assert!(!materialize_reply_actions(None, &run, &reply(&["inspect docs"])).failed);
        run.routing.actions_mode = ActionsMode::Backlog;
        let dir = crate::storage::tests::temp_root("actions-repo");
        let body =
            reply(&["inspect docs"]).replace("\"title\"", "\"repo\":\"other/repo\",\"title\"");
        assert_eq!(materialize_reply_actions(Some(&dir), &run, &body).todo, 0);
    }
}
