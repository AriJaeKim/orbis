//! Numeric projection of explicitly supplied Claude transcripts and Codex rollouts.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::io::read_line;
use crate::meter::iso_time;

mod prompt;
use prompt::Evidence;
pub use prompt::PromptCacheSummary;

const MAX_ID_BYTES: usize = 512;
pub(crate) const MAX_RECORD_BYTES: usize = 4_000_000;
/// Read buffer capacity for streaming JSONL ledger files (128 KiB).
pub(crate) const LEDGER_READ_BUFFER_BYTES: usize = 128 * 1024;

/// Lowest byte allowed unescaped inside RFC 8259 JSON text (excluding `\t`, `\r`, `\n`).
const JSON_MIN_UNESCAPED_BYTE: u8 = b' ';
/// Unicode escape prefix; lines containing `\u` bypass the literal pre-filter so
/// escaped field names or type values are still parsed by `serde_json`.
const JSON_UNICODE_ESCAPE_MARKER: &str = "\\u";

const CLAUDE_ASSISTANT_MARKER: &str = "\"assistant\"";
const CLAUDE_COMPACTION: &str = "\"compact_boundary\"";
const CODEX_BOUNDARIES: [&str; 3] = ["\"session_meta\"", "\"compacted\"", "\"context_compacted\""];

const CODEX_TOKEN_PREFIX: &str = "\"token_";
const CODEX_TURN_PREFIX: &str = "\"turn_";
const CODEX_TASK_PREFIX: &str = "\"task_";

