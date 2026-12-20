use super::*;
use crate::threads::{
    ThreadKey,
    profile::{ThreadProfile, effective_policy},
};
use chrono::{DateTime, Utc};
use fw_contract::thread_lifecycle::{ThreadLifecycleDecision, ThreadLifecycleObservation};

pub(crate) enum Pending {
    Clear(PendingClear),
    Projection {
        id: String,
        revision: u64,
        global: Box<ContextPolicy>,
        tail: Option<String>,
        compact: bool,
        at: DateTime<Utc>,
    },
}

impl Pending {
    pub(crate) fn commit(self, store: &ThreadStore) -> Result<(), Response> {
        match self {
            Self::Clear(plan) => store
                .commit_auto_clear(plan)
                .map(|_| ())
                .map_err(|_| error(409, "handoff_commit_failed")),
            Self::Projection {
                id,
                revision,
                global,
                tail,
                compact,
                at,
            } => store
                .commit_projection(&id, revision, &global, tail.as_deref(), compact, at)
                .map_err(|_| error(409, "lifecycle_commit_failed")),
        }
    }
}

pub(super) fn load(
    store: &ThreadStore,
    thread: &ThreadRecord,
    global: &ContextPolicy,
) -> Result<(ThreadProfile, ContextPolicy), Response> {
    let key = ThreadKey::parse(&thread.id).map_err(|_| error(400, "invalid_id"))?;
    let profile = store
        .thread_profile(&key)
        .map_err(|_| error(409, "profile_unavailable"))?;
    let policy = effective_policy(global, Some(&profile)).effective_policy;
    policy
        .validate_persisted()
        .map_err(|_| error(409, "invalid_effective_policy"))?;
    Ok((profile, policy))
}

pub(super) struct Decision {
    pub action: ContextAction,
    pub trigger: u64,
    pub rearm: bool,
    pub hard: u64,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn decide(
    input: &PromptBody,
    policy: &ContextPolicy,
    profile: &ThreadProfile,
    used: u64,
    capacity: u64,
    idle: u32,
    prefix_tokens: u64,
    mid_tool_chain: bool,
    bookmark_available: bool,
) -> Result<Decision, Response> {
    let runtime = &profile.runtime;
    let window = policy.effective_window_tokens(capacity).unwrap_or(capacity);
    if verifier::supported(&input.model, window) {
        let mut x = ThreadLifecycleObservation::new(
            input.target.clone(),
            input.model.clone(),
            capacity,
            used,
        );
        x.prefix_tokens = prefix_tokens;
        x.mid_tool_chain = mid_tool_chain;
        x.bookmark_unavailable = !bookmark_available;
        x.task_handoff_complete = input.task_handoff_complete;
        if let Some(task) = input.task {
            x.task_profile = serde_json::json!(task).as_str().unwrap().into();
        }
        if let Some(tokens) = policy.compaction_max_output_tokens {
            x.summary_tokens = tokens.into()
        }
        let result = verifier::evaluate_at_idle(&x, policy, runtime, Some(idle))
            .map_err(|code| error(400, code))?;
        if result
            .reason_codes
            .iter()
            .any(|s| matches!(s.as_str(), "blocked_at_ceiling" | "over_window"))
        {
            return Err(error(409, "context_ceiling_blocked"));
        }
        let action = match result.decision {
            ThreadLifecycleDecision::ClearBookmarkRestore => ContextAction::ClearWithHandoff,
            ThreadLifecycleDecision::Compact => ContextAction::Compact,
            ThreadLifecycleDecision::Defer => ContextAction::None,
        };
        return Ok(Decision {
            action,
            trigger: result.ideal_trigger_tokens,
            hard: result.hard_clear_tokens,
            rearm: result.next_armed && !runtime.hysteresis_armed,
        });
    }

    // Local models and small windows have no reviewed price or reserve profile.
    // Preserve their token/percentage and idle rules without inventing prices.
    if mid_tool_chain {
        return Ok(Decision {
            action: ContextAction::None,
            trigger: 0,
            hard: window,
            rearm: false,
        });
    }
    let mut fallback = policy.clone();
    fallback.auto_clear_enabled &= policy.auto_bookmark_enabled
        && policy.auto_restore_enabled
        && !matches!(policy.auto_clear_trigger, AutoClearTrigger::ManualOnly);
    let mut latch = CompactionHysteresis::from_runtime(runtime.hysteresis_armed);
    let action = evaluate_context_action_for_tokens(
        &fallback,
        used,
        capacity,
        idle,
        input.task_handoff_complete,
        &mut latch,
    );
    let trigger = policy.auto_compact_threshold_tokens.unwrap_or_else(|| {
        (u128::from(window) * u128::from(policy.auto_compact_threshold_pct)).div_ceil(100) as u64
    });
    Ok(Decision {
        action,
        trigger,
        hard: policy.auto_clear_threshold_tokens.unwrap_or(window),
        rearm: latch.is_armed() && !runtime.hysteresis_armed,
    })
}
