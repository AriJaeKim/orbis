//! Carry out a reviewed plan.
//!
//! The first write closes peer admission and the last one opens it again, so any failure or
//! crash in between leaves this computer sharing nothing. Every step merges into the current
//! settings and can run twice, so a retry with the same request finishes the work.

use super::{
    Context, desired,
    facts::{Facts, digest},
    plan::{self, Reviewed},
    policy::{self, Journal, MAX_RECEIPTS, Policy, Stage, Stored, StoredReceipt},
};
use crate::toggles::{FleetCapability, ToggleError};
use fw_contract::onboarding::{
    ONBOARDING_SCHEMA_VERSION, OnboardingApply, OnboardingApplyStatus, OnboardingNotice,
    OnboardingProjectAction, OnboardingReceipt, OnboardingState,
};
use fw_http_proto::{Response, error, json_response};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Mutex, time::Duration};

static APPLY: Mutex<()> = Mutex::new(());

/// A refusal with the step it happened in. The body never holds a path or a raw remote.
fn refuse(response: Response, stage: &str, blockers: &[OnboardingNotice]) -> Response {
    let mut body: Value = serde_json::from_slice(&response.body).unwrap_or_default();
    body["stage"] = json!(stage);
    // A refusal from revalidation already carries the specific blocker codes.
    if body["blockers"].is_null() || !blockers.is_empty() {
        body["blockers"] = json!(blockers);
    }
    json_response(response.status, &body)
}

fn blocked(plan: &fw_contract::onboarding::OnboardingPlan, stage: &str) -> Option<Response> {
    let first = plan.blockers.first()?;
    let status = match first.code.as_str() {
        "managed_provider_denied" => 403,
        "peer_links_unavailable" => 503,
        _ => 422,
    };
    // Error codes are static, so the specific one travels in `blockers`.
    let code = if status == 403 { "managed_provider_denied" } else { "onboarding_blocked" };
    Some(refuse(error(status, code), stage, &plan.blockers))
}

pub(super) fn apply(ctx: &Context<'_>, request: OnboardingApply) -> Result<Response, Response> {
    let key = request.client_request_id;
    if key.is_empty() || key.len() > 128 || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(error(400, "invalid_client_request_id"));
    }
    let plan_hash = request.plan_hash;
    if plan_hash.len() != 64
        || !plan_hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(error(400, "invalid_plan_hash"));
    }
    let desired = desired::normalize(request.desired).map_err(|code| error(400, code))?;
    let body_hash = digest(&json!([desired, plan_hash]));

    let _process = APPLY.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _disk = fw_core::storage::lock_sidecar(
        &ctx.dir.join("onboarding.lock"),
        Duration::from_secs(2),
        Duration::from_millis(10),
    )
    .map_err(|_| error(503, "onboarding_busy"))?;

    let stored = Stored::load(ctx.dir);
    let current = stored.policy();
    if let Some(done) = current.and_then(|p| p.receipts.iter().find(|r| r.key == key)) {
        if done.body_hash != body_hash {
            return Err(error(409, "onboarding_key_conflict"));
        }
        let mut receipt = done.receipt.clone();
        receipt.state = stored.state();
        receipt.drift = drift(ctx, receipt.policy_revision)?;
        return Ok(json_response(200, &json!(receipt)));
    }
    let resume = current.and_then(|p| p.pending.as_ref()).filter(|j| j.key == key);
    if resume.is_some_and(|j| j.body_hash != body_hash) {
        return Err(error(409, "onboarding_key_conflict"));
    }

    let reviewed = plan::build(ctx, &desired)?;
    match resume {
        // This request's own finished steps changed the hash. What it approved must still hold.
        Some(j) if j.projects == reviewed.projects && j.senders == reviewed.senders => {}
        Some(j) => {
            return Err(refuse(
                error(409, "onboarding_changed_during_apply"),
                j.stage.as_str(),
                &reviewed.plan.blockers,
            ));
        }
        None if reviewed.plan.plan_hash == plan_hash => {}
        None => return Err(refuse(error(409, "onboarding_plan_changed"), "review", &[])),
    }
    let stage = resume.map_or("review", |j| j.stage.as_str());
    if let Some(refusal) = blocked(&reviewed.plan, stage) {
        return Err(refusal);
    }
    let mut policy = reviewed.stored.policy().cloned().unwrap_or_else(Policy::new);
    if reviewed.plan.unchanged {
        let receipt = receipt(
            &reviewed,
            &plan_hash,
            OnboardingApplyStatus::Unchanged,
            policy.revision,
        );
        record_receipt(&mut policy, key, body_hash, &receipt);
        policy::save(ctx.dir, &policy).map_err(|_| error(503, "onboarding_policy_unavailable"))?;
        return Ok(json_response(200, &json!(receipt)));
    }
    let mut run = Run { ctx, policy };
    let receipt = run.finish(reviewed, key, body_hash, &plan_hash)?;
    Ok(json_response(200, &json!(receipt)))
}

