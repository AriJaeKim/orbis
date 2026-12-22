//! Read-only history for the context guards and lifecycle hooks. Never persist or echo rows.
#![forbid(unsafe_code)]

use crate::guards::parse;
use fw_core::compact_log::{SYNTHETIC_MODEL, TAIL_BYTES};
use fw_core::storage::VerifiedDir;
use fw_core::turn_meter::prompt_cache::{CacheIssue, PromptUsage};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

const MAX_HISTORY_ROWS: usize = 128;
/// Enough for the opening prompt and the metadata rows before it.
const HEAD_BYTES: usize = 256 * 1024;

/// Visit the active session newest first. A damaged record or a
/// compaction boundary ends the evidence window rather than joining two runs.
pub(crate) struct History<'a> {
    session: &'a str,
    bytes: Vec<u8>,
    start: usize,
    truncated: bool,
    path: &'a Path,
}

impl<'a> History<'a> {
    pub(crate) fn load(event: &'a Value) -> Option<Self> {
        let session = event["session_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())?;
        let path = Path::new(event["transcript_path"].as_str()?);
        if path.extension()? != "jsonl" {
            return None;
        }
        let dir = VerifiedDir::strict(path.parent()?).ok()?;
        let (bytes, size) = dir
            .bounded_tail(path.file_name()?.to_str()?, TAIL_BYTES as usize)
            .ok()?;
        // If the tail begins mid-file, disregard its possibly partial first line.
        let truncated = size > bytes.len() as u64;
        let start = if truncated {
            bytes.iter().position(|b| *b == b'\n')? + 1
        } else {
            0
        };
        Some(Self {
            session,
            bytes,
            start,
            truncated,
            path,
        })
    }

    /// The active session's opening rows, oldest first. Fails closed (`None`) on
    /// unreadable head, corrupt JSONL lines, or foreign `session_meta`.
    pub(crate) fn session_head_records(&self) -> Option<Vec<Value>> {
        let dir = VerifiedDir::strict(self.path.parent()?).ok()?;
        let mut head = dir
            .bounded_head(self.path.file_name()?.to_str()?, HEAD_BYTES)
            .ok()?;
        // Drop only a trailing row cut by the byte cap.
        if head.len() == HEAD_BYTES {
            head.truncate(head.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1));
        }
        let mut rows = Vec::new();
        let mut active_meta: Option<String> = None;
        for line in head.split(|b| *b == b'\n') {
            if line.is_empty() {
                continue;
            }
            let row = parse(line).ok()?;
            if row["type"] == "session_meta" {
                active_meta = Self::session_meta_id(&row).map(str::to_owned);
                if active_meta.as_deref() == Some(self.session) {
                    rows.clear();
                }
                continue;
            }
            if active_meta.as_deref().is_some_and(|id| id != self.session) {
                continue;
            }
            if row["isSidechain"] == true || Self::is_error_row(&row) {
                continue;
            }
            if self.row_session_matches(&row) {
                rows.push(row);
            }
        }
        Some(rows)
    }

    /// The active session's tail rows, newest first, stopping at `session_meta`.
    /// Fails closed (`None`) on corrupt lines or a foreign `session_meta`.
    pub(crate) fn session_tail_records(&self) -> Option<Vec<Value>> {
        let mut rows = Vec::new();
        for line in self.bytes[self.start..].rsplit(|b| *b == b'\n') {
            if line.is_empty() {
                continue;
            }
            let row = parse(line).ok()?;
            if row["type"] == "session_meta" {
                if Self::session_meta_id(&row).is_some_and(|id| id != self.session) {
                    return None;
                }
                break;
            }
            if row["isSidechain"] == true || Self::is_error_row(&row) {
                continue;
            }
            if self.row_session_matches(&row) {
                rows.push(row);
            }
        }
        Some(rows)
    }

