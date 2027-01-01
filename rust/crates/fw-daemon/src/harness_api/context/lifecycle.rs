use super::*;
use crate::threads::{
    ThreadKey,
    profile::{ThreadProfile, effective_policy},
};
use chrono::{DateTime, Utc};
use fw_contract::thread_lifecycle::{ThreadLifecycleDecision, ThreadLifecycleObservation};

pub(crate) struct NativePlan {
    store: Arc<Mutex<ThreadStore>>,
    id: String,
    created_at: String,
    boundary: Option<String>,
    pending: Option<Pending>,
}

/// Holds the per-thread native restore reservation across transport until
/// confirmation persists the receipt or drop releases it on failure/cancellation.
pub(crate) struct NativeRestoreGuard {
    store: Arc<Mutex<ThreadStore>>,
    id: String,
    sha: Option<String>,
    _reservation: Option<crate::storage::FileLock>,
    _prompt: crate::storage::FileLock,
}

impl NativeRestoreGuard {
    pub(crate) fn confirm(self) {
        if let Some(sha) = &self.sha {
            crate::http::confirm_restore(&self.store, &self.id, sha, Utc::now());
        }
        // `_reservation` drops after confirmation persists `last_restore_sha`.
    }
}

impl NativePlan {
    pub(crate) fn new(store: Arc<Mutex<ThreadStore>>, thread: &ThreadRecord, pending: Option<Pending>) -> Self {
        Self {
            store,
            id: thread.id.clone(),
            created_at: thread.created_at.clone(),
            boundary: thread.clear_events.last().map(|e| e.handoff_message_id.clone()),
            pending,
        }
    }

    /// Validate and commit lifecycle changes before I/O, without holding the store
    /// lock across transport. A pending restore reserves the thread until confirmation
    /// or drop so concurrent requests cannot deliver the same digest twice.
    pub(crate) fn begin(self) -> Result<NativeRestoreGuard, Response> {
        let Self { store, id, created_at, boundary, mut pending } = self;
        let needs_reservation = pending.as_ref().is_some_and(Pending::needs_restore_reservation);
        let receipt = pending.as_mut().and_then(Pending::defer_receipt);
        let (reservation, prompt, cleared) = {
            let guard = store.lock().map_err(|_| error(500, "threads_unavailable"))?;
            let reservation = if needs_reservation {
                match guard.try_lock_thread_restore(&id) {
                    Ok(Some(lock)) => Some(lock),
                    Ok(None) => return Err(error(409, "restore_already_in_flight")),
                    Err(_) => return Err(error(500, "threads_unavailable")),
                }
            } else {
                None
            };
            // Even an ordinary turn must exclude a manual reset during transport.
            let prompt = guard.try_lock_thread_prompt(&id)
                .map_err(|_| error(500, "threads_unavailable"))?
                .ok_or_else(|| error(409, "thread_busy"))?;
            let cleared = if let Some(plan) = pending {
                // Both pending actions already validate the original transcript at commit.
                plan.commit_with_user(&guard, None)?
            } else {
                let current = guard.get_thread(&id).map_err(|_| error(409, "thread_changed"))?;
                if current.archived || current.created_at != created_at
                    || current.clear_events.last().map(|e| &e.handoff_message_id) != boundary.as_ref()
                {
                    return Err(error(409, "thread_changed"));
                }
                None
            };
            (reservation, prompt, cleared)
        };
        Ok(NativeRestoreGuard {
            store,
            id,
            sha: receipt.or(cleared).map(|(sha, _)| sha),
            _reservation: reservation,
            _prompt: prompt,
        })
    }
}

pub(crate) enum Pending {
    Clear(Box<PendingClear>),
    Projection {
        id: String,
        revision: u64,
        global: Box<ContextPolicy>,
        tail: Option<String>,
        // Bookmark digest and target window in tokens for the pre-write check.
        restore_receipt: Option<(String, u64)>,
        defer_restore: bool,
        rearm: bool,
        compact: Option<crate::threads::profile::Projection>,
        snapshot_alert: Option<String>,
        compact_snapshot: Option<Box<crate::threads::profile::CompactSnapshotRequest>>,
        at: DateTime<Utc>,
    },
}

impl Pending {
    /// Whether this lifecycle plan delivers a bookmark restore that must reserve
    /// the per-thread restore lock until confirmation or failure/drop.
    pub(crate) fn needs_restore_reservation(&self) -> bool {
        matches!(
            self,
            Self::Clear(_)
                | Self::Projection {
                    restore_receipt: Some(_),
                    ..
                }
        )
    }