fn record_receipt(policy: &mut Policy, key: String, body_hash: String, receipt: &OnboardingReceipt) {
    policy.receipts.push(StoredReceipt { key, body_hash, receipt: receipt.clone() });
    let excess = policy.receipts.len().saturating_sub(MAX_RECEIPTS);
    policy.receipts.drain(..excess);
}

fn receipt(
    reviewed: &Reviewed,
    plan_hash: &str,
    status: OnboardingApplyStatus,
    policy_revision: u64,
) -> OnboardingReceipt {
    OnboardingReceipt {
        schema_version: ONBOARDING_SCHEMA_VERSION,
        host: crate::host::name().into(),
        status,
        plan_hash: plan_hash.into(),
        policy_revision,
        role: reviewed.plan.desired.role,
        state: OnboardingState::Active,
        projects: reviewed.plan.projects.clone(),
        drift: Vec::new(),
        sender_verification_pending: reviewed.plan.desired.incoming.allow,
    }
}

struct Run<'a, 'c> {
    ctx: &'a Context<'c>,
    policy: Policy,
}

impl Run<'_, '_> {
    fn save(&self) -> Result<(), Response> {
        policy::save(self.ctx.dir, &self.policy)
            .map_err(|_| error(503, "onboarding_policy_unavailable"))
    }

