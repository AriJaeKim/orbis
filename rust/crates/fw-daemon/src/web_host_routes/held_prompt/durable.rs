//! Arm held prompts, keep them across restarts, and gate outage replays.

use super::*;
use crate::provider_outage::{Claim, Outage, Owner, ProviderOutages, route_key};
use crate::provider_outage_budget::{Admission, OUTAGE_WINDOW_MS};
use crate::usage_limit_recovery::{
    LimitRecoveryCandidate, LimitRecoveryCommand, LimitRecoveryState, MAX_OVERDUE_ARM_MS,
    PROVIDER_OUTAGE_ERROR_CLASS, USAGE_LIMIT_ERROR_CLASS, limit_recovery_command,
};

/// Wait before another try when the saved copy could not be claimed.
const CLAIM_RETRY_MS: i64 = 30_000;

/// The failed turn a held prompt continues.
pub(in crate::web_host_routes) struct FailedTurn<'a> {
    pub(in crate::web_host_routes) class: &'static str,
    pub(in crate::web_host_routes) thread_id: &'a str,
    pub(in crate::web_host_routes) message_id: String,
    pub(in crate::web_host_routes) failed_ms: i64,
    pub(in crate::web_host_routes) due_ms: i64,
    pub(in crate::web_host_routes) outage_scope: Option<String>,
}

/// Held prompt on disk. Unknown fields and values are refused, so a damaged row can never
/// resume with more access than the interrupted turn had.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedPrompt {
    class: String,
    message_id: String,
    failed_ms: i64,
    due_ms: i64,
    outage_scope: Option<String>,
    provider: String,
    model: String,
    project: Option<String>,
    effort: Option<String>,
    delegate_mode: Option<String>,
    max_agents: Option<String>,
    agy_mode: String,
    access: PermissionMode,
    permission_mode: Option<String>,
}

fn candidate(
    class: &str, thread_id: &str, message_id: String, failed_ms: i64, due_ms: i64,
) -> Option<LimitRecoveryCandidate> {
    let mut candidate = LimitRecoveryCandidate {
        id: thread_id.to_owned(),
        status: "failed".into(),
        last_error_class: Some(class.to_owned()),
        usage_limit_reset_at_ms: Some(due_ms),
        latest_run_id: Some(message_id),
        latest_run_completed_at_ms: Some(failed_ms),
        updated_at_ms: failed_ms,
        archived: false,
        settled_override: None,
        has_pending_runtime_request: false,
        limit_recovery: None,
        snoozed_until_ms: None,
    };
    let Some(LimitRecoveryCommand::Arm { limit_recovery, .. }) =
        limit_recovery_command(&candidate, true, failed_ms, false)
    else {
        return None;
    };
    candidate.limit_recovery = Some(LimitRecoveryState {
        run_id: limit_recovery.run_id,
        reset_at_ms: limit_recovery.reset_at_ms,
        auto_resume: limit_recovery.auto_resume,
        snooze: limit_recovery.snooze,
        request_id: None,
    });
    Some(candidate)
}

impl HeldPrompt {
    pub(in crate::web_host_routes) fn arm(
        turn: FailedTurn<'_>,
        resolved: ResolvedPromptRequest,
        options: &PromptOptions,
    ) -> Option<Self> {
        Some(Self {
            candidate: candidate(
                turn.class, turn.thread_id, turn.message_id, turn.failed_ms, turn.due_ms,
            )?,
            provider: resolved.provider,
            model: resolved.model?,
            project: resolved.project,
            effort: resolved.effort,
            delegate_mode: options.delegate_mode,
            max_agents: options.max_agents.clone(),
            agy_mode: resolved.agy_mode,
            permission_mode: resolved.permission_mode,
            outage_scope: turn.outage_scope,
            in_flight_gen: None,
        })
    }

    pub(super) fn route(&self) -> String {
        route_key(&self.provider, &self.model)
    }

    fn postpone(&mut self, due_ms: i64) {
        self.in_flight_gen = None;
        self.candidate.usage_limit_reset_at_ms = Some(due_ms);
        if let Some(recovery) = &mut self.candidate.limit_recovery {
            recovery.reset_at_ms = due_ms;
        }
    }

    fn payload(&self) -> Option<(SavedPrompt, String)> {
        let saved = SavedPrompt {
            class: self.candidate.last_error_class.clone()?,
            message_id: self.candidate.latest_run_id.clone()?,
            failed_ms: self.candidate.updated_at_ms,
            due_ms: self.candidate.usage_limit_reset_at_ms?,
            outage_scope: self.outage_scope.clone(),
            provider: self.provider.clone(),
            model: self.model.clone(),
            project: self.project.clone(),
            effort: self.effort.clone(),
            delegate_mode: self.delegate_mode.map(str::to_owned),
            max_agents: self.max_agents.clone(),
            agy_mode: self.agy_mode.mode.as_str().to_owned(),
            access: self.agy_mode.access,
            permission_mode: self.permission_mode.map(|mode| mode.as_str().to_owned()),
        };
        let text = serde_json::to_string(&saved).ok()?;
        Some((saved, text))
    }