    /// A clear produces its digest during commit. A projection already has it.
    pub(crate) fn defer_receipt(&mut self) -> Option<(String, u64)> {
        match self {
            Self::Clear(plan) => {
                plan.defer_restore = true;
                None
            }
            Self::Projection {
                restore_receipt,
                defer_restore,
                ..
            } => {
                *defer_restore = true;
                restore_receipt.clone()
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn commit(self, store: &ThreadStore) -> Result<(), Response> {
        self.commit_with_user(store, None).map(|_| ())
    }

    pub(crate) fn commit_with_user(
        self,
        store: &ThreadStore,
        user: Option<crate::threads::ThreadMessage>,
    ) -> Result<Option<(String, u64)>, Response> {
        match self {
            Self::Clear(mut plan) => {
                plan.user_turn = user;
                let window = plan.defer_restore.then_some(plan.window_tokens);
                store
                    .commit_auto_clear(*plan)
                    .map(|bundle| window.map(|limit| (bundle.content_sha256, limit)))
                    .map_err(|_| error(409, "handoff_commit_failed"))
            }
            Self::Projection {
                id,
                revision,
                global,
                tail,
                restore_receipt,
                defer_restore,
                rearm,
                compact,
                snapshot_alert,
                compact_snapshot,
                at,
            } => store
                .commit_projection_with_alert(
                    &id,
                    revision,
                    &global,
                    tail.as_deref(),
                    compact,
                    restore_receipt.map(|(sha, _)| sha),
                    defer_restore,
                    rearm,
                    user,
                    snapshot_alert,
                    compact_snapshot.map(|req| *req),
                    at,
                )
                .map(|_| None)
                .map_err(|_| error(409, "lifecycle_commit_failed")),
        }
    }
}

pub(super) fn load(
    store: &ThreadStore,
    thread: &ThreadRecord,
    global: &ContextPolicy,
) -> Result<(ThreadProfile, ContextPolicy, Option<crate::threads::bookmark::VerifiedBookmark>), Response> {
    let key = ThreadKey::parse(&thread.id).map_err(|_| error(400, "invalid_id"))?;
    let (profile, verified) = store
        .load_bookmark_with_profile(&key)
        .map_err(|_| error(409, "profile_unavailable"))?;
    let policy = effective_policy(global, Some(&profile)).effective_policy;
    policy
        .validate_persisted()
        .map_err(|_| error(409, "invalid_effective_policy"))?;
    Ok((profile, policy, verified))
}

pub(super) struct Decision {
    pub action: ContextAction,
    pub compact_trigger: u64,
    pub rearm: bool,
    pub clear_limit: u64,
    pub require_bookmark_verified: bool,
    pub backstop_snapshot_alert: bool,
}

/// What one prompt's context decision weighs.
pub(super) struct DecisionContext<'a> {
    pub input: &'a PromptBody,
    pub policy: &'a ContextPolicy,
    pub profile: &'a ThreadProfile,
    pub used: u64,
    pub capacity: u64,
    pub idle: u32,
    pub prefix_tokens: u64,
    pub mid_tool_chain: bool,
    pub store: &'a ThreadStore,
    pub thread: &'a ThreadRecord,
    /// Whether a saved reply exists, even an interrupted one.
    pub has_reply: bool,
    pub bookmark_available: bool,
    /// The thread's saved switch. A small selected window turns compaction off in `policy`
    /// because clearing owns it, but a blocked clear still needs the backstop.
    pub compact_enabled: bool,
    /// Sizes the handoff a clear would restore, or `None` if none can be planned.
    pub handoff_tokens: &'a dyn Fn() -> Option<u64>,
}

pub(super) fn decide(context: DecisionContext<'_>) -> Result<Decision, Response> {
    let DecisionContext {
        input,
        policy,
        profile,
        used,
        capacity,
        idle,
        prefix_tokens,
        mid_tool_chain,
        store,
        thread,
        has_reply,
        bookmark_available,
        compact_enabled,
        handoff_tokens,
    } = context;
    let runtime = &profile.runtime;
    let window = policy.effective_window_tokens(capacity).unwrap_or(capacity);

    let mut x =
        ThreadLifecycleObservation::new(input.target.clone(), input.model.clone(), capacity, used);
    x.prefix_tokens = prefix_tokens;
    x.effort = input
        .effort
        .map(|v| serde_json::json!(v).as_str().unwrap().into());
    if verifier::supported(&x, window) {
        x.mid_tool_chain = mid_tool_chain;
        x.bookmark_unavailable = !bookmark_available;
        x.task_handoff_complete = input.task_handoff_complete;
        if let Some(task) = input.task {
            x.task_profile = serde_json::json!(task).as_str().unwrap().into();
        }
        if let Some(tokens) = policy.compaction_max_output_tokens {
            x.summary_tokens = tokens.into()
        }
        let evaluate = |obs: &ThreadLifecycleObservation| {
            verifier::evaluate_at_idle(obs, policy, runtime, Some(idle))
                .map_err(|code| error(400, code))
        };
        let mut result = evaluate(&x)?;
        // Avoid a filesystem scan on every short prompt. Only a proposed clear
        // needs a fresh check of the bound checkout and pending delegates.
        if result.decision == ThreadLifecycleDecision::ClearBookmarkRestore {
            (x.active_uncommitted_edit, x.live_subagent_wait) =
                store.clear_blockers(thread, profile);
            if x.active_uncommitted_edit || x.live_subagent_wait {
                result = evaluate(&x)?;
            }
        }
        if result
            .reason_codes
            .iter()
            .any(|s| s == "blocked_at_ceiling")
        {
            return Err(error(409, "context_ceiling_blocked"));
        }
        let backstop_snapshot_alert = result
            .reason_codes
            .iter()
            .any(|s| s == "snapshot_failed_backstop_alert");
        let action = match result.decision {
            ThreadLifecycleDecision::ClearBookmarkRestore => ContextAction::ClearWithHandoff,
            ThreadLifecycleDecision::Compact => ContextAction::Compact,
            ThreadLifecycleDecision::Defer => ContextAction::None,
        };
        return Ok(Decision {
            action,
            compact_trigger: result.ideal_trigger_tokens,
            clear_limit: result.hard_clear_tokens,
            rearm: result.next_armed && !runtime.hysteresis_armed,
            require_bookmark_verified: result.require_bookmark_verified,
            backstop_snapshot_alert,
        });
    }

    // Local models and small windows have no reviewed price or reserve profile.
    // Preserve their token/percentage and idle rules without inventing prices.
    if mid_tool_chain {
        return Ok(Decision {
            action: ContextAction::None,
            compact_trigger: 0,
            clear_limit: window,
            rearm: false,
            require_bookmark_verified: false,
            backstop_snapshot_alert: false,
        });
    }
    let limits = policy.token_thresholds_within(capacity);
    let compact_trigger = limits
        .auto_compact_threshold_tokens
        .unwrap_or_else(|| policy.compact_pct_tokens(window));
    let clear_limit = limits.auto_clear_threshold_tokens.unwrap_or_else(|| {
        policy.auto_clear_threshold_pct.map_or(window, |pct| {
            (u128::from(window) * u128::from(pct) / 100) as u64
        })
    });
    let evaluate = |policy: &ContextPolicy| {
        let mut latch = CompactionHysteresis::from_runtime(runtime.hysteresis_armed);
        let action = evaluate_context_action_for_tokens(
            policy,
            used,
            capacity,
            idle,
            input.task_handoff_complete,
            &mut latch,
        );
        (action, latch)
    };
    let can_clear = policy.auto_clear_enabled
        && policy.auto_bookmark_enabled
        && policy.auto_restore_enabled
        && !matches!(policy.auto_clear_trigger, AutoClearTrigger::ManualOnly);
    let compact_only = ContextPolicy {
        auto_clear_enabled: false,
        auto_compact_enabled: compact_enabled,
        ..policy.clone()
    };
    let (mut action, mut latch) = evaluate(if can_clear { policy } else { &compact_only });
    // A blocked clear waits, but must not remove the backstop that keeps the thread usable.
    // The reviewed path above already budgets more than the largest planned handoff.
    if action == ContextAction::ClearWithHandoff {
        let handoff_blocked = match handoff_tokens() {
            Some(tokens) => prefix_tokens + tokens >= clear_limit,
            // An interrupted reply cannot be handed off, so wait for a complete one. A thread
            // with no reply is reported to the caller until the backstop can take over.
            None => has_reply || (compact_enabled && used >= compact_trigger),
        };
        if handoff_blocked || store.clear_blockers(thread, profile) != (false, false) {
            (action, latch) = evaluate(&compact_only);
        }
    }
    Ok(Decision {
        action,
        compact_trigger,
        clear_limit,
        rearm: latch.is_armed() && !runtime.hysteresis_armed,
        require_bookmark_verified: action == ContextAction::Compact
            && policy.auto_bookmark_enabled
            && bookmark_available,
        backstop_snapshot_alert: action == ContextAction::Compact
            && policy.auto_bookmark_enabled
            && !bookmark_available,
    })
}
