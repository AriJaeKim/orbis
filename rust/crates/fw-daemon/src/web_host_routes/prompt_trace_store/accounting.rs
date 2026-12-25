//! Prompt-cache divergence and usage anchoring for completed prompts.
//!
//! Keeps digests of each thread's last completed prompt in memory. No prompt
//! text is retained, logged or returned.
#![forbid(unsafe_code)]

use super::*;
use crate::native_harness::estimate_text_tokens;
use fw_core::cache_warming::{
    divergence::{CacheDivergence, PieceKind, PromptPiece, PromptSnapshot, compare_snapshots},
    usage_anchor::{
        AnchorReport, AnchorSummary, InputAccounting, ReportedUsage, UnknownReason, UsageAnchor,
        estimate_prompt,
    },
};

const MAX_BASELINE_THREADS: usize = 64;
/// Longer prompts are not tracked, which bounds each baseline.
const MAX_PIECES: usize = 2_048;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PromptAccounting {
    pub cache_divergence: CacheDivergence,
    pub usage_anchor: AnchorReport,
}

#[derive(Debug)]
pub(super) struct ThreadBaseline {
    last: PromptSnapshot,
    anchor: Option<UsageAnchor>,
    updated_seq: u64,
}

/// How the executor received a prepared prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::web_host_routes) struct SentPrompt {
    /// False if a fallback or restore could have rewritten a private copy.
    pub as_prepared: bool,
    /// Byte budget if history was formatted for a CLI, else `None`.
    pub history_limit: Option<usize>,
}

/// A prompt that completed, and whether its digests describe what was sent.
pub(in crate::web_host_routes) struct CompletedPrompt<'a> {
    pub thread_id: Option<&'a str>,
    pub request: &'a ResolvedPromptRequest,
    pub provider: &'a str,
    pub model: &'a str,
    pub sent: SentPrompt,
}

/// The frozen core is `system`, other system messages are `context`. Provider
/// CLIs own their tool schemas, so no `tools` piece is claimed here. With a
/// `history_limit`, only the turns a CLI prompt carries count, as it renders them.
fn pieces(
    request: &ResolvedPromptRequest,
    history_limit: Option<usize>,
) -> Option<Vec<PromptPiece>> {
    // Attachment content is neither hashed nor estimated.
    if !request.attachments.is_empty() || request.history.len() >= MAX_PIECES {
        return None;
    }
    let piece =
        |kind, role, text: &str| PromptPiece::new(kind, role, text, estimate_text_tokens(text));
    let (core, history) = crate::frozen_context::split_cli(&request.history);
    let mut pieces = Vec::with_capacity(request.history.len() + 1);
    if !core.is_empty() {
        pieces.push(piece(PieceKind::System, "system", core));
    }
    let turn = |role, text: &str| match role {
        ChatRole::System => piece(PieceKind::Context, "system", text),
        ChatRole::User => piece(PieceKind::HistoryPrefix, "user", text),
        ChatRole::Assistant => piece(PieceKind::HistoryPrefix, "assistant", text),
    };
    if let Some(limit) = history_limit {
        let available = limit.saturating_sub(core.len());
        pieces.extend(
            cli_command_spec::select_cli_history(history, available)
                .iter()
                .map(|(index, text)| turn(history[*index].role, text)),
        );
    } else {
        pieces.extend(history.iter().map(|m| turn(m.role, &m.content)));
    }
    pieces.push(piece(PieceKind::MessageIndex, "user", &request.prompt));
    Some(pieces)
}

/// Claude's `input_tokens` leaves out cached tokens. Codex, agy and
/// OpenAI-compatible providers include them.
fn reported(provider: &str, usage: Option<&Value>) -> (ReportedUsage, InputAccounting) {
    let count = |key: &str| usage?.get(key)?.as_u64();
    let (read, creation) = (
        count("cache_read_input_tokens"),
        count("cache_creation_input_tokens"),
    );
    let excludes =
        matches!(provider, "claude" | "anthropic") || read.is_some() || creation.is_some();
    let counters = ReportedUsage {
        input_tokens: count("input_tokens").or_else(|| count("prompt_tokens")),
        cache_read_input_tokens: read
            .or_else(|| count("cached_input_tokens"))
            .or_else(|| count("cache_read_tokens"))
            .or_else(|| {
                usage?
                    .pointer("/prompt_tokens_details/cached_tokens")?
                    .as_u64()
            }),
        cache_creation_input_tokens: creation,
    };
    (
        counters,
        if excludes {
            InputAccounting::ExcludesCache
        } else {
            InputAccounting::IncludesCache
        },
    )
}

impl PromptTraceStore {
    /// Compare a completed prompt with the thread's previous one, then check
    /// its token estimate against the usage in this prompt's trace.
    pub(in crate::web_host_routes) fn record_accounting(
        &self,
        prompt_id: Option<&str>,
        completed: &CompletedPrompt<'_>,
    ) {
        // Hash outside the lock.
        let current = completed
            .sent
            .as_prepared
            .then(|| pieces(completed.request, completed.sent.history_limit))
            .flatten()
            .map(|p| PromptSnapshot::new(completed.provider, completed.model, p));
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = &mut *guard;
        let previous = completed
            .thread_id
            .and_then(|id| inner.baselines.remove(id));
        // Without a trustworthy snapshot the old baseline is stale too.
        let Some(current) = current else { return };

        let entry = prompt_id.and_then(|id| inner.entries.get_mut(id));
        let usage = entry
            .as_ref()
            .filter(|e| {
                e.execution.get("provider").and_then(Value::as_str) == Some(completed.provider)
            })
            .and_then(|e| e.execution.get("usage"));
        let (counters, accounting) = reported(completed.provider, usage);
        let provider_tokens = if entry.as_ref().is_some_and(|e| e.replay_blocked) {
            Err(UnknownReason::MultipleRequests)
        } else {
            counters
                .prompt_tokens(accounting)
                .ok_or(UnknownReason::UsageUnavailable)
        };
        let old_anchor = previous.as_ref().and_then(|b| b.anchor.as_ref());
        let accounting = PromptAccounting {
            cache_divergence: compare_snapshots(previous.as_ref().map(|b| &b.last), &current),
            usage_anchor: AnchorReport::new(
                estimate_prompt(&current, old_anchor),
                counters,
                provider_tokens,
            ),
        };
        if let Some(entry) = entry {
            entry.accounting = Some(accounting);
        }

        let Some(thread_id) = completed.thread_id else {
            return;
        };
        if inner.baselines.len() >= MAX_BASELINE_THREADS
            && let Some(oldest) = inner
                .baselines
                .iter()
                .min_by_key(|(_, b)| b.updated_seq)
                .map(|(id, _)| id.clone())
        {
            inner.baselines.remove(&oldest);
        }
        inner.seq_counter = inner.seq_counter.saturating_add(1);
        // An older anchor stays usable: pieces changed since then are re-estimated.
        let anchor = provider_tokens
            .ok()
            .and_then(|tokens| UsageAnchor::new(current.clone(), tokens))
            .or_else(|| previous.and_then(|b| b.anchor));
        inner.baselines.insert(
            thread_id.to_owned(),
            ThreadBaseline {
                last: current,
                anchor,
                updated_seq: inner.seq_counter,
            },
        );
    }

    /// Totals for the prompts still in the trace buffer.
    pub(crate) fn usage_anchor_summary(&self) -> Option<AnchorSummary> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        AnchorSummary::collect(
            inner
                .entries
                .values()
                .filter_map(|e| Some(&e.accounting.as_ref()?.usage_anchor)),
        )
    }
}

#[cfg(test)]
mod tests;