    /// Record the step about to run, then run it.
    fn step(
        &mut self,
        stage: Stage,
        work: impl FnOnce(&Context<'_>) -> Result<(), Response>,
    ) -> Result<(), Response> {
        if let Some(journal) = &mut self.policy.pending {
            journal.stage = stage;
        }
        self.save()
            .and_then(|()| failpoint(stage))
            .and_then(|()| work(self.ctx))
            .map_err(|response| refuse(response, stage.as_str(), &[]))
    }

    fn finish(
        &mut self,
        reviewed: Reviewed,
        key: String,
        body_hash: String,
        plan_hash: &str,
    ) -> Result<OnboardingReceipt, Response> {
        // From here peers get nothing. What onboarding is about to add is recorded first,
        // so a later apply can still take it out again.
        let union = |old: &[String], new: &[String]| -> Vec<String> {
            old.iter().chain(new).cloned().collect::<BTreeSet<_>>().into_iter().collect()
        };
        self.policy.managed_tags = union(&self.policy.managed_tags, &reviewed.tags.managed);
        self.policy.managed_shared = union(&self.policy.managed_shared, &reviewed.shared.managed);
        self.policy.pending = Some(Journal {
            key: key.clone(),
            body_hash: body_hash.clone(),
            plan_hash: plan_hash.into(),
            stage: Stage::Projects,
            projects: reviewed.projects.clone(),
            senders: reviewed.senders.clone(),
        });
        self.step(Stage::Projects, |ctx| register_projects(ctx, &reviewed))?;
        self.step(Stage::Capabilities, |ctx| {
            ctx.balancer.merge_capabilities(&reviewed.tags.add, &reviewed.tags.remove)
        })?;
        self.step(Stage::SharedProjects, |ctx| {
            ctx.toggles
                .merge_shared_projects(
                    &reviewed.shared.add,
                    &reviewed.shared.remove,
                    ctx.now.timestamp_millis(),
                )
                .map(drop)
                .map_err(|e| match e {
                    ToggleError::ManagedSettingLocked => error(403, "managed_setting_locked"),
                    ToggleError::InvalidInput(code) => error(422, code),
                    _ => error(503, "settings_unavailable"),
                })
        })?;
        let mut settled = None;
        self.step(Stage::Revalidate, |ctx| {
            let now = plan::build(ctx, &reviewed.plan.desired)?;
            if let Some(refusal) = blocked(&now.plan, Stage::Revalidate.as_str()) {
                return Err(refusal);
            }
            let merged = |m: &plan::Merge| m.add.is_empty() && m.remove.is_empty();
            if now.projects != reviewed.projects
                || now.senders != reviewed.senders
                || !merged(&now.tags)
                || !merged(&now.shared)
            {
                return Err(error(409, "onboarding_changed_during_apply"));
            }
            settled = Some((now.tags.managed, now.shared.managed));
            Ok(())
        })?;
        self.step(Stage::Activate, |_| Ok(()))?;

        let mut done = self.policy.clone();
        done.revision = done.revision.checked_add(1).ok_or_else(|| {
            refuse(error(503, "onboarding_policy_unavailable"), Stage::Activate.as_str(), &[])
        })?;
        let desired = &reviewed.plan.desired;
        done.role = desired.role;
        done.runners.clone_from(&desired.runners);
        done.incoming = desired.incoming.clone();
        done.projects.clone_from(&reviewed.projects);
        done.senders.clone_from(&reviewed.senders);
        if let Some((tags, shared)) = settled {
            done.managed_tags = tags;
            done.managed_shared = shared;
        }
        done.pending = None;
        let receipt =
            receipt(&reviewed, plan_hash, OnboardingApplyStatus::Applied, done.revision);
        record_receipt(&mut done, key, body_hash, &receipt);
        policy::save(self.ctx.dir, &done).map_err(|_| {
            refuse(error(503, "onboarding_policy_unavailable"), Stage::Activate.as_str(), &[])
        })?;
        self.policy = done;
        Ok(receipt)
    }
}

fn register_projects(ctx: &Context<'_>, reviewed: &Reviewed) -> Result<(), Response> {
    for project in &reviewed.plan.projects {
        let reply = match project.action {
            OnboardingProjectAction::Reuse => continue,
            OnboardingProjectAction::Create => {
                let name = reviewed
                    .plan
                    .desired
                    .projects
                    .iter()
                    .find(|p| p.root == project.root)
                    .map_or(project.id.as_str(), |p| p.name.as_str());
                (ctx.register)(
                    None,
                    &json!({"id": project.id, "name": name, "workspace": project.root, "repoTag": project.repo}),
                )
            }
            OnboardingProjectAction::Tag => {
                let rows = crate::http::projects::read_projects(&ctx.dir.join("projects.json"))?;
                let row = rows
                    .iter()
                    .find(|row| row["id"] == project.id.as_str())
                    .ok_or_else(|| error(409, "project_changed"))?;
                (ctx.register)(
                    Some(&project.id),
                    &json!({"expectedRevision": row["revision"], "repoTag": project.repo}),
                )
            }
        };
        if !(200..300).contains(&reply.status) {
            return Err(reply);
        }
    }
    Ok(())
}

/// What no longer matches the committed policy.
fn drift(ctx: &Context<'_>, revision: u64) -> Result<Vec<OnboardingNotice>, Response> {
    let facts = Facts::read(ctx)?;
    let mut drift = Vec::new();
    let mut add = |code: &str, subject: Option<&str>| {
        drift.push(OnboardingNotice { code: code.into(), subject: subject.map(str::to_owned) });
    };
    let Some(policy) = facts.stored.policy() else {
        add("onboarding_policy_unavailable", None);
        return Ok(drift);
    };
    if policy.pending.is_some() {
        add("onboarding_incomplete", None);
    }
    if policy.revision != revision {
        add("policy_superseded", None);
        return Ok(drift);
    }
    let incoming = &policy.incoming;
    for project in &policy.projects {
        match facts.rows.iter().find(|row| row["id"] == project.id.as_str()) {
            None => add("project_missing", Some(&project.root)),
            Some(row) => {
                if let Err(code) = policy::project_current(project, row, ctx.roots) {
                    add(code, Some(&project.root));
                }
            }
        }
        if incoming.allow
            && incoming.roots.contains(&project.root)
            && !facts.sharing.shared_project_ids.contains(&project.id)
        {
            add("project_not_shared", Some(&project.root));
        }
    }
    if incoming.allow {
        for provider in &incoming.providers {
            if !facts.tags.contains(&format!("provider:{provider}")) {
                add("capability_missing", Some(provider));
            }
        }
    }
    for sender in &policy.senders {
        let name = sender.node_id.as_str();
        if policy::pinned_at(ctx.dir, name) != Some(sender.pinned_at_secs) {
            add("sender_identity_changed", Some(name));
        }
        match facts.links.as_ref().and_then(|links| links.get(name)) {
            None => add("sender_not_linked", Some(name)),
            Some(link)
                if !facts.sharing.effective(&[name, &link.ip], FleetCapability::Services) =>
            {
                add("service_sharing_disabled", Some(name));
            }
            Some(_) => {}
        }
    }
    Ok(drift)
}

#[cfg(not(test))]
fn failpoint(_: Stage) -> Result<(), Response> {
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Stop before this step's work, as a crash would.
    pub(crate) static FAIL_AT: std::cell::Cell<Option<Stage>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn failpoint(stage: Stage) -> Result<(), Response> {
    if FAIL_AT.get() == Some(stage) { Err(error(503, "injected_failure")) } else { Ok(()) }
}