const CODEX_TOKEN_MARKERS: [&str; 2] = ["\"token_usage_record\"", "\"token_count\""];
const CODEX_TURN_MARKERS: [&str; 4] = [
    "\"turn_context\"",
    "\"turn_started\"",
    "\"turn_complete\"",
    "\"turn_aborted\"",
];
const CODEX_TASK_MARKERS: [&str; 2] = ["\"task_started\"", "\"task_complete\""];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerFormat {
    Codex,
    Claude,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageSource {
    CodexResponse,
    CodexLegacy,
    ClaudeMessage,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCounts {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
}

impl TokenCounts {
    /// Uncached input, cache read, cache write, non-reasoning output, reasoning.
    pub fn components(self) -> [u64; 5] {
        [
            self.input,
            self.cache_read,
            self.cache_write,
            self.output,
            self.reasoning,
        ]
    }

    pub fn total(self) -> Option<u64> {
        self.components().into_iter().try_fold(0, u64::checked_add)
    }

    fn checked_add(self, other: Self) -> Option<Self> {
        Some(Self {
            input: self.input.checked_add(other.input)?,
            cache_read: self.cache_read.checked_add(other.cache_read)?,
            cache_write: self.cache_write.checked_add(other.cache_write)?,
            output: self.output.checked_add(other.output)?,
            reasoning: self.reasoning.checked_add(other.reasoning)?,
        })
    }

    fn checked_sub(self, other: Self) -> Option<Self> {
        Some(Self {
            input: self.input.checked_sub(other.input)?,
            cache_read: self.cache_read.checked_sub(other.cache_read)?,
            cache_write: self.cache_write.checked_sub(other.cache_write)?,
            output: self.output.checked_sub(other.output)?,
            reasoning: self.reasoning.checked_sub(other.reasoning)?,
        })
    }

    fn component_max(self, other: Self) -> Self {
        // Output and reasoning split one billed total, which must not count twice.
        let billed = (self.output + self.reasoning).max(other.output + other.reasoning);
        let reasoning = self.reasoning.max(other.reasoning);
        Self {
            input: self.input.max(other.input),
            cache_read: self.cache_read.max(other.cache_read),
            cache_write: self.cache_write.max(other.cache_write),
            output: billed - reasoning,
            reasoning,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UsageEntry {
    pub source: UsageSource,
    pub model: Option<String>,
    pub observed_at: Option<f64>,
    pub tokens: TokenCounts,
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Ledger {
    entries: Vec<UsageEntry>,
    tokens: TokenCounts,
    #[serde(skip)]
    prompt_cache: Option<PromptCacheSummary>,
}

impl Ledger {
    pub fn entries(&self) -> &[UsageEntry] {
        &self.entries
    }

    pub fn tokens(&self) -> TokenCounts {
        self.tokens
    }

    /// None until two consecutive responses have comparable, explicit counts.
    /// Separate from the serialized ledger to preserve its wire format.
    pub fn prompt_cache(&self) -> Option<PromptCacheSummary> {
        self.prompt_cache
    }

    /// Estimates USD using an exact model lookup supplied by the caller.
    /// Prices are USD per million tokens in `TokenCounts::components()` order.
    /// Returns `None` when any usage is unpriced or any price or result is invalid.
    pub fn estimated_usd(&self, mut price: impl FnMut(&str) -> Option<[f64; 5]>) -> Option<f64> {
        self.entries.iter().try_fold(0.0, |total, entry| {
            let prices = price(entry.model.as_deref()?)?;
            let mut next = total;
            for (count, usd_per_million) in entry.tokens.components().into_iter().zip(prices) {
                if !usd_per_million.is_finite() || usd_per_million < 0.0 {
                    return None;
                }
                next += count as f64 / 1_000_000.0 * usd_per_million;
            }
            next.is_finite().then_some(next)
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LedgerError {
    Unavailable,
    InvalidRecord,
    ConflictingResponse,
    Overflow,
}

impl std::fmt::Display for LedgerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "ledger unavailable",
            Self::InvalidRecord => "invalid ledger record",
            Self::ConflictingResponse => "conflicting response usage",
            Self::Overflow => "ledger token count overflow",
        })
    }
}

impl std::error::Error for LedgerError {}

pub fn read_ledger_file(path: &Path, format: LedgerFormat) -> Result<Ledger, LedgerError> {
    let file = std::fs::File::open(path).map_err(|_| LedgerError::Unavailable)?;
    read_ledger(
        BufReader::with_capacity(LEDGER_READ_BUFFER_BYTES, file),
        format,
    )
}

/// Projects one ordered transcript. Read one logical rollout at a time.
/// Relevant invalid or truncated input produces an error instead of a partial total.
pub fn read_ledger(mut reader: impl BufRead, format: LedgerFormat) -> Result<Ledger, LedgerError> {
    let mut first = true;
    let mut line = Vec::new();
    let mut state = LedgerReader::default();
    loop {
        let n = read_line(&mut reader, &mut line, MAX_RECORD_BYTES).map_err(line_error)?;
        if n == 0 {
            break;
        }
        let bytes = if first { strip_bom(&line) } else { &line };
        first = false;
        state.feed(bytes, format)?;
    }
    state.into_ledger()
}

pub(crate) fn line_error(error: std::io::Error) -> LedgerError {
    if error.kind() == std::io::ErrorKind::InvalidData {
        LedgerError::InvalidRecord
    } else {
        LedgerError::Unavailable
    }
}

pub(crate) fn strip_bom(line: &[u8]) -> &[u8] {
    line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line)
}

fn total_tokens(entries: &[UsageEntry]) -> Result<TokenCounts, LedgerError> {
    let tokens = entries
        .iter()
        .try_fold(TokenCounts::default(), |total, entry| {
            total.checked_add(entry.tokens).ok_or(LedgerError::Overflow)
        })?;
    tokens.total().ok_or(LedgerError::Overflow)?;
    Ok(tokens)
}

#[derive(Deserialize)]
struct Row<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    payload: Option<&'a RawValue>,
    #[serde(borrow)]
    message: Option<&'a RawValue>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    #[serde(rename = "sessionId")]
    session: Option<String>,
    #[serde(rename = "isSidechain", default)]
    sidechain: bool,
    subtype: Option<String>,
    #[serde(borrow)]
    timestamp: Option<&'a RawValue>,
}

impl Row<'_> {
    fn timestamp(&self) -> Result<Option<f64>, LedgerError> {
        self.timestamp
            .map(|raw| {
                parse::<String>(raw)
                    .ok()
                    .as_deref()
                    .and_then(iso_time)
                    .ok_or(LedgerError::InvalidRecord)
            })
            .transpose()
    }
}

fn parse<'a, T: Deserialize<'a>>(raw: &'a RawValue) -> Result<T, LedgerError> {
    serde_json::from_str(raw.get()).map_err(|_| LedgerError::InvalidRecord)
}

fn model_label(value: Option<String>) -> Option<String> {
    value.filter(|s| {
        s.len() <= 128
            && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && s.bytes().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'/' | b'@' | b'-')
            })
    })
}

