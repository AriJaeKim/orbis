use super::*;
use crate::runner::{ServiceError, SessionService, StartDelegateRequest};
use crate::threads::NewThread;

impl SessionService {
    // The shared store includes local runs too. Keep the runner count as a
    // floor for reservations and fail closed on incomplete observations.
    pub(crate) fn refill_delegate_count(&self, item: Option<&str>) -> Option<usize> {
        let local = self.active_delegate_count()?;
        let key = item.map(|id| format!("refill-{id}"));
        let mut active = 0;
        let complete = self
            .thread_store()
            .lock()
            .ok()?
            .all_delegates(
                || true,
                |run| {
                    if !run.state.is_terminal() {
                        active += 1;
                        if let Some(key) = &key
                            && let Some(suffix) = run.id.strip_prefix(key)
                            && (suffix.is_empty() || suffix.starts_with('-'))
                        {
                            return false;
                        }
                    }
                    true
                },
            )
            .ok()?;
        complete.then_some(active.max(local))
    }
}

// Immutable history survives claim deletion and daemon restarts. An explicit
// backlog edit starts a new attempt sequence. Reconciliation is not an edit.
const RETRY_DELAYS_S: [i64; 2] = [60, 300];

pub(crate) fn retry_allowed(db: &Connection, id: &str, now: chrono::DateTime<Utc>) -> Result<bool> {
    let mut stmt = db.prepare(
        "SELECT event_kind,at FROM backlog_events WHERE item_id=?
         AND event_kind IN ('auto_refill_failed','auto_refill_recovered','upsert')
         ORDER BY event_id DESC LIMIT 3",
    )?;
    let mut rows = stmt.query([id])?;
    let mut failures = 0;
    let mut last = None;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(0)? == "upsert" {
            break;
        }
        failures += 1;
        if last.is_none() {
            last = Some(chrono::DateTime::parse_from_rfc3339(&row.get::<_, String>(1)?)
                .map_err(|_| Error::Invalid)?);
        }
    }
    Ok(last.is_none_or(|at| RETRY_DELAYS_S.get(failures - 1)
        .is_some_and(|delay| now.signed_duration_since(at).num_seconds() >= *delay)))
}

pub(crate) fn refill_prompt(id: &str, repo: &str, branch: &str, title: &str, notes: &str) -> String {
    format!("Work on backlog item {id} in repository {repo} (branch {branch}): {title}\n{notes}")
}