    /// Input tokens of the newest model request for the active session.
    /// Reuses [`Self::context`] so corrupt lines, error rows, compaction boundaries,
    /// foreign sessions and partial tails all fail closed.
    pub(crate) fn context_tokens(&self) -> Option<u64> {
        let sample = self.context()?;
        if sample.after_error || sample.partial_tail {
            return None;
        }
        // A foreign `session_meta` always disqualifies the count. A row that names no session
        // of its own also needs one that names this session.
        let owned = sample.claude
            || match self.codex_session()? {
                Some(id) => id == self.session,
                None => sample.attributed,
            };
        owned.then_some(sample.input_tokens)
    }

    /// The session named by the newest `session_meta` row: `Some(None)` when there is no such
    /// row or it has no id, `None` when the transcript cannot be read.
    fn codex_session(&self) -> Option<Option<String>> {
        for line in self.bytes[self.start..].rsplit(|b| *b == b'\n') {
            if line.is_empty() {
                continue;
            }
            let row = parse(line).ok()?;
            if row["type"] == "session_meta" {
                return Some(Self::session_meta_id(&row).map(str::to_owned));
            }
        }
        let dir = VerifiedDir::strict(self.path.parent()?).ok()?;
        let mut head = dir
            .bounded_head(self.path.file_name()?.to_str()?, HEAD_BYTES)
            .ok()?;
        if head.len() == HEAD_BYTES {
            head.truncate(head.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1));
        }
        let mut session = None;
        for line in head.split(|b| *b == b'\n') {
            if line.is_empty() {
                continue;
            }
            let row = parse(line).ok()?;
            if row["type"] == "session_meta" {
                session = Self::session_meta_id(&row).map(str::to_owned);
            }
        }
        Some(session)
    }

    fn session_meta_id(row: &Value) -> Option<&str> {
        label(&row["payload"]["id"]).or_else(|| label(&row["payload"]["session_id"]))
    }

    fn is_error_row(row: &Value) -> bool {
        row["type"] == "error"
            || row["isApiErrorMessage"] == true
            || (row["type"] == "system" && row["subtype"] == "api_error")
            || has_error_field(row)
            || row["message"]["model"] == SYNTHETIC_MODEL
    }

    fn row_session_matches(&self, row: &Value) -> bool {
        if let Some(session) = row.get("sessionId").filter(|v| !v.is_null()) {
            return session == self.session;
        }
        if let Some(session) = row.get("session_id").filter(|v| !v.is_null()) {
            return session == self.session;
        }
        let payload = &row["payload"];
        if let Some(session) = payload.get("session_id").filter(|v| !v.is_null()) {
            return session == self.session;
        }
        if let Some(thread) = payload.get("thread_id").filter(|v| !v.is_null()) {
            return thread == self.session;
        }
        // Claude rows must always carry an explicit matching session identifier.
        !matches!(row["type"].as_str(), Some("assistant" | "user" | "system"))
    }

    fn records(&self) -> impl Iterator<Item = Value> + '_ {
        self.bytes[self.start..]
            .rsplit(|b| *b == b'\n')
            // The last segment is empty or a row still being flushed.
            .skip(1)
            .filter(|line| !line.is_empty())
            .take(MAX_HISTORY_ROWS)
            .map_while(|line| parse(line).ok())
    }

    // Only Claude has verified Read/tool_result pairs for the surgical guard.
    pub(crate) fn rows(&self) -> impl Iterator<Item = Value> + '_ {
        self.records()
            .filter(|row| row["sessionId"] == self.session && row["isSidechain"] != true)
            .take_while(|row| row["subtype"] != "compact_boundary")
            .filter(|row| row["message"]["model"] != SYNTHETIC_MODEL)
    }

    /// Context size after the newest response, or `None` when a compaction boundary, an
    /// unreadable completed row, or a truncated response start comes first. Counts only the
    /// active session's own rows.
    pub(crate) fn context(&self) -> Option<ContextSample> {
        let (mut unsent_bytes, mut after_error, mut partial_tail) = (0u64, false, false);
        let mut lines = self.bytes[self.start..].rsplit(|b| *b == b'\n').enumerate();
        let mut found: Option<(ContextSample, Option<String>)> = None;

        for (index, line) in &mut lines {
            if line.is_empty() {
                continue;
            }
            let row = match parse(line) {
                Ok(row) => row,
                // An unterminated final segment that fails to parse may be a row mid-flush
                // (e.g. a tool result or API error). Count its bytes and fail closed for
                // headroom proof.
                Err(_) if index == 0 => {
                    partial_tail = true;
                    unsent_bytes = unsent_bytes.saturating_add(line.len() as u64);
                    continue;
                }
                Err(_) => return None,
            };
            match self.usage_row(&row) {
                UsageRow::Usage {
                    tokens,
                    input_tokens,
                    claude,
                    attributed,
                    id,
                    model,
                } => {
                    let sample = ContextSample {
                        tokens,
                        input_tokens,
                        unsent_bytes,
                        claude,
                        attributed,
                        after_error,
                        partial_tail,
                        model,
                    };
                    if !claude {
                        return Some(sample);
                    }
                    found = Some((sample, id));
                    break;
                }
                UsageRow::Boundary => return None,
                UsageRow::ApiError => after_error = true,
                UsageRow::Other => {}
            }
            unsent_bytes = unsent_bytes
                .saturating_add(line.len() as u64)
                .saturating_add(u64::from(index > 0));
        }

        let (mut sample, target_id) = found?;
        let target_id = target_id?;

        // Claude Code can stream multiple assistant rows with the same `message.id` and
        // interleave `user` tool_result rows between them. Scan backward to the first row
        // with that `message.id` and add all non-matching/interleaved bytes in between to
        // `unsent_bytes`. Fail closed if the tail buffer truncated before the response start.
        let mut pending_bytes = 0u64;
        let mut pending_error = false;
        let mut found_start = false;
        for (_, line) in lines {
            if line.is_empty() {
                continue;
            }
            let row = parse(line).ok()?;
            if self.is_claude_message_id(&row, &target_id) {
                sample.unsent_bytes = sample.unsent_bytes.saturating_add(pending_bytes);
                sample.after_error |= pending_error;
                pending_bytes = 0;
                pending_error = false;
                continue;
            }
            if self.is_prior_claude_response(&row, &target_id) {
                found_start = true;
                break;
            }
            match self.usage_row(&row) {
                UsageRow::Boundary => {
                    found_start = true;
                    break;
                }
                UsageRow::ApiError => pending_error = true,
                UsageRow::Usage { .. } | UsageRow::Other => {}
            }
            pending_bytes = pending_bytes
                .saturating_add(line.len() as u64)
                .saturating_add(1);
        }
        if self.truncated && !found_start {
            return None;
        }
        Some(sample)
    }

    fn is_claude_session_assistant(&self, row: &Value) -> bool {
        row["type"] == "assistant"
            && row["sessionId"] == self.session
            && row["isSidechain"] != true
            && row["isApiErrorMessage"] != true
            && row["message"]["model"] != SYNTHETIC_MODEL
            && !has_error_field(row)
    }

    fn is_claude_message_id(&self, row: &Value, id: &str) -> bool {
        self.is_claude_session_assistant(row) && label(&row["message"]["id"]) == Some(id)
    }

    fn is_prior_claude_response(&self, row: &Value, id: &str) -> bool {
        self.is_claude_session_assistant(row)
            && label(&row["message"]["id"]).is_some_and(|other| other != id)
    }

    fn usage_row(&self, row: &Value) -> UsageRow {
        let payload = &row["payload"];
        let has_error = has_error_field(row);
        let other_session = row.get("sessionId").is_some_and(|s| s != self.session);
        let (counts, usage, claude, id, model) = match row["type"].as_str().unwrap_or("") {
            "error" => {
                if other_session || row["isSidechain"] == true {
                    return UsageRow::Other;
                }
                return UsageRow::ApiError;
            }
            "assistant" | "system" => {
                let message = &row["message"];
                if row["isSidechain"] == true {
                    return UsageRow::Other;
                }
                if row["type"] == "system"
                    && (row["subtype"] == "api_error" || has_error)
                    && !other_session
                {
                    return UsageRow::ApiError;
                }
                if row["sessionId"] != self.session {
                    return UsageRow::Other;
                }
                if row["subtype"] == "compact_boundary" {
                    return UsageRow::Boundary;
                }
                if row["isApiErrorMessage"] == true
                    || row["subtype"] == "api_error"
                    || has_error
                    || message["model"] == SYNTHETIC_MODEL
                {
                    return UsageRow::ApiError;
                }
                if row["type"] == "system" {
                    return UsageRow::Other;
                }
                let reply = Reply::claude(message);
                (
                    &message["usage"],
                    reply.map(|r| r.usage),
                    true,
                    reply.map(|r| r.id.to_owned()),
                    reply.map(|r| r.model.to_owned()),
                )
            }
            "session_meta" | "compacted" => return UsageRow::Boundary,
            "event_msg" if payload["type"] == "context_compacted" => return UsageRow::Boundary,
            "event_msg" if payload["type"] == "token_count" && !payload["info"].is_null() => {
                let counts = &payload["info"]["last_token_usage"];
                (counts, codex_usage(counts), false, None, None)
            }
            "token_usage_record" => {
                let session = payload.get("session_id").filter(|v| !v.is_null());
                if session.unwrap_or(&payload["thread_id"]) != self.session {
                    return UsageRow::Boundary;
                }
                (
                    &payload["usage"],
                    codex_usage(&payload["usage"]),
                    false,
                    None,
                    label(&payload["model"]).map(ToOwned::to_owned),
                )
            }
            _ => {
                if has_error && !other_session && row["isSidechain"] != true {
                    return UsageRow::ApiError;
                }
                return UsageRow::Other;
            }
        };
        let output_tokens = if claude {
            let Some(out) = counts["output_tokens"].as_u64() else {
                return UsageRow::Boundary;
            };
            out
        } else {
            counts["output_tokens"].as_u64().unwrap_or(0)
        };
        // Usage that cannot be read must not fall back to an older, smaller reading.
        let Some(usage) = usage else {
            return UsageRow::Boundary;
        };
        let Some(tokens) = usage.input_tokens.checked_add(output_tokens) else {
            return UsageRow::Boundary;
        };
        UsageRow::Usage {
            tokens,
            input_tokens: usage.input_tokens,
            claude,
            // Only a `token_count` event leaves its session out.
            attributed: row["type"] != "event_msg",
            id,
            model,
        }
    }

    pub(crate) fn cache_issue(&self) -> Option<CacheIssue> {
        // Replay in transcript order so a late duplicate cannot become the
        // newest distinct response. Never treat cumulative totals as replies.
        let rows: Vec<_> = self.records().collect();
        let mut replies: Vec<Reply<'_>> = Vec::new();
        let mut seen = HashMap::new();
        for row in rows.iter().rev() {
            let payload = &row["payload"];
            let Some(kind) = row["type"].as_str() else {
                replies.clear();
                continue;
            };
            let reply = match kind {
                "assistant" | "system"
                    if row["sessionId"] == self.session && row["isSidechain"] != true =>
                {
                    if row["subtype"] == "compact_boundary" {
                        replies.clear();
                        continue;
                    }
                    if row["type"] != "assistant" || row["message"]["model"] == SYNTHETIC_MODEL {
                        continue;
                    }
                    Reply::claude(&row["message"])
                }
                "session_meta" | "compacted" => {
                    replies.clear();
                    continue;
                }
                "event_msg" if payload["type"] == "context_compacted" => {
                    replies.clear();
                    continue;
                }
                "event_msg" if payload["type"] == "token_count" && !payload["info"].is_null() => {
                    // A paired snapshot is redundant. Unattributed newer usage
                    // must not leave a stale warning from earlier responses.
                    let last = codex_usage(&payload["info"]["last_token_usage"]);
                    if !replies
                        .last()
                        .is_some_and(|r| r.thread.is_some() && Some(r.usage) == last)
                    {
                        replies.clear();
                    }
                    continue;
                }
                "token_usage_record" => {
                    let session = payload
                        .get("session_id")
                        .filter(|v| !v.is_null())
                        .unwrap_or(&payload["thread_id"]);
                    if session != self.session {
                        replies.clear();
                        continue;
                    }
                    Reply::codex(payload)
                }
                _ => continue,
            };
            let Some(reply) = reply else {
                replies.clear();
                continue;
            };
            let key = (reply.thread, reply.id);
            if let Some(previous) = seen.insert(key, reply) {
                if previous != reply {
                    if reply.thread.is_none() {
                        if let Some(existing) = replies
                            .iter_mut()
                            .find(|r| (r.thread, r.id) == key)
                        {
                            *existing = reply;
                        }
                    } else {
                        replies.clear();
                    }
                }
                continue;
            }
            replies.push(reply);
        }
        let [.., prior, latest] = replies.as_slice() else {
            return None;
        };
        if prior.thread != latest.thread || prior.model != latest.model {
            return None;
        }
        latest.usage.issue_after(prior.usage)
    }
}