// Preserve the ledger's zero default for absent categories, but never use an
// omitted count as measured evidence. Present values must still be integers.
fn reported<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    u64::deserialize(d).map(Some)
}

#[derive(Deserialize)]
struct CodexUsage {
    input_tokens: u64,
    #[serde(default, deserialize_with = "reported")]
    cached_input_tokens: Option<u64>,
    #[serde(default)]
    cache_write_input_tokens: u64,
    output_tokens: u64,
    #[serde(default)]
    reasoning_output_tokens: u64,
    // Some legacy snapshots contain context-only estimates.
    #[serde(rename = "total_tokens")]
    _total_tokens: Option<u64>,
}

impl CodexUsage {
    fn tokens(self) -> Result<TokenCounts, LedgerError> {
        let input = self
            .input_tokens
            .checked_sub(self.cached_input_tokens.unwrap_or_default())
            .and_then(|value| value.checked_sub(self.cache_write_input_tokens))
            .ok_or(LedgerError::InvalidRecord)?;
        let output = self
            .output_tokens
            .checked_sub(self.reasoning_output_tokens)
            .ok_or(LedgerError::InvalidRecord)?;
        Ok(TokenCounts {
            input,
            cache_read: self.cached_input_tokens.unwrap_or_default(),
            cache_write: self.cache_write_input_tokens,
            output,
            reasoning: self.reasoning_output_tokens,
        })
    }
}

#[derive(Deserialize)]
struct CodexResponse {
    thread_id: String,
    session_id: Option<String>,
    response_id: String,
    model: Option<String>,
    usage: CodexUsage,
}

#[derive(Deserialize)]
struct CodexContext {
    model: Option<String>,
}

#[derive(Deserialize)]
struct CodexEvent<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    info: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct LegacyUsage {
    last_token_usage: CodexUsage,
    total_token_usage: CodexUsage,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    id: Option<String>,
    model: Option<String>,
    usage: Option<ClaudeUsage>,
}

#[derive(Deserialize)]
struct ClaudeUsage {
    input_tokens: u64,
    #[serde(default, deserialize_with = "reported")]
    cache_read_input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "reported")]
    cache_creation_input_tokens: Option<u64>,
    output_tokens: u64,
    output_tokens_details: Option<ClaudeOutputDetails>,
}

#[derive(Deserialize)]
struct ClaudeOutputDetails {
    thinking_tokens: Option<u64>,
}

/// Serializable form of [`LedgerReader`], persisted by the incremental scan cache.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ReaderSnapshot {
    #[serde(default)]
    evidence: Evidence,
    entries: Vec<UsageEntry>,
    identities: Vec<(String, String, usize)>,
    context_model: Option<String>,
    legacy_total: Option<TokenCounts>,
    pending_responses: TokenCounts,
    last_response: Option<TokenCounts>,
}

/// Streaming projection state. Feeding the same lines in the same order always
/// yields the same ledger, whether in one pass or resumed from a snapshot.
#[derive(Clone, Debug, Default)]
pub(crate) struct LedgerReader {
    evidence: Evidence,
    entries: Vec<UsageEntry>,
    by_identity: HashMap<(String, String), usize>,
    context_model: Option<String>,
    legacy_total: Option<TokenCounts>,
    pending_responses: TokenCounts,
    last_response: Option<TokenCounts>,
}