impl Ledger {
    pub(crate) fn refill(
        &mut self,
        id: &str,
        admit: impl FnOnce(usize) -> std::result::Result<usize, &'static str>,
        svc: &SessionService,
        provider: &str,
        (model, effort): (&str, Option<crate::dispatch_eval::EffortLevel>),
        revision: &str,
    ) -> Result<&'static str> {
        // The delegate rechecks policy at dispatch. Avoid durable claims and
        // parent threads for providers already known to be ineligible.
        match svc.delegate_policy(Some(provider)) {
            Ok(_) => {}
            Err(ServiceError::ManagedProviderDenied) => return Ok(crate::managed::DENIED),
            Err(_) => return Ok(crate::managed::UNAVAILABLE),
        }
        let now = Utc::now();
        let path: Option<String> = self.0.query_row(
            "SELECT worktree FROM backlog_items WHERE id=?", [id], |row| row.get(0)
        )?;
        if !retry_allowed(&self.0, id, now)? {
            return Ok("conflict");
        }
        let Some(worktree) = path.as_deref().and_then(|p| crate::worktrees::refill_checkout(Path::new(p))) else {
            return Ok("conflict");
        };
        let stamp = now.to_rfc3339();
        let owner = crate::execution_journal::Owner::new().map_err(|_| Error::Unavailable)?;
        let run_id = format!("refill-{id}-{}", owner.epoch);
        let mut denied = "conflict";
        let claim = self.write(|tx| {
            if tx.query_row("SELECT EXISTS(SELECT 1 FROM refill_claims WHERE item_id=?)", [id], |r| r.get::<_,bool>(0))? {
                return Ok(None);
            }
            if !retry_allowed(tx, id, now)? {
                return Ok(None);
            }
            {
                use crate::workspace_lease::workspace_key;
                let key = workspace_key(Path::new(&worktree));
                let mut active = tx.prepare(
                    "SELECT worktree FROM backlog_items WHERE status='in_progress' AND worktree IS NOT NULL"
                )?;
                for row in active.query_map([], |r| r.get::<_, String>(0))? {
                    let other = workspace_key(Path::new(&row?));
                    if key.starts_with(&other) || other.starts_with(&key) {
                        return Ok(None);
                    }
                }
            }
            // The primary serializes ticks, but live occupancy and RAM may
            // change between launches. Check both before committing a claim.
            let Some(delegates) = svc.refill_delegate_count(Some(id)) else {
                return Ok(None);
            };
            let delegate_limit = match admit(delegates) {
                Ok(limit) => limit,
                Err(reason) => {
                    denied = reason;
                    return Ok(None);
                }
            };
            let changed = tx.execute(
                "UPDATE backlog_items AS q SET status='in_progress', updated_at=?
                 WHERE id=? AND updated_at=? AND worktree=? AND status='todo' AND terminal_receipt_json IS NULL
                 AND NOT EXISTS (SELECT 1 FROM backlog_items a
                     WHERE a.status='in_progress' AND a.repo=q.repo COLLATE NOCASE)",
                params![stamp, id, revision, path],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            let task = tx.query_row(
                "SELECT repo,title,coalesce(notes,''),coalesce(branch,'')
                 FROM backlog_items WHERE id=?",
                [id],
                |r| {
                    let repo: String = r.get(0)?;
                    let title: String = r.get(1)?;
                    let notes: String = r.get(2)?;
                    let branch: String = r.get(3)?;
                    Ok(refill_prompt(id, &repo, &branch, &title, &notes))
                },
            )?;
            tx.execute("INSERT INTO refill_claims(item_id,run_id,claimed_at,owner_pid,owner_start,epoch,heartbeat_ms)
                VALUES (?,?,?,?,?,?,?)", params![id,run_id,stamp,owner.pid,owner.start_s.map(i64::try_from).transpose().map_err(|_|Error::Invalid)?,owner.epoch,owner.heartbeat_ms])?;
            event(tx, id, &stamp, "auto_refill_claimed")?;
            Ok(Some((task, delegate_limit)))
        })?;
        let Some((prompt, delegate_limit)) = claim else {
            return Ok(denied);
        };
        let mut parent_id = None;
        let result = svc
            .create_thread(
                NewThread {
                    id: None,
                    title: format!("Backlog {id}"),
                    provider: provider.into(),
                    model: model.into(),
                    project_id: None,
                },
                now,
            )
            .and_then(|parent| {
                parent_id = Some(parent.id.clone());
                svc.create_refill_delegate(
                    StartDelegateRequest {
                        id: Some(run_id.clone()),
                        parent_thread_id: parent.id,
                        provider: provider.into(),
                        model: model.into(),
                        prompt,
                        worktree: Some(worktree),
                        ..Default::default()
                    },
                    effort,
                    delegate_limit,
                    now,
                )
            });
        if result.is_ok() {
            return Ok("launched");
        }
        // A post-start store failure must never make a possibly running job retryable.
        let uncertain = matches!(result, Err(ServiceError::Internal(_)))
            || svc
                .get_delegate(&run_id)
                .is_ok_and(|run| !run.state.is_terminal());
        let at_capacity = matches!(
            result,
            Err(ServiceError::Runner(crate::runner::RunnerError::AtCapacity { .. }))
        );
        let status = if at_capacity {
            "stream_limit"
        } else if matches!(
            result,
            Err(ServiceError::RunnerUnconfigured | ServiceError::Unavailable(_))
        ) {
            "executor_unavailable"
        } else {
            "launch_failed"
        };
        let outcome = self.write(|tx|{
            // A worker may already have consumed argv before PID registration
            // failed. Let reconciliation quarantine ambiguous launches.
            let uncertain = uncertain || tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM refill_launching JOIN refill_claims USING(run_id)
                 WHERE run_id=? AND worker_pid IS NULL)", [&run_id], |r| r.get::<_,bool>(0)
            )?;
            let at=Utc::now().to_rfc3339();
            if !uncertain {
                tx.execute("DELETE FROM refill_claims WHERE run_id=?", [&run_id])?;
                tx.execute("UPDATE backlog_items SET status='todo',updated_at=? WHERE id=? AND status='in_progress' AND updated_at=?",params![at,id,stamp])?;
            }
            if uncertain || !at_capacity {
                event(tx,id,&at,if uncertain {"auto_refill_uncertain"}else{"auto_refill_failed"})?;
            }
            Ok(if uncertain { "launch_uncertain" } else { status })
        })?;
        if outcome != "launch_uncertain" && let Some(pid) = parent_id {
            let _ = svc.delete_thread(&pid);
        }
        Ok(outcome)
    }
}
