// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
// (https://github.com/pingdotgg/t3code). See NOTICE.

//! Decides when an idle Claude thread should compact itself before its prompt
//! cache expires. The window ends when the prompt cache of Claude's last
//! request expires (1h on subscriptions, 5m on API keys); compacting after that
//! pays a full uncached read.
//!
//! Pure decision logic over plain records: callers supply epoch milliseconds
//! and pre-reduced flags, so the module does no I/O and reads no clock.
#![forbid(unsafe_code)]

/// Claude Code's idle compaction defaults to 200K and will not go below 100K.
/// Below this a cold re-read is cheap, so compacting mostly loses context for
/// little saving.
pub const MIN_CONTEXT_TOKENS: u64 = 200_000;
/// Milliseconds per minute.
const MS_PER_MINUTE: i64 = 60_000;
/// Minutes before cache expiry at which compaction may start: enough for the
/// session to resume and send the compaction while the cache is still warm.
const LEAD_MINUTES: i64 = 2;
/// Start this long (ms) before the cache expires.
pub const LEAD_MS: i64 = LEAD_MINUTES * MS_PER_MINUTE;
/// The user text that marks a compaction run; never compact a compaction.
const COMPACT_COMMAND: &str = "/compact";
/// Driver identifier of the Claude agent provider.
pub const CLAUDE_DRIVER: &str = "claudeAgent";

/// Terminal state of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Queued,
    Running,
    Completed,
    Cancelled,
    Failed,
}

/// Manual settled override on a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettledOverride {
    Settled,
    Unsettled,
}

/// Thread fields the decision reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleThread {
    pub id: String,
    pub provider_instance_id: String,
    pub active_provider_thread_id: Option<String>,
    pub deleted: bool,
    pub archived: bool,
    pub settled: bool,
    pub settled_override: Option<SettledOverride>,
    pub snoozed_until_ms: Option<i64>,
    /// Thread is a listed lineage (not a side chat).
    pub listed_lineage: bool,
}

/// One run of a thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleRun {
    pub id: String,
    pub ordinal: u64,
    pub status: RunStatus,
    pub started: bool,
    pub completed: bool,
    pub provider_instance_id: String,
    pub provider_thread_id: Option<String>,
    pub user_message_id: String,
}

/// A user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleMessage {
    pub id: String,
    pub text: String,
}

/// The provider thread bound to the app thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleProviderThread {
    pub id: String,
    pub driver: String,
    pub provider_instance_id: String,
}

/// Token usage reported by one provider turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleTokenUsage {
    pub provider_thread_id: String,
    pub used_tokens: u64,
    /// When the usage was reported (epoch ms).
    pub updated_at_ms: i64,
    /// Prompt cache expiry (epoch ms); `None` when the request reported no TTL.
    pub prompt_cache_expires_at_ms: Option<i64>,
}

/// Records the decision needs. Cross-record conditions that need richer
/// projections (pending runtime requests, pending merge-back transfers and
/// pending background work) are supplied pre-reduced as flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleCompactionRecords {
    pub thread: IdleThread,
    pub runs: Vec<IdleRun>,
    pub messages: Vec<IdleMessage>,
    pub provider_threads: Vec<IdleProviderThread>,
    pub token_usages: Vec<IdleTokenUsage>,
    pub has_pending_runtime_request: bool,
    pub has_pending_merge_back: bool,
    pub has_pending_background_work: bool,
}

/// When an idle thread may compact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleCompactionWindow {
    pub run_id: String,
    pub start_ms: i64,
    pub end_ms: i64,
}

