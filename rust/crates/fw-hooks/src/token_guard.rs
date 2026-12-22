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

/// Visit the active session newest first. A damaged record or a
/// compaction boundary ends the evidence window rather than joining two runs.
pub(crate) struct History<'a> {
    session: &'a str,
    bytes: Vec<u8>,
    start: usize,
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
        let start = if size > bytes.len() as u64 {
            bytes.iter().position(|b| *b == b'\n')? + 1
        } else {
            0
        };
        Some(Self {
            session,
            bytes,
            start,
        })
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

    /// Context size after the newest response, or `None` when a compaction boundary or an
    /// unreadable row comes first. Counts only the active session's own rows.
    pub(crate) fn context(&self) -> Option<ContextSample> {
        let (mut unsent_bytes, mut after_error) = (0, false);
        let lines = self.bytes[self.start..].rsplit(|b| *b == b'\n');
        for (index, line) in lines.enumerate() {
            // The newest segment is empty or a row still being flushed.
            if index > 0 && !line.is_empty() {
                match self.usage_row(&parse(line).ok()?) {
                    UsageRow::Usage { tokens, claude } => {
                        return Some(ContextSample {
                            tokens,
                            unsent_bytes,
                            claude,
                            after_error,
                        });
                    }
                    UsageRow::Boundary => return None,
                    UsageRow::ApiError => after_error = true,
                    UsageRow::Other => {}
                }
            }
            unsent_bytes += line.len() as u64 + 1;
        }
        None
    }

    fn usage_row(&self, row: &Value) -> UsageRow {
        let payload = &row["payload"];
        let (counts, usage, claude) = match row["type"].as_str().unwrap_or("") {
            "assistant" | "system" => {
                let message = &row["message"];
                if row["sessionId"] != self.session || row["isSidechain"] == true {
                    return UsageRow::Other;
                }
                if row["subtype"] == "compact_boundary" {
                    return UsageRow::Boundary;
                }
                if row["isApiErrorMessage"] == true || message["model"] == SYNTHETIC_MODEL {
                    return UsageRow::ApiError;
                }
                if row["type"] == "system" {
                    return UsageRow::Other;
                }
                let usage = Reply::claude(message).map(|reply| reply.usage);
                (&message["usage"], usage, true)
            }
            "session_meta" | "compacted" => return UsageRow::Boundary,
            "event_msg" if payload["type"] == "context_compacted" => return UsageRow::Boundary,
            "event_msg" if payload["type"] == "token_count" && !payload["info"].is_null() => {
                let counts = &payload["info"]["last_token_usage"];
                (counts, codex_usage(counts), false)
            }
            "token_usage_record" => {
                let session = payload.get("session_id").filter(|v| !v.is_null());
                if session.unwrap_or(&payload["thread_id"]) != self.session {
                    return UsageRow::Boundary;
                }
                (&payload["usage"], codex_usage(&payload["usage"]), false)
            }
            _ => return UsageRow::Other,
        };
        // Usage that cannot be read must not fall back to an older, smaller reading.
        usage.map_or(UsageRow::Boundary, |usage| UsageRow::Usage {
            tokens: usage
                .input_tokens
                .saturating_add(counts["output_tokens"].as_u64().unwrap_or(0)),
            claude,
        })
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
    Usage { tokens: u64, claude: bool },
    Boundary,
    ApiError,
    Other,
}

/// Newest context measurement in a transcript.
#[derive(Clone, Copy)]
pub(crate) struct ContextSample {
    /// Prompt tokens, including cache reads and writes, plus the response.
    pub(crate) tokens: u64,
    /// Transcript bytes written after that response.
    pub(crate) unsent_bytes: u64,
    /// Measured from Claude Code rows.
    pub(crate) claude: bool,
    /// An API error followed the response.
    pub(crate) after_error: bool,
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