enum UsageRow {
    Usage {
        tokens: u64,
        input_tokens: u64,
        claude: bool,
        attributed: bool,
        id: Option<String>,
        model: Option<String>,
    },
    Boundary,
    ApiError,
    Other,
}

/// Newest context measurement in a transcript.
#[derive(Clone, Debug)]
pub(crate) struct ContextSample {
    /// Prompt tokens, including cache reads and writes, plus the response.
    pub(crate) tokens: u64,
    /// Prompt input tokens (including cache reads and writes), excluding response output tokens.
    pub(crate) input_tokens: u64,
    /// Transcript bytes written after or interleaved inside that response.
    pub(crate) unsent_bytes: u64,
    /// Measured from Claude Code rows.
    pub(crate) claude: bool,
    /// The usage row itself names the active session.
    pub(crate) attributed: bool,
    /// An API error followed the response.
    pub(crate) after_error: bool,
    /// The transcript ended with an unparseable/mid-flush partial line.
    pub(crate) partial_tail: bool,
    /// Model identifier from the sampled response, when present.
    pub(crate) model: Option<String>,
}

fn has_error_field(row: &Value) -> bool {
    row.get("error")
        .is_some_and(|v| !v.is_null() && *v != Value::Bool(false))
}

#[derive(Clone, Copy, PartialEq)]
struct Reply<'a> {
    // None distinguishes Claude messages from Codex response identities.
    thread: Option<&'a str>,
    id: &'a str,
    model: &'a str,
    usage: PromptUsage,
}