/// When an idle Claude thread should compact, or `None` when it should not.
pub fn idle_compaction_window(
    records: &IdleCompactionRecords,
    now_ms: i64,
) -> Option<IdleCompactionWindow> {
    let thread = &records.thread;
    if thread.deleted || thread.archived {
        return None;
    }
    if thread.settled || thread.settled_override == Some(SettledOverride::Settled) {
        return None;
    }
    if thread.snoozed_until_ms.is_some_and(|until| until > now_ms) {
        return None;
    }
    if !thread.listed_lineage {
        return None;
    }
    // A removed or steered queued message leaves a cancelled run that never started.
    let latest_run = records
        .runs
        .iter()
        .filter(|run| run.status != RunStatus::Cancelled || run.started)
        .max_by_key(|run| run.ordinal)?;
    if latest_run.status != RunStatus::Completed || !latest_run.completed {
        return None;
    }
    let message = records
        .messages
        .iter()
        .find(|candidate| candidate.id == latest_run.user_message_id)?;
    // Never compact a compaction, so one idle spell compacts at most once.
    if message.text.trim().to_lowercase() == COMPACT_COMMAND {
        return None;
    }
    // A pending merge-back belongs to the user's next message; background work
    // reports into the next turn and compaction would swallow it.
    if records.has_pending_runtime_request
        || records.has_pending_merge_back
        || records.has_pending_background_work
    {
        return None;
    }
    let active_id = thread.active_provider_thread_id.as_deref()?;
    let provider_thread = records
        .provider_threads
        .iter()
        .find(|candidate| candidate.id == active_id)?;
    // The thread's current selection receives the /compact, so it must still be this Claude session.
    if provider_thread.driver != CLAUDE_DRIVER
        || latest_run.provider_thread_id.as_deref() != Some(provider_thread.id.as_str())
        || provider_thread.provider_instance_id != thread.provider_instance_id
        || latest_run.provider_instance_id != thread.provider_instance_id
    {
        return None;
    }
    let latest_usage = records
        .token_usages
        .iter()
        .filter(|usage| usage.provider_thread_id == provider_thread.id)
        .max_by_key(|usage| usage.updated_at_ms)?;
    if latest_usage.used_tokens < MIN_CONTEXT_TOKENS {
        return None;
    }
    // A request served fully from cache creates no cache entry and reports no
    // TTL, but it still refreshes the cache. Treat it as unknown and skip.
    let end_ms = latest_usage.prompt_cache_expires_at_ms?;
    if now_ms >= end_ms {
        return None;
    }
    Some(IdleCompactionWindow {
        run_id: latest_run.id.clone(),
        start_ms: end_ms - LEAD_MS,
        end_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW_MS: i64 = 1_792_411_200_000;
    const MINUTE_MS: i64 = MS_PER_MINUTE;
    const DEFAULT_USED_TOKENS: u64 = 250_000;
    const CLAUDE_INSTANCE: &str = "claudeAgent";
    const PROVIDER_THREAD: &str = "provider-thread";

    fn records(
        used_tokens: Option<u64>,
        cache_expires_in_ms: Option<i64>,
    ) -> IdleCompactionRecords {
        IdleCompactionRecords {
            thread: IdleThread {
                id: "idle-thread".into(),
                provider_instance_id: CLAUDE_INSTANCE.into(),
                active_provider_thread_id: Some(PROVIDER_THREAD.into()),
                deleted: false,
                archived: false,
                settled: false,
                settled_override: None,
                snoozed_until_ms: None,
                listed_lineage: true,
            },
            runs: vec![IdleRun {
                id: "run-1".into(),
                ordinal: 1,
                status: RunStatus::Completed,
                started: true,
                completed: true,
                provider_instance_id: CLAUDE_INSTANCE.into(),
                provider_thread_id: Some(PROVIDER_THREAD.into()),
                user_message_id: "message-1".into(),
            }],
            messages: vec![IdleMessage {
                id: "message-1".into(),
                text: "Explain this code".into(),
            }],
            provider_threads: vec![IdleProviderThread {
                id: PROVIDER_THREAD.into(),
                driver: CLAUDE_DRIVER.into(),
                provider_instance_id: CLAUDE_INSTANCE.into(),
            }],
            token_usages: vec![IdleTokenUsage {
                provider_thread_id: PROVIDER_THREAD.into(),
                used_tokens: used_tokens.unwrap_or(DEFAULT_USED_TOKENS),
                updated_at_ms: NOW_MS,
                prompt_cache_expires_at_ms: cache_expires_in_ms.map(|ms| NOW_MS + ms),
            }],
            has_pending_runtime_request: false,
            has_pending_merge_back: false,
            has_pending_background_work: false,
        }
    }

    fn cache() -> Option<i64> {
        Some(60 * MINUTE_MS)
    }

    #[test]
    fn skips_small_contexts_and_unknown_expiry() {
        assert!(idle_compaction_window(&records(Some(199_999), cache()), NOW_MS).is_none());
        assert!(idle_compaction_window(&records(None, None), NOW_MS).is_none());
    }

    #[test]
    fn returns_window_ending_at_cache_expiry_with_lead() {
        let window = idle_compaction_window(&records(None, cache()), NOW_MS).unwrap();
        assert_eq!(window.run_id, "run-1");
        assert_eq!(window.end_ms, NOW_MS + 60 * MINUTE_MS);
        assert_eq!(window.start_ms, window.end_ms - LEAD_MS);
    }

    #[test]
    fn skips_expired_cache() {
        assert!(idle_compaction_window(&records(None, Some(0)), NOW_MS).is_none());
        assert!(idle_compaction_window(&records(None, Some(-MINUTE_MS)), NOW_MS).is_none());
    }

    #[test]
    fn skips_other_providers_and_switched_threads() {
        let mut codex = records(None, cache());
        codex.provider_threads[0].driver = "codex".into();
        assert!(idle_compaction_window(&codex, NOW_MS).is_none());
        let mut switched = records(None, cache());
        switched.thread.provider_instance_id = "codex".into();
        assert!(idle_compaction_window(&switched, NOW_MS).is_none());
    }

    #[test]
    fn skips_compactions() {
        let mut compacted = records(None, cache());
        compacted.messages[0].text = " /Compact ".into();
        assert!(idle_compaction_window(&compacted, NOW_MS).is_none());
    }

    #[test]
    fn steered_runs_that_never_started_are_ignored_but_started_ones_count() {
        let mut steered = records(None, cache());
        let mut queued_cancelled = steered.runs[0].clone();
        queued_cancelled.id = "run-2".into();
        queued_cancelled.ordinal = 2;
        queued_cancelled.user_message_id = "message-2".into();
        queued_cancelled.status = RunStatus::Cancelled;
        queued_cancelled.started = false;
        steered.runs.push(queued_cancelled);
        assert_eq!(
            idle_compaction_window(&steered, NOW_MS).map(|w| w.run_id),
            Some("run-1".to_string())
        );
        // A turn Claude itself reported as cancelled did run, so it stays the latest.
        for run in &mut steered.runs {
            run.started = true;
        }
        assert!(idle_compaction_window(&steered, NOW_MS).is_none());
    }

    #[test]
    fn skips_archived_deleted_settled_and_snoozed_threads() {
        let mut archived = records(None, cache());
        archived.thread.archived = true;
        assert!(idle_compaction_window(&archived, NOW_MS).is_none());
        let mut deleted = records(None, cache());
        deleted.thread.deleted = true;
        assert!(idle_compaction_window(&deleted, NOW_MS).is_none());
        let mut settled = records(None, cache());
        settled.thread.settled_override = Some(SettledOverride::Settled);
        assert!(idle_compaction_window(&settled, NOW_MS).is_none());
        let mut snoozed = records(None, cache());
        snoozed.thread.snoozed_until_ms = Some(NOW_MS + MINUTE_MS);
        assert!(idle_compaction_window(&snoozed, NOW_MS).is_none());
        snoozed.thread.snoozed_until_ms = Some(NOW_MS - MINUTE_MS);
        assert!(idle_compaction_window(&snoozed, NOW_MS).is_some());
    }

    #[test]
    fn skips_side_chats() {
        let mut side_chat = records(None, cache());
        assert!(idle_compaction_window(&side_chat, NOW_MS).is_some());
        side_chat.thread.listed_lineage = false;
        assert!(idle_compaction_window(&side_chat, NOW_MS).is_none());
    }

    #[test]
    fn skips_pending_work() {
        let mut pending = records(None, cache());
        pending.has_pending_runtime_request = true;
        assert!(idle_compaction_window(&pending, NOW_MS).is_none());
        let mut merge = records(None, cache());
        merge.has_pending_merge_back = true;
        assert!(idle_compaction_window(&merge, NOW_MS).is_none());
        let mut background = records(None, cache());
        background.has_pending_background_work = true;
        assert!(idle_compaction_window(&background, NOW_MS).is_none());
    }

    #[test]
    fn uses_most_recent_usage_report() {
        let mut r = records(None, cache());
        r.token_usages.push(IdleTokenUsage {
            provider_thread_id: PROVIDER_THREAD.into(),
            used_tokens: 10,
            updated_at_ms: NOW_MS + 1,
            prompt_cache_expires_at_ms: None,
        });
        assert!(idle_compaction_window(&r, NOW_MS).is_none());
    }
}