    fn from_payload(thread_id: &str, payload: &str) -> Option<Self> {
        let saved: SavedPrompt = serde_json::from_str(payload).ok()?;
        let outage = saved.class == PROVIDER_OUTAGE_ERROR_CLASS;
        if !(outage || saved.class == USAGE_LIMIT_ERROR_CLASS)
            || outage != saved.outage_scope.is_some()
        {
            return None;
        }
        let mode = crate::runner::AgyMode::resolve(Some(&saved.agy_mode), false, None);
        if mode.as_str() != saved.agy_mode {
            return None;
        }
        let permission_mode =
            saved.permission_mode.as_deref().map(ClaudePermissionMode::parse).transpose().ok()?;
        Some(Self {
            candidate: candidate(
                &saved.class, thread_id, saved.message_id, saved.failed_ms, saved.due_ms,
            )?,
            provider: saved.provider,
            model: saved.model,
            project: saved.project,
            effort: saved.effort,
            delegate_mode: prompt_inputs::parse_delegate_mode(saved.delegate_mode.as_deref()).ok()?,
            max_agents: saved.max_agents,
            agy_mode: HeadlessMode { mode, access: saved.access },
            permission_mode,
            outage_scope: saved.outage_scope,
            in_flight_gen: None,
        })
    }
}

impl WebHostConfig {
    /// Keep held prompts on disk and replay provider outages. Only the daemon that runs the
    /// recovery sweep may call this, because it takes over every prompt saved in `dir`.
    pub(crate) fn with_outage_recovery(mut self, dir: &Path) -> Self {
        let now_ms = Utc::now().timestamp_millis();
        let (outages, saved) = ProviderOutages::open(dir, now_ms);
        if let Some(mut held) = self.held_prompts.as_ref().and_then(|held| held.lock().ok()) {
            for (id, payload) in saved {
                let prompt = HeldPrompt::from_payload(&id, &payload).filter(|prompt| {
                    prompt.candidate.usage_limit_reset_at_ms
                        .is_some_and(|due| now_ms.saturating_sub(due) <= MAX_OVERDUE_ARM_MS)
                });
                match prompt {
                    Some(prompt) if held.len() < MAX_HELD_PROMPTS => {
                        held.insert(id, prompt);
                    }
                    _ => {
                        eprintln!("warning: held prompt of thread {id} is invalid or too old; dropped");
                        outages.claim_held(&id);
                        // Nothing can replay the turn now, so its budget must not look pending.
                        outages.clear_owner(Owner::Thread(&id));
                    }
                }
            }
        }
        self.outages = Some(Arc::new(outages));
        self
    }

    pub(in crate::web_host_routes) fn save_held_prompt(&self, prompt: &HeldPrompt) {
        if let Some(outages) = &self.outages
            && let Some((saved, payload)) = prompt.payload()
        {
            outages.save_held(&prompt.candidate.id, &saved.class, &payload, saved.due_ms);
        }
    }

    /// Decide whether a due prompt may start now. The caller holds its thread's prompt lock.
    pub(in crate::web_host_routes) fn claim_due_prompt(
        &self, prompt: &HeldPrompt, now_ms: i64,
    ) -> bool {
        let Some(outages) = &self.outages else { return true };
        let id = prompt.candidate.id.as_str();
        let release = || {
            if let Some(generation) = prompt.in_flight_gen {
                self.release_in_flight_held_prompt(id, generation);
            }
        };
        let postpone = |due_ms| {
            if let Some(Ok(mut held)) = self.held_prompts.as_ref().map(|held| held.lock())
                && let Some(current) =
                    held.get_mut(id).filter(|held| held.in_flight_gen == prompt.in_flight_gen)
            {
                current.postpone(due_ms);
            }
        };
        if let Some(scope) = &prompt.outage_scope {
            match outages.admit(&prompt.route(), scope, now_ms) {
                Admission::Allow => {}
                Admission::Wait(due_ms) => {
                    postpone(due_ms);
                    return false;
                }
                Admission::Parked => {
                    outages.claim_held(id);
                    release();
                    return false;
                }
            }
        }
        let claim = outages.claim_held(id);
        if claim == Claim::Taken {
            return true;
        }
        if prompt.outage_scope.is_some() {
            outages.release_probe(&prompt.route());
        }
        if claim == Claim::Gone {
            release();
        } else {
            postpone(now_ms.saturating_add(CLAIM_RETRY_MS));
        }
        false
    }

    /// A new user turn replaces whatever was waiting for this thread.
    pub(in crate::web_host_routes) fn drop_held_prompt(&self, id: &str) {
        if let Some(Ok(mut held)) = self.held_prompts.as_ref().map(|held| held.lock()) {
            held.remove(id);
        }
        if let Some(outages) = &self.outages {
            outages.claim_held(id);
            outages.clear_owner(Owner::Thread(id));
        }
    }

    /// Charge a replay for a failed turn and hold it. Returns when it may start.
    pub(in crate::web_host_routes) fn hold_outage(
        &self,
        turn: FailedTurn<'_>,
        retry_after_ms: Option<i64>,
        resolved: ResolvedPromptRequest,
        options: &PromptOptions,
    ) -> Result<Option<i64>, &'static str> {
        let (Some(outages), Some(model)) = (&self.outages, &resolved.model) else {
            return Ok(None);
        };
        let scope_id = turn.outage_scope.clone()
            .unwrap_or_else(|| format!("thread:{}:{}", turn.thread_id, turn.message_id));
        let owner = Owner::Thread(turn.thread_id);
        let route = route_key(&resolved.provider, model);
        let failed_ms = turn.failed_ms;
        let outage = Outage {
            scope_id: &scope_id, owner, route: &route, retry_after_ms,
            max_wait_ms: OUTAGE_WINDOW_MS,
        };
        let Some(due_ms) = outages.failed(outage, failed_ms) else { return Ok(None) };
        let turn = FailedTurn { due_ms, outage_scope: Some(scope_id.clone()), ..turn };
        let held = HeldPrompt::arm(turn, resolved, options)
            .map_or(Err("held_prompt_invalid"), |prompt| self.restore_held_prompt(prompt));
        if held.is_err() {
            outages.park(&scope_id, failed_ms);
        }
        held.map(|()| Some(due_ms))
    }
}

#[cfg(test)]
mod tests;
