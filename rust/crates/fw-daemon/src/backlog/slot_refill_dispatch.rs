use super::*;
use crate::failover_leases::{Reservation, ReservationError};
use crate::slot_refill_publisher::live::{burn, jobs::RefillContext, peer::Phase};
use crate::runner::{PermissionMode, PermissionModeExt, ServiceError, SessionService, StartDelegateRequest};
use crate::threads::{DelegateState, NewThread, ThreadPatch};

/// Lets a headless worker edit its checkout. It cannot answer approval requests.
const WRITE_MODE: PermissionMode = PermissionMode::AutoAcceptEdits;

impl SessionService {
    // The shared store includes local runs too. Keep the runner count as a
    // floor for reservations and fail closed on incomplete observations.
    pub(crate) fn refill_delegate_count(&self, item: Option<&str>) -> Option<usize> {
        let key = item.map(|id| format!("refill-{id}"));
        let mut active = 0;
        // Only advisory counts may run outside the session mutex. Keep
        // item-specific duplicate and occupancy checks serialized at claim.
        let mut scan = |store: &crate::threads::ThreadStore| {
            store.all_delegates(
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
            ).ok()
        };
        let complete = if item.is_some() {
            scan(&*self.thread_store().lock().ok()?)?
        } else {
            scan(&self.read_store().ok()?)?
        };
        complete.then_some(())?;
        self.refill_occupancy(active, false)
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
    #[cfg(test)]
    #[allow(
        clippy::too_many_arguments,
        reason = "test wrapper that forwards the separate refill inputs"
    )]
    pub(crate) fn refill(
        &mut self,
        checks: &mut crate::worktrees::RefillChecks,
        id: &str,
        mut admit: impl FnMut(usize) -> std::result::Result<(), &'static str>,
        svc: &SessionService,
        provider: &str,
        (model, effort): (&str, Option<crate::dispatch_eval::EffortLevel>),
        revision: &str,
    ) -> Result<&'static str> {
        self.refill_checked(checks, id, |load, _| admit(load), svc, provider, (model, effort), revision, None, |_, _| true)
    }

    #[cfg(test)]
    #[allow(
        clippy::too_many_arguments,
        reason = "test wrapper that forwards the separate refill inputs"
    )]
    pub(crate) fn refill_checked(
        &mut self,
        checks: &mut crate::worktrees::RefillChecks,
        id: &str,
        admit: impl FnMut(usize, Option<&crate::toggles::ToggleState>) -> std::result::Result<(), &'static str>,
        svc: &SessionService,
        provider: &str,
        (model, effort): (&str, Option<crate::dispatch_eval::EffortLevel>),
        revision: &str,
        failover: Option<&crate::workload_balancer::WorkloadBalancer>,
        approve_prompt: impl FnMut(&str, &crate::toggles::ToggleState) -> bool,
    ) -> Result<&'static str> {
        self.refill_planned(checks,id,admit,svc,provider,(model,effort),revision,failover,None,approve_prompt)
    }

    #[cfg(test)]
    #[allow(
        clippy::too_many_arguments,
        reason = "test wrapper that forwards the separate refill inputs"
    )]
    pub(crate) fn refill_planned(
        &mut self,
        checks: &mut crate::worktrees::RefillChecks,
        id: &str,
        admit: impl FnMut(usize, Option<&crate::toggles::ToggleState>) -> std::result::Result<(), &'static str>,
        svc: &SessionService,
        provider: &str,
        (model, effort): (&str, Option<crate::dispatch_eval::EffortLevel>),
        revision: &str,
        failover: Option<&crate::workload_balancer::WorkloadBalancer>,
        peer: Option<&dyn crate::slot_refill_publisher::live::peer::PeerLaunch>,
        approve_prompt: impl FnMut(&str, &crate::toggles::ToggleState) -> bool,
    ) -> Result<&'static str> {
        let context = RefillContext { svc, provider, model, effort, revision, failover, peer };
        self.refill_guarded(checks, id, admit, context, approve_prompt, || Ok(()))
    }

    pub(crate) fn refill_guarded(
        &mut self,
        checks: &mut crate::worktrees::RefillChecks,
        id: &str,
        mut admit: impl FnMut(usize, Option<&crate::toggles::ToggleState>) -> std::result::Result<(), &'static str>,
        context: RefillContext<'_>,
        mut approve_prompt: impl FnMut(&str, &crate::toggles::ToggleState) -> bool,
        check_meters: impl Fn() -> std::result::Result<(), &'static str>,
    ) -> Result<&'static str> {
        let RefillContext { svc, provider, model, effort, revision, failover, peer } = context;
        // Resolve the session directory before dialing. A writer can hold the
        // store mutex longer than the peer's header deadline. Re-read ESTOP itself
        // at each gate so a stop during replication or TLS still prevents submission.
        let state_dir = match svc.thread_store().lock() {
            Ok(store) => store.state_dir().to_owned(),
            Err(_) => return Ok(crate::estop::BLOCKED),
        };
        let Ok(estop) = peer.map(|_| crate::estop::DispatchCheck::prepare(&state_dir)).transpose() else {
            return Ok(crate::estop::BLOCKED);
        };
        let stopped = || crate::estop::active(&state_dir);
        if stopped() {
            return Ok(crate::estop::BLOCKED);
        }
        // A retained vote is usable only by this ledger and only for the original
        // reservation. Older events lack a stamp and cannot prove ownership.
        let retained: Option<i64> = self.0.query_row(
            "SELECT CASE WHEN event_kind='auto_refill_reserved'
                 THEN coalesce(json_extract(detail_json,'$.refill_stamp'),0) END
             FROM backlog_events WHERE item_id=?
             AND event_kind IN ('auto_refill_reserved','auto_refill_claimed') ORDER BY event_id DESC LIMIT 1",
            [id], |r| r.get(0),
        ).optional()?.flatten();
        if let Some(stamp) = retained {
            if stamp <= 0 || !failover.is_some_and(|b| b.holds_reservation("backlog", id, stamp)) {
                return Ok(if failover.is_some_and(|b| !b.can_dispatch()) { "lease_fenced" } else { "conflict" });
            }
        } else if let Some(b) = failover && let Err(reason) = b.check_refill(id) {
            return Ok(reason);
        }
        // The delegate rechecks policy at dispatch. Avoid durable claims and
        // parent threads for providers already known to be ineligible.
        let Ok(target) = crate::runner::delegate_provider(provider) else {
            return Ok("conflict");
        };
        let provider = target.as_str();
        let policy = match svc.delegate_policy(Some(provider)) {
            Ok(policy) => policy,
            Err(ServiceError::ManagedProviderDenied) => return Ok(crate::managed::DENIED),
            Err(_) => return Ok(crate::managed::UNAVAILABLE),
        };
        let now = Utc::now();
        let Some((path, old_branch, repo, head, pr, imported, read_only)) = self.0.query_row(
            "SELECT worktree,branch,repo,head_sha,pr_number IS NOT NULL,
            EXISTS(SELECT 1 FROM queue_links WHERE item_id=backlog_items.id),title FROM backlog_items WHERE id=? AND updated_at=?",
            params![id,revision], |row| Ok((row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?, row.get::<_, String>(2)?, row.get::<_, Option<String>>(3)?, row.get::<_, bool>(4)?, row.get::<_, bool>(5)?,
                burn::read_only(&row.get::<_, String>(6)?)))
        ).optional()? else {
            return Ok("conflict");
        };
        if !retry_allowed(&self.0, id, now)? {
            return Ok("conflict");
        }
        // Refuse here, before a claim, checkout, thread or failover reservation exists.
        if !read_only && policy.and_then(|p| p.limits.max_runtime_mode)
            .is_some_and(|max| WRITE_MODE.dispatch_modes().runtime_mode.is_above(Some(max)))
        {
            return Ok(crate::managed::MODE_DENIED);
        }
        let (worktree, plan) = match path.as_deref().filter(|p| !p.trim().is_empty()) {
            _ if peer.is_some() => (None, None),
            Some(p) => {
                let Some(verified) = checks.checkout(Path::new(p)) else { return Ok("conflict") };
                // A worker that can edit needs a checkout proven to match its item.
                if (imported || !read_only) && !checks.repos.matches_checkout(
                    &repo, Path::new(&verified), old_branch.as_deref(), head.as_deref(), pr,
                ) {
                    return Ok("conflict");
                }
                (Some(verified), None)
            }
            None => {
                let Some(plan) = checks.repos.plan(&repo, id, old_branch.as_deref(), head.as_deref(), pr) else { return Ok("conflict") };
                (Some(plan.path.clone()), Some(plan))
            }
        };
        let stamp = now.to_rfc3339();
        let owner = crate::execution_journal::Owner::new().map_err(|_| Error::Unavailable)?;
        let run_id = format!("refill-{id}-{}", owner.epoch);
        let denied = std::cell::Cell::new(None);
        let mut deposits = Vec::new();
        let claim = self.write(|tx| {
            let now = distributed_claims::local_tick(tx, now, &mut deposits)?;
            if tx.query_row("SELECT EXISTS(SELECT 1 FROM refill_claims WHERE item_id=?)", [id], |r| r.get::<_,bool>(0))? {
                return Ok(None);
            }
            if !retry_allowed(tx, id, now)? || distributed_claims::refill_conflict(tx, id, now)? {
                return Ok(None);
            }
            if tx.path().and_then(|p| Path::new(p).parent()).is_none_or(authority::refill_held) {
                denied.set(Some("not_backlog_main"));
                return Ok(None);
            }
            if let Some(worktree) = &worktree {
                use crate::workspace_lease::{workspace_key, workspace_keys_overlap};
                let key = workspace_key(Path::new(worktree));
                let mut active = tx.prepare(
                    "SELECT worktree FROM backlog_items WHERE status='in_progress' AND worktree IS NOT NULL"
                )?;
                for row in active.query_map([], |r| r.get::<_, String>(0))? {
                    let other = workspace_key(Path::new(&row?));
                    if workspace_keys_overlap(&key, &other) {
                        return Ok(None);
                    }
                }
            }
            // The primary serializes ticks, but live occupancy and RAM may
            // change between launches. Check both before committing a claim.
            let Some(delegates) = svc.refill_delegate_count(Some(id)) else {
                return Ok(None);
            };
            if let Err(reason) = admit(delegates, None) {
                denied.set(Some(reason));
                return Ok(None);
            }
            if !svc.admission.allows_refill() {
                denied.set(Some("draining"));
                return Ok(None);
            }
            let changed = tx.execute(
                "UPDATE backlog_items AS q SET status='in_progress', updated_at=?, claim_fence_epoch=claim_fence_epoch+1,
                 worktree=coalesce(?,worktree), branch=coalesce(?,branch)
                 WHERE id=? AND updated_at=? AND worktree IS ? AND status='todo' AND terminal_receipt_json IS NULL
                 AND NOT EXISTS (SELECT 1 FROM refill_claims WHERE item_id=q.id)",
                params![stamp, plan.as_ref().map(|p| &p.path), plan.as_ref().map(|p| &p.branch),
                    id, revision, path],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            let task = tx.query_row(
                "SELECT repo,title,coalesce(notes,''),coalesce(branch,''),coalesce(queue_id,id),file_scope
                 FROM backlog_items LEFT JOIN queue_links ON item_id=id WHERE id=?",
                [id],
                |r| {
                    let repo: String = r.get(0)?;
                    let title: String = r.get(1)?;
                    let notes: String = r.get(2)?;
                    let branch: String = r.get(3)?;
                    let mut prompt=refill_prompt(&r.get::<_, String>(4)?, &repo, &branch, &title, &notes);
                    let scope:Option<String>=r.get(5)?;
                    if let Some(scope)=scope {prompt.push_str(&format!("\nFile scope (only these paths): {scope}"));}
                    Ok((prompt,burn::light_task(&title),burn::portable(&title),read_only || burn::read_only(&title)))
                },
            )?;
            tx.execute("INSERT INTO refill_claims(item_id,run_id,claimed_at,owner_pid,owner_start,epoch,heartbeat_ms)
                VALUES (?,?,?,?,?,?,?)", params![id,run_id,stamp,owner.pid,owner.start_s.map(i64::try_from).transpose().map_err(|_|Error::Invalid)?,owner.epoch,now.timestamp_millis()])?;
            event(tx, id, &stamp, "auto_refill_claimed")?;
            Ok(Some(task))
        })?;
        distributed_claims::flush_deposits(deposits);
        let Some((prompt,light,portable,read_only)) = claim else {
            return Ok(denied.get().unwrap_or("conflict"));
        };
        let mut parent_id = None;
        let mut persisted = false;
        // Never hold SQLite's writer lock while running Git. Only the winner
        // of the revision-checked claim may create the planned checkout.
        let mut created = None;
        let deny = |reason: &'static str| {
            denied.set(Some(reason));
            ServiceError::Unavailable(reason)
        };
        // The peer and the subprocess runner both persist a launch mark before calling us.
        // Keep it on a lost vote. A proven refusal is settled atomically with claim release.
        #[derive(PartialEq)]
        enum Launch {
            Pending,
            Refused,
            Unknown,
            Committed,
        }
        let mut launch = Launch::Pending;
        let mut peer_rejected = false;
        let mut replicated = retained;
        let mut reserve = |phase: Phase| {
            // A failed dial or pre-write recheck is a proven non-launch.
            launch = Launch::Refused;
            if !svc.admission.allows_refill() {
                return Err(deny("draining"));
            }
            if phase == Phase::Reserve && stopped() {
                return Err(deny(crate::estop::BLOCKED));
            }
            if let Some(b) = failover {
                if phase == Phase::BeforeWrite {
                    b.check_refill_before_write(id, replicated).map_err(deny)?;
                } else if let Some(stamp) = replicated {
                    if !b.holds_reservation("backlog", id, stamp) {
                        return Err(deny(if b.can_dispatch() { "conflict" } else { "lease_fenced" }));
                    }
                } else {
                    // The existing lease wire format accepts nonnegative i64 stamps.
                    // Zero was shared by all old claims and is never reused as proof.
                    let stamp = (getrandom::u64().map_err(|_| deny("lease_fenced"))? >> 1).max(1) as i64;
                    match b.reserve_launch("backlog", id, stamp) {
                        Ok(Reservation::Replicated) => replicated = Some(stamp),
                        Ok(Reservation::Standalone) => {}
                        Err(error) => {
                            if error == ReservationError::Unknown {
                                launch = Launch::Unknown;
                            }
                            return Err(deny("lease_fenced"));
                        }
                    }
                }
            }
            if phase == Phase::BeforeWrite
                && estop.as_ref().is_none_or(crate::estop::DispatchCheck::blocked_before_write)
            {
                return Err(deny(crate::estop::BLOCKED));
            }
            if peer.is_none() || phase == Phase::BeforeWrite {
                // Classification, replication and dialing may outlast a heartbeat.
                check_meters().map_err(deny)?;
                if !svc.admission.allows_refill() {
                    return Err(deny("draining"));
                }
                launch = Launch::Committed;
            }
            Ok(())
        };
        let result = plan.as_ref().map(|p| p.create()).transpose()
            .map_err(|_| ServiceError::Unavailable("provision_failed"))
            .and_then(|info| {
                created = info;
                svc.create_thread(
                    NewThread {
                        id: None,
                        title: format!("Backlog {id}"),
                        provider: provider.into(),
                        model: model.into(),
                        project_id: None,
                    },
                    now,
                )
            })
            .and_then(|parent| {
                parent_id = Some(parent.id.clone());
                if !read_only {
                    svc.patch_thread(&parent.id, ThreadPatch {
                        permission_ceiling: Some(WRITE_MODE.as_str().into()),
                        ..Default::default()
                    })?;
                }
                if let Some(peer)=peer {
                    if !portable {return Err(ServiceError::Unavailable("not_portable"));}
                    let Some(b)=failover.filter(|b|b.can_dispatch()) else {return Err(deny("lease_fenced"));};
                    let settings=crate::toggles::ToggleStore::new(self.0.path().and_then(|p|Path::new(p).parent())
                        .ok_or(ServiceError::Unavailable("refill_store"))?).load()
                        .map_err(|_|ServiceError::Unavailable("refill_store"))?;
                    if !approve_prompt(&prompt,&settings) {return Err(ServiceError::Unavailable("refill_requires_approval"));}
                    let count=svc.refill_delegate_count(Some(id)).ok_or_else(||deny("occupancy_unavailable"))?;
                    admit(count,Some(&settings)).map_err(deny)?;
                    return peer.start(b,svc,serde_json::json!({
                        "id":run_id,"parent_thread_id":parent.id,"target_node":"auto","prompt":prompt,
                        "task_kind":light.ok_or(ServiceError::Unavailable("not_portable"))?,
                        "provider":provider,"model":model,"permission_mode":"read_only","effort":effort,
                    }),&mut reserve).map_err(|status| {
                        // A connected peer returns 503 only for a known pre-launch refusal.
                        // The transport reconciles ambiguous replies and maps unknowns to 502.
                        peer_rejected = matches!(status, 400..=499 | 503);
                        if let Some(reason) = denied.get() {
                            ServiceError::Unavailable(reason)
                        } else if status == 503 {
                            deny("peer_refill_unavailable")
                        } else {
                            ServiceError::Unavailable("peer_refill_unavailable")
                        }
                    });
                }
                svc.create_refill_delegate(
                    StartDelegateRequest {
                        id: Some(run_id.clone()),
                        parent_thread_id: parent.id,
                        provider: provider.into(),
                        model: model.into(),
                        prompt,
                        permission_mode: Some(if read_only { PermissionMode::ReadOnly } else { WRITE_MODE }),
                        worktree,
                        ..Default::default()
                    },
                    effort,
                    approve_prompt,
                    &mut |active, settings| {
                        if failover.is_some_and(|b| !b.can_dispatch()) {
                            return Err(deny("lease_fenced"));
                        }
                        // Inside create_delegate_checked, our own permit is already held.
                        let load = svc.refill_occupancy(active, true);
                        load.ok_or("occupancy_unavailable").and_then(|n| admit(n, Some(settings))).map_err(deny)
                    },
                    &mut || reserve(Phase::Reserve),
                    now,
                ).map(|_|()).map_err(|failure| {
                    persisted = failure.persisted;
                    failure.error
                })
            });
        if result.is_ok() {
            return Ok("launched");
        }
        if peer_rejected && launch == Launch::Committed {
            launch = Launch::Refused;
        }
        // A post-start store failure must never make a possibly running job retryable.
        // A failed atomic write can still leave a record (e.g. directory sync).
        // Only confirmed absence before persistence permits cleanup on Internal.
        let mut uncertain = launch == Launch::Unknown || match svc.get_delegate(&run_id) {
            Ok(run) => !run.state.is_terminal() || matches!(result, Err(ServiceError::Internal(_))),
            Err(ServiceError::NotFound(_)) => persisted,
            Err(_) => true,
        };
        // Policy holds are not failed attempts. Leave the item retryable after a rules edit.
        match result {
            Err(ServiceError::Runner(crate::runner::RunnerError::LaunchRefused(reason))) => {
                launch = Launch::Refused;
                denied.set(Some(reason));
            }
            Err(ServiceError::Unavailable("refill_requires_approval")) => denied.set(Some("conflict")),
            Err(ServiceError::RuntimeModeCeiling) => denied.set(Some(crate::managed::MODE_DENIED)),
            Err(ServiceError::Unavailable(crate::managed::UNAVAILABLE)) => denied.set(Some(crate::managed::UNAVAILABLE)),
            Err(ServiceError::Unavailable(crate::estop::BLOCKED)) => denied.set(Some(crate::estop::BLOCKED)),
            _ => {}
        }
        let denied = denied.get();
        let at_capacity = denied.is_some() || matches!(
            result,
            Err(ServiceError::Runner(crate::runner::RunnerError::AtCapacity { .. }))
        );
        let status = if matches!(result, Err(ServiceError::Unavailable("peer_refill_unavailable"))) {
            "peer_refill_unavailable"
        } else if matches!(result, Err(ServiceError::Unavailable("provision_failed"))) {
            "provision_failed"
        } else if at_capacity {
            denied.unwrap_or("stream_limit")
        } else if matches!(
            result,
            Err(ServiceError::RunnerUnconfigured | ServiceError::Unavailable(_))
        ) {
            "executor_unavailable"
        } else {
            "launch_failed"
        };
        let mut released = false;
        let outcome = self.write(|tx|{
            if launch == Launch::Refused && !uncertain {
                tx.execute(
                    "DELETE FROM refill_launching WHERE run_id IN (SELECT run_id FROM refill_claims
                     WHERE run_id=? AND owner_pid=? AND worker_pid IS NULL)",
                    params![run_id, std::process::id()],
                )?;
            }
            // A worker may already have consumed argv before PID registration
            // failed. Let reconciliation quarantine ambiguous launches.
            uncertain = uncertain || tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM refill_launching JOIN refill_claims USING(run_id)
                 WHERE run_id=? AND worker_pid IS NULL)", [&run_id], |r| r.get::<_,bool>(0)
            )?;
            let at=Utc::now().to_rfc3339();
            if !uncertain && tx.execute("DELETE FROM refill_claims WHERE run_id=?", [&run_id])? == 1 {
                released = tx.execute(
                    "UPDATE backlog_items SET status='todo',updated_at=?,worktree=?,branch=?
                     WHERE id=? AND status='in_progress' AND updated_at=?",
                    params![at,path,old_branch,id,stamp],
                )? == 1;
            }
            if released && launch != Launch::Committed && let Some(proof) = replicated {
                let detail = serde_json::to_string(&snapshot::item(tx, id)?).map_err(|_| Error::Unavailable)?;
                tx.execute(
                    "INSERT INTO backlog_events(item_id,at,event_kind,detail_json)
                     VALUES(?,?,'auto_refill_reserved',json_set(?,'$.refill_stamp',?))",
                    params![id,at,detail,proof],
                )?;
            }
            if uncertain || !at_capacity {
                event(tx,id,&at,if uncertain {"auto_refill_uncertain"}else{"auto_refill_failed"})?;
            }
            Ok(if uncertain { "launch_uncertain" } else { status })
        });
        if !uncertain && (!persisted || outcome.is_ok()) && let Some(pid) = parent_id {
            let _ = crate::http::delete_native(svc, &pid);
        }
        if released && outcome.is_ok()
            && let (Some(plan), Some(info)) = (plan, created)
            && plan.rollback(&info).is_err()
        {
            return Ok("cleanup_failed");
        }
        outcome
    }
}