impl LedgerReader {
    /// Projects one record. Whitespace-only lines are ignored.
    pub(crate) fn feed(&mut self, bytes: &[u8], format: LedgerFormat) -> Result<(), LedgerError> {
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(());
        }
        if can_skip_line(bytes, format) {
            return Ok(());
        }
        self.feed_json(bytes, format)
    }

    fn feed_json(&mut self, bytes: &[u8], format: LedgerFormat) -> Result<(), LedgerError> {
        let row: Row<'_> = serde_json::from_slice(bytes).map_err(|_| LedgerError::InvalidRecord)?;
        match format {
            LedgerFormat::Codex => self.codex(row),
            LedgerFormat::Claude => self.claude(row),
        }
    }

    /// The ledger for everything fed so far; the reader stays usable.
    pub(crate) fn ledger(&self) -> Result<Ledger, LedgerError> {
        Ok(Ledger {
            tokens: total_tokens(&self.entries)?,
            prompt_cache: self.evidence.summary(&self.entries),
            entries: self.entries.clone(),
        })
    }

    fn into_ledger(self) -> Result<Ledger, LedgerError> {
        Ok(Ledger {
            tokens: total_tokens(&self.entries)?,
            prompt_cache: self.evidence.summary(&self.entries),
            entries: self.entries,
        })
    }

    pub(crate) fn snapshot(&self) -> ReaderSnapshot {
        let mut identities: Vec<_> = self
            .by_identity
            .iter()
            .map(|((first, second), &index)| (first.clone(), second.clone(), index))
            .collect();
        identities.sort_by_key(|entry| entry.2);
        ReaderSnapshot {
            evidence: self.evidence.clone(),
            entries: self.entries.clone(),
            identities,
            context_model: self.context_model.clone(),
            legacy_total: self.legacy_total,
            pending_responses: self.pending_responses,
            last_response: self.last_response,
        }
    }

    /// Rebuilds a reader from untrusted cached state. Returns `None` unless every
    /// field is one the reader itself could have produced.
    pub(crate) fn restore(snapshot: ReaderSnapshot) -> Option<Self> {
        let valid_label = |model: &Option<String>| model_label(model.clone()) == *model;
        let entries_ok = snapshot
            .entries
            .iter()
            .all(|entry| valid_label(&entry.model) && entry.observed_at.is_none_or(f64::is_finite));
        // Pre-evidence snapshots require a rescan to recover omitted counts.
        if !entries_ok
            || !valid_label(&snapshot.context_model)
            || !snapshot.evidence.valid(snapshot.entries.len())
        {
            return None;
        }
        total_tokens(&snapshot.entries).ok()?;
        let mut by_identity = HashMap::with_capacity(snapshot.identities.len());
        let mut used = vec![false; snapshot.entries.len()];
        for (first, second, index) in snapshot.identities {
            let id = identity(first, second).ok()?;
            let slot = used.get_mut(index)?;
            if std::mem::replace(slot, true) || by_identity.insert(id, index).is_some() {
                return None;
            }
        }
        Some(Self {
            evidence: snapshot.evidence,
            entries: snapshot.entries,
            by_identity,
            context_model: snapshot.context_model,
            legacy_total: snapshot.legacy_total,
            pending_responses: snapshot.pending_responses,
            last_response: snapshot.last_response,
        })
    }

    fn codex(&mut self, row: Row<'_>) -> Result<(), LedgerError> {
        if row.kind == "session_meta" {
            self.evidence.session_boundary();
            return Ok(());
        }
        if row.kind == "compacted" {
            self.evidence.interrupt();
            return Ok(());
        }
        let Some(payload) = row.payload else {
            return if matches!(
                row.kind,
                "token_usage_record" | "turn_context" | "event_msg"
            ) {
                Err(LedgerError::InvalidRecord)
            } else {
                Ok(())
            };
        };
        match row.kind {
            "token_usage_record" => self.codex_response(parse(payload)?, row.timestamp()?),
            "turn_context" => {
                let context: CodexContext = parse(payload)?;
                let model = model_label(context.model);
                if self.context_model.is_some() && self.context_model != model {
                    self.evidence.interrupt();
                }
                self.context_model = model;
                self.clear_pending();
                Ok(())
            }
            "event_msg" => {
                let event: CodexEvent<'_> = parse(payload)?;
                match (event.kind, event.info) {
                    ("context_compacted", _) => {
                        self.evidence.interrupt();
                        Ok(())
                    }
                    ("token_count", Some(info)) => {
                        self.codex_legacy(parse(info)?, row.timestamp()?)
                    }
                    (
                        "turn_started" | "turn_complete" | "task_started" | "task_complete"
                        | "turn_aborted",
                        _,
                    ) => {
                        self.clear_pending();
                        Ok(())
                    }
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    fn codex_response(
        &mut self,
        response: CodexResponse,
        observed_at: Option<f64>,
    ) -> Result<(), LedgerError> {
        let id = identity(response.thread_id, response.response_id)?;
        let model = model_label(response.model);
        let known = response.usage.cached_input_tokens.is_some();
        let tokens = response.usage.tokens()?;
        if let Some(&index) = self.by_identity.get(&id) {
            let existing = &mut self.entries[index];
            if existing.tokens != tokens
                || matches!((&existing.model, &model), (Some(a), Some(b)) if a != b)
            {
                return Err(LedgerError::ConflictingResponse);
            }
            if existing.model.is_none() {
                existing.model = model;
            }
            self.evidence.merge(index, known);
            return Ok(());
        }
        if tokens == TokenCounts::default() {
            self.evidence.interrupt();
            return Ok(());
        }
        self.evidence
            .record(Some(&id.0), response.session_id, known);
        self.by_identity.insert(id, self.entries.len());
        self.pending_responses = self
            .pending_responses
            .checked_add(tokens)
            .ok_or(LedgerError::Overflow)?;
        self.last_response = Some(tokens);
        self.entries.push(UsageEntry {
            source: UsageSource::CodexResponse,
            model,
            observed_at,
            tokens,
        });
        Ok(())
    }

    fn codex_legacy(
        &mut self,
        legacy: LegacyUsage,
        observed_at: Option<f64>,
    ) -> Result<(), LedgerError> {
        let known = legacy.last_token_usage.cached_input_tokens.is_some();
        let total = legacy.total_token_usage.tokens()?;
        let last = legacy.last_token_usage.tokens()?;
        let previous = self.legacy_total.replace(total);
        // Quota-only updates can repeat the last observed usage snapshot.
        if previous == Some(total) {
            return Ok(());
        }
        let delta = previous.and_then(|previous| total.checked_sub(previous));

        // Codex persists the response before its paired legacy TokenCount.
        // A cumulative delta can also cover several responses between snapshots.
        // Only suppress a legacy count with matching evidence since the last snapshot.
        let covered = self.last_response.is_some()
            && (delta == Some(self.pending_responses)
                || last == self.pending_responses
                || self.last_response == Some(last));
        self.clear_pending();
        if !covered {
            // A reset or a gap in cumulative usage cannot prove adjacency.
            if previous.is_some() && delta != Some(last) {
                self.evidence.interrupt();
            }
            if last == TokenCounts::default() {
                self.evidence.interrupt();
                return Ok(());
            }
            self.evidence.record_current(known);
            self.entries.push(UsageEntry {
                source: UsageSource::CodexLegacy,
                model: self.context_model.clone(),
                observed_at,
                tokens: last,
            });
        }
        Ok(())
    }

    fn clear_pending(&mut self) {
        self.pending_responses = TokenCounts::default();
        self.last_response = None;
    }

    fn claude(&mut self, row: Row<'_>) -> Result<(), LedgerError> {
        if !row.sidechain && row.subtype.as_deref() == Some("compact_boundary") {
            self.evidence.interrupt();
        }
        let Some(message) = row.message.filter(|_| row.kind == "assistant") else {
            return Ok(());
        };
        let message: ClaudeMessage = parse(message)?;
        let Some(usage) = message.usage else {
            if !row.sidechain {
                self.evidence.interrupt();
            }
            return Ok(());
        };
        let known = !row.sidechain
            && usage.cache_read_input_tokens.is_some()
            && usage.cache_creation_input_tokens.is_some();
        // Claude counts thinking inside `output_tokens`; the categories here are disjoint.
        let reasoning = usage
            .output_tokens_details
            .and_then(|details| details.thinking_tokens)
            .unwrap_or_default();
        let tokens = TokenCounts {
            input: usage.input_tokens,
            cache_read: usage.cache_read_input_tokens.unwrap_or_default(),
            cache_write: usage.cache_creation_input_tokens.unwrap_or_default(),
            output: usage
                .output_tokens
                .checked_sub(reasoning)
                .ok_or(LedgerError::InvalidRecord)?,
            reasoning,
        };
        if tokens == TokenCounts::default() {
            self.evidence.interrupt();
            return Ok(());
        }
        let observed_at = row.timestamp()?;
        let id = identity(
            row.request_id.ok_or(LedgerError::InvalidRecord)?,
            message.id.ok_or(LedgerError::InvalidRecord)?,
        )?;
        let model = model_label(message.model);
        if let Some(&index) = self.by_identity.get(&id) {
            let entry = &mut self.entries[index];
            if matches!((&entry.model, &model), (Some(a), Some(b)) if a != b) {
                return Err(LedgerError::ConflictingResponse);
            }
            entry.tokens = entry.tokens.component_max(tokens);
            entry.observed_at = match (entry.observed_at, observed_at) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            if entry.model.is_none() {
                entry.model = model;
            }
            self.evidence.merge(index, known);
        } else {
            self.evidence.record(None, row.session, known);
            self.by_identity.insert(id, self.entries.len());
            self.entries.push(UsageEntry {
                source: UsageSource::ClaudeMessage,
                model,
                observed_at,
                tokens,
            });
        }
        Ok(())
    }
}

fn trim_json_whitespace(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if matches!(first, b' ' | b'\t' | b'\r' | b'\n') {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if matches!(last, b' ' | b'\t' | b'\r' | b'\n') {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// Fast byte/substring pre-filter that skips well-framed JSON object lines
/// which cannot carry usage or turn-boundary state for `format`.
/// Truncated, non-object, control-byte-bearing, invalid UTF-8, or `\u`-escaped
/// lines always return `false` so `serde_json` validates or parses them.
pub(crate) fn can_skip_line(bytes: &[u8], format: LedgerFormat) -> bool {
    let trimmed = trim_json_whitespace(bytes);
    if trimmed.first() != Some(&b'{') || trimmed.last() != Some(&b'}') {
        return false;
    }
    if trimmed
        .iter()
        .any(|&b| b < JSON_MIN_UNESCAPED_BYTE && !matches!(b, b'\t' | b'\r' | b'\n'))
    {
        return false;
    }
    let Ok(text) = std::str::from_utf8(trimmed) else {
        return false;
    };
    !may_be_relevant_row(text, format)
}

fn may_be_relevant_row(text: &str, format: LedgerFormat) -> bool {
    match format {
        LedgerFormat::Claude => {
            text.contains(CLAUDE_ASSISTANT_MARKER)
                || text.contains(CLAUDE_COMPACTION)
                || text.contains(JSON_UNICODE_ESCAPE_MARKER)
        }
        LedgerFormat::Codex => {
            (text.contains(CODEX_TOKEN_PREFIX)
                && CODEX_TOKEN_MARKERS.iter().any(|m| text.contains(m)))
                || (text.contains(CODEX_TURN_PREFIX)
                    && CODEX_TURN_MARKERS.iter().any(|m| text.contains(m)))
                || (text.contains(CODEX_TASK_PREFIX)
                    && CODEX_TASK_MARKERS.iter().any(|m| text.contains(m)))
                || CODEX_BOUNDARIES.iter().any(|m| text.contains(m))
                || text.contains(JSON_UNICODE_ESCAPE_MARKER)
        }
    }
}

fn valid_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= MAX_ID_BYTES
}

fn identity(first: String, second: String) -> Result<(String, String), LedgerError> {
    if !valid_id(&first) || !valid_id(&second) {
        return Err(LedgerError::InvalidRecord);
    }
    Ok((first, second))
}

#[cfg(test)]
mod thinking_tests {
    #[test]
    fn claude_thinking_is_reasoning_and_counted_once() {
        let row = r#"{"type":"assistant","sessionId":"s","requestId":"r","message":{"id":"m",
"model":"x","usage":{"input_tokens":1,"output_tokens":100,
"output_tokens_details":{"thinking_tokens":74}}}}"#
            .replace('\n', "");
        let ledger = super::read_ledger(row.as_bytes(), super::LedgerFormat::Claude).unwrap();
        assert_eq!(ledger.tokens().components(), [1, 0, 0, 26, 74]);
        let over = row.replace("74", "101");
        assert!(super::read_ledger(over.as_bytes(), super::LedgerFormat::Claude).is_err());
    }
}

#[cfg(test)]
#[path = "ledger_tests.rs"]
mod tests;