fn label(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

fn codex_usage(counts: &Value) -> Option<PromptUsage> {
    // Codex input already includes cache reads and writes.
    let input_tokens = counts["input_tokens"].as_u64()?;
    let cached_tokens = counts["cached_input_tokens"].as_u64()?;
    let uncached = input_tokens.checked_sub(cached_tokens)?;
    if let Some(write) = counts.get("cache_write_input_tokens") {
        uncached.checked_sub(write.as_u64()?)?;
    }
    Some(PromptUsage {
        input_tokens,
        cached_tokens,
    })
}

impl<'a> Reply<'a> {
    fn claude(message: &'a Value) -> Option<Self> {
        let counts = &message["usage"];
        let cached_tokens = counts["cache_read_input_tokens"].as_u64()?;
        let input_tokens = counts["input_tokens"]
            .as_u64()?
            .checked_add(counts["cache_creation_input_tokens"].as_u64()?)?
            .checked_add(cached_tokens)?;
        Some(Self {
            thread: None,
            id: label(&message["id"])?,
            model: label(&message["model"])?,
            usage: PromptUsage {
                input_tokens,
                cached_tokens,
            },
        })
    }

    fn codex(payload: &'a Value) -> Option<Self> {
        Some(Self {
            thread: Some(label(&payload["thread_id"])?),
            id: label(&payload["response_id"])?,
            model: label(&payload["model"])?,
            usage: codex_usage(&payload["usage"])?,
        })
    }
}
