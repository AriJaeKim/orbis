// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
// (https://github.com/pingdotgg/t3code). See NOTICE.

//! Decides when an idle Claude thread should compact itself before its prompt
//! cache expires. The window ends when the prompt cache of Claude's last
//! request expires (1h on subscriptions, 5m on API keys); compacting after that
//! pays a full uncached read.
//!
//! The decision is pure logic over plain records: callers supply epoch milliseconds
//! and pre-reduced flags. [`projected_window`] fills those records from T3's store.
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

/// T3 tables that must all exist before a window is reported. A check that cannot run
/// must not read as "nothing pending".
const TABLES: [&str; 8] = [
    "threads", "runs", "messages", "provider_threads", "provider_turns", "runtime_requests",
    "context_transfers", "subagents",
];
/// Newest runs to read. Only cancelled runs that never started are skipped over.
const RECENT_ROWS: usize = 32;

fn epoch_ms(value: Option<String>) -> Option<i64> {
    let time = chrono::DateTime::parse_from_rfc3339(value?.trim()).ok()?;
    Some(time.timestamp_millis())
}

/// The idle compaction window of one thread in T3's store, if it has one now.
pub(crate) fn projected_window(
    db: &rusqlite::Connection,
    thread_id: &str,
    now_ms: i64,
) -> rusqlite::Result<Option<IdleCompactionWindow>> {
    for table in TABLES {
        if !db.table_exists(None, format!("orchestration_v2_projection_{table}").as_str())? {
            return Ok(None);
        }
    }
    let records = read_records(db, thread_id)?;
    Ok(records.and_then(|records| idle_compaction_window(&records, now_ms)))
}

fn read_records(
    db: &rusqlite::Connection,
    thread_id: &str,
) -> rusqlite::Result<Option<IdleCompactionRecords>> {
    use rusqlite::{OptionalExtension, params};
    let thread = db
        .query_row(
            "SELECT json_extract(payload_json,'$.providerInstanceId'), active_provider_thread_id,
                deleted_at IS NOT NULL, archived_at IS NOT NULL,
                json_extract(payload_json,'$.settledAt') IS NOT NULL,
                json_extract(payload_json,'$.settledOverride'),
                json_extract(payload_json,'$.snoozedUntil'),
                json_extract(payload_json,'$.lineage.parentThreadId') IS NULL
             FROM orchestration_v2_projection_threads WHERE thread_id=?1",
            [thread_id],
            |row| {
                let settled_override = match row.get::<_, Option<String>>(5)?.as_deref() {
                    Some("settled") => Some(SettledOverride::Settled),
                    Some("unsettled") => Some(SettledOverride::Unsettled),
                    _ => None,
                };
                Ok(IdleThread {
                    id: thread_id.to_owned(),
                    provider_instance_id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    active_provider_thread_id: row.get(1)?,
                    deleted: row.get(2)?,
                    archived: row.get(3)?,
                    settled: row.get::<_, bool>(4)?
                        && settled_override != Some(SettledOverride::Unsettled),
                    settled_override,
                    snoozed_until_ms: epoch_ms(row.get(6)?),
                    listed_lineage: row.get(7)?,
                })
            },
        )
        .optional()?;
    let Some(thread) = thread else {
        return Ok(None);
    };
    let Some(active) = thread.active_provider_thread_id.clone() else {
        return Ok(None);
    };
    let runs = db
        .prepare(
            "SELECT run_id, ordinal, status, json_extract(payload_json,'$.startedAt') IS NOT NULL,
                completed_at IS NOT NULL, provider_instance_id, provider_thread_id,
                json_extract(payload_json,'$.userMessageId')
             FROM orchestration_v2_projection_runs WHERE thread_id=?1
             ORDER BY ordinal DESC LIMIT ?2",
        )?
        .query_map(params![thread_id, RECENT_ROWS as i64], |row| {
            Ok(IdleRun {
                id: row.get(0)?,
                ordinal: u64::try_from(row.get::<_, i64>(1)?).unwrap_or_default(),
                status: match row.get::<_, String>(2)?.as_str() {
                    "completed" => RunStatus::Completed,
                    "cancelled" => RunStatus::Cancelled,
                    "failed" => RunStatus::Failed,
                    "queued" => RunStatus::Queued,
                    _ => RunStatus::Running,
                },
                started: row.get(3)?,
                completed: row.get(4)?,
                provider_instance_id: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
                provider_thread_id: row.get(6)?,
                user_message_id: row.get::<_, Option<String>>(7)?.unwrap_or_default(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut messages = Vec::new();
    for run in &runs {
        messages.extend(
            db.query_row(
                "SELECT coalesce(json_extract(payload_json,'$.text'),'')
                 FROM orchestration_v2_projection_messages WHERE message_id=?1 AND thread_id=?2",
                [&run.user_message_id, thread_id],
                |row| Ok(IdleMessage { id: run.user_message_id.clone(), text: row.get(0)? }),
            )
            .optional()?,
        );
    }
    let provider = db
        .query_row(
            "SELECT driver, provider_instance_id,
                coalesce(json_array_length(payload_json,'$.pendingBackgroundTasks'),0) > 0
             FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id=?1",
            [&active],
            |row| {
                let provider_thread = IdleProviderThread {
                    id: active.clone(),
                    driver: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    provider_instance_id: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                };
                Ok((provider_thread, row.get::<_, bool>(2)?))
            },
        )
        .optional()?;
    let Some((provider_thread, background_tasks)) = provider else {
        return Ok(None);
    };
    // The newest report decides alone. If it is malformed, an older one must not stand in for
    // it, because the cache it describes may no longer exist.
    let newest_usage = db
        .query_row(
            "SELECT json_extract(payload_json,'$.tokenUsage.usedTokens'),
                json_extract(payload_json,'$.tokenUsage.updatedAt'),
                json_extract(payload_json,'$.tokenUsage.promptCacheExpiresAt')
             FROM orchestration_v2_projection_provider_turns
             WHERE provider_thread_id=?1 AND json_extract(payload_json,'$.tokenUsage') IS NOT NULL
             ORDER BY ordinal DESC LIMIT 1",
            [&active],
            |row| {
                let used: Option<i64> = row.get(0)?;
                Ok((used, epoch_ms(row.get(1)?), epoch_ms(row.get(2)?)))
            },
        )
        .optional()?;
    let token_usages = newest_usage
        .and_then(|(used, updated_at_ms, prompt_cache_expires_at_ms)| {
            Some(IdleTokenUsage {
                provider_thread_id: active.clone(),
                used_tokens: u64::try_from(used?).ok()?,
                updated_at_ms: updated_at_ms?,
                prompt_cache_expires_at_ms,
            })
        })
        .into_iter()
        .collect();
    let pending = |sql: &str| db.query_row(sql, [thread_id], |row| row.get::<_, bool>(0));
    Ok(Some(IdleCompactionRecords {
        runs,
        messages,
        provider_threads: vec![provider_thread],
        token_usages,
        has_pending_runtime_request: pending(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests
             WHERE thread_id=?1 AND status='pending' AND resolved_at IS NULL)",
        )?,
        has_pending_merge_back: pending(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_context_transfers
             WHERE target_thread_id=?1 AND type='merge_back'
               AND status NOT IN ('consumed','failed','superseded'))",
        )?,
        has_pending_background_work: background_tasks
            || pending(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents
                 WHERE thread_id=?1 AND completed_at IS NULL)",
            )?,
        thread,
    }))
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