/// How a peer run ended, as far as this host can tell.
#[derive(Clone, Copy, Debug)]
pub(crate) enum PeerEnd {
    State(DelegateState),
    /// The peer stopped answering, or its report could not be saved.
    Lost,
}

impl PeerEnd {
    /// The item status and event. They match what reconciliation records for a local run,
    /// except that a failed peer run is never started again.
    fn record(self) -> (&'static str, &'static str) {
        match self {
            Self::State(DelegateState::Completed | DelegateState::NoChange) => ("in_review", "auto_refill_completed"),
            Self::State(DelegateState::Cancelled) => ("blocked", "auto_refill_cancelled"),
            // A peer does not say which run took over a handed-over one, so a person has to look.
            Self::State(DelegateState::Blocked | DelegateState::Continued) => ("blocked", "auto_refill_blocked"),
            _ => ("blocked", "auto_refill_uncertain"),
        }
    }
}

impl Ledger {
    pub(crate) fn peer_progress(&mut self,run:&str,finished:Option<PeerEnd>)->Result<bool> {
        let mut deposits = Vec::new();
        let done = self.write(|tx|{
            let Some((item,stamp))=tx.query_row("SELECT item_id,claimed_at FROM refill_claims JOIN refill_launching USING(run_id)
                WHERE run_id=? AND owner_pid=? AND worker_pid IS NULL",params![run,std::process::id()],
                |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()? else{return Ok(true)};
            let now = distributed_claims::local_tick(tx, Utc::now(), &mut deposits)?;
            let Some((status,kind))=finished.map(PeerEnd::record) else {
                tx.execute("UPDATE refill_claims SET heartbeat_ms=? WHERE run_id=?",params![now.timestamp_millis(),run])?;
                return Ok(false)
            };
            let at=now.to_rfc3339();
            if tx.execute("UPDATE backlog_items SET status=?,updated_at=? WHERE id=? AND status='in_progress'
                AND updated_at=? AND terminal_receipt_json IS NULL",
                params![status,at,item,stamp])?==1 {
                event(tx,&item,&at,kind)?;
            }
            tx.execute("DELETE FROM refill_claims WHERE run_id=?",[run])?;
            Ok(true)
        })?;
        distributed_claims::flush_deposits(deposits);
        Ok(done)
    }
}
