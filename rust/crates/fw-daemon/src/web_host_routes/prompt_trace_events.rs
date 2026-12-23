//! Streaming prompt trace events and their constructors.

use super::*;

/// Bounded, secret-redacted streaming execution trace event emitted during a prompt turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptTraceEvent {
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub status: String,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag_engine: Option<String>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub(super) execution: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag_hits: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag_latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag_reason: Option<String>,
}

impl PromptTraceEvent {
    /// Identify the tool call an event belongs to. `source` is the provider's own
    /// block, whose plain `id` names the call unless a result points at one.
    pub(super) fn with_tool(mut self, source: &Map<String, Value>, name: Option<&str>) -> Self {
        self.tool_call_id = ["tool_call_id", "tool_use_id", "call_id", "id"]
            .iter()
            .find_map(|key| source.get(*key)?.as_str().filter(|id| !id.is_empty()))
            .map(str::to_owned);
        self.tool_name = name.map(str::to_owned);
        self
    }

    /// As [`Self::with_tool`]. AGY can omit ids, so its step index stands in for one.
    pub(super) fn with_agy_tool(self, step: &Map<String, Value>, name: Option<&str>) -> Self {
        let mut event = self.with_tool(step, name);
        event.tool_call_id = event.tool_call_id.or_else(|| {
            let index = step.get("step_index")?.as_u64()?;
            Some(format!("agy-step-{index}"))
        });
        event
    }

    pub(super) fn with_execution(mut self, data: Value) -> Self {
        let mut fields = Map::new();
        for key in ["provider", "model", "effort"] {
            if let Some(value) = data.get(key).and_then(Value::as_str).map(str::trim)
                && !value.is_empty()
            {
                fields.insert(key.into(), Value::String(bound_redacted_text(value, MAX_TRACE_TITLE_CHARS)));
            }
        }
        if let Some(usage) = data.get("usage").and_then(Value::as_object).filter(|u| !u.is_empty()) {
            fields.insert("usage".into(), Value::Object(usage.clone()));
        }
        self.execution = (!fields.is_empty()).then_some(Value::Object(fields));
        self
    }

    /// Construct a bounded, secret-redacted trace event with allowlisted `kind` and `status`.
    #[must_use]
    pub fn new(kind: &str, title: &str, detail: &str, status: &str, elapsed_ms: u64) -> Self {
        let norm_kind = match kind {
            "thinking" | "tool_call" | "tool_result" | "delta" | "status" | "rag" | "done"
            | "error" => kind,
            _ => "status",
        };
        let norm_status = match status {
            "running" | "ok" | "error" => status,
            _ => "running",
        };
        let clean_title: String = title
            .chars()
            .map(|c| if matches!(c, '\r' | '\n' | '\t') { ' ' } else { c })
            .collect();
        Self {
            kind: norm_kind.to_owned(),
            title: bound_redacted_text(clean_title.trim(), MAX_TRACE_TITLE_CHARS),
            detail: bound_redacted_text(detail, MAX_TRACE_DETAIL_CHARS),
            status: norm_status.to_owned(),
            elapsed_ms,
            tool_call_id: None,
            tool_name: None,
            execution: None,
            rag_engine: None,
            rag_hits: None,
            rag_latency_ms: None,
            rag_status: None,
            rag_reason: None,
        }
    }

    /// Construct a structured pre-execution RAG trace event for UI Console and Orbis 3D Trace Orbit.
    #[must_use]
    pub fn from_rag_trace(record: &RagTraceRecord) -> Self {
        let title = format!(
            "RAG: {} ({} hits, {}ms)",
            record.rag_engine, record.rag_hits, record.rag_latency_ms
        );
        let detail = format!(
            "reason={} status={} engine={} hits={} latency_ms={} bytes={}",
            record.rag_reason,
            record.rag_status,
            record.rag_engine,
            record.rag_hits,
            record.rag_latency_ms,
            record.injected_bytes
        );
        let mut ev = Self::new(
            RAG_TRACE_EVENT_KIND,
            &title,
            &detail,
            "ok",
            record.rag_latency_ms,
        );
        ev.rag_engine = Some(bound_redacted_text(&record.rag_engine, MAX_TRACE_TITLE_CHARS));
        ev.rag_hits = Some(record.rag_hits);
        ev.rag_latency_ms = Some(record.rag_latency_ms);
        ev.rag_reason = Some(bound_redacted_text(&record.rag_reason, MAX_TRACE_TITLE_CHARS));
        ev.rag_status = Some(bound_redacted_text(&record.rag_status, MAX_TRACE_TITLE_CHARS));
        ev
    }

    pub(super) fn normalized(self) -> Self {
        let mut base = Self::new(
            &self.kind,
            &self.title,
            &self.detail,
            &self.status,
            self.elapsed_ms,
        );
        if let Some(fields) = self.execution {
            base = base.with_execution(fields);
        }
        base.tool_call_id = self.tool_call_id.map(|id| bound_redacted_text(&id, MAX_TRACE_TITLE_CHARS));
        base.tool_name = self.tool_name.map(|name| bound_redacted_text(&name, MAX_TRACE_TITLE_CHARS));
        base.rag_engine = self
            .rag_engine
            .map(|v| bound_redacted_text(&v, MAX_TRACE_TITLE_CHARS));
        base.rag_hits = self.rag_hits;
        base.rag_latency_ms = self.rag_latency_ms;
        base.rag_reason = self.rag_reason.map(|v| bound_redacted_text(&v, MAX_TRACE_TITLE_CHARS));
        base.rag_status = self
            .rag_status
            .map(|v| bound_redacted_text(&v, MAX_TRACE_TITLE_CHARS));
        base
    }
}

/// Redacted, bounded record of one provider/model execution attempt in a prompt trace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PromptAttemptRecord {
    pub attempt: usize,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub status: &'static str,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    pub elapsed_ms: u64,
}

/// One bounded, secret-redacted retrieved context item exposed in `rag_trace.items`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagTraceItem {
    pub source: String,
    pub kind: String,
    pub path_or_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub snippet: String,
}

/// Full redacted, bounded RAG retrieval trace attached to chat turn responses and turn metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagTracePayload {
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub retrieval_receipt: crate::dynamic_rag::RetrievalReceipt,
    pub engine: String,
    pub status: String,
    pub hits: usize,
    #[serde(default, skip_serializing_if = "RagStageTimings::is_empty")]
    pub stage_timings: RagStageTimings,
    pub latency_ms: u64,
    pub injected_bytes: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<RagTraceItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retrieved_context: Option<String>,
}

pub(super) fn scrub_and_bound_chars(raw: &str, max_chars: usize) -> String {
    let scrubbed = scrub_for_export(raw, None);
    bound_redacted_text(scrubbed.trim(), max_chars)
}

pub(super) fn extract_redacted_rag_context_preview(
    pre_rag_len: usize,
    post_rag_prompt: &str,
) -> Option<String> {
    if post_rag_prompt.len() <= pre_rag_len || !post_rag_prompt.is_char_boundary(pre_rag_len) {
        return None;
    }
    let suffix = &post_rag_prompt[pre_rag_len..];
    let after_begin = suffix
        .strip_prefix(RAG_TAIL_MARKER_BEGIN)
        .or_else(|| {
            suffix
                .find(RAG_TAIL_MARKER_BEGIN)
                .map(|idx| &suffix[idx + RAG_TAIL_MARKER_BEGIN.len()..])
        })
        .unwrap_or(suffix);
    let body = after_begin
        .strip_suffix(RAG_TAIL_MARKER_END)
        .or_else(|| {
            after_begin
                .rfind(RAG_TAIL_MARKER_END)
                .map(|idx| &after_begin[..idx])
        })
        .unwrap_or(after_begin);
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    let scrubbed = scrub_for_export(trimmed, None);
    let redacted = secrets::redact_string(&scrubbed);
    let bounded = truncate_utf8_bytes(redacted.trim(), MAX_TRACE_CONTEXT_PREVIEW_BYTES).trim();
    if bounded.is_empty() {
        None
    } else {
        Some(bounded.to_owned())
    }
}

pub(super) fn parse_rag_trace_item_line(line: &str) -> Option<RagTraceItem> {
    let rest = line.trim().strip_prefix("- [")?;
    let bracket_end = rest.find("] ")?;
    let header = &rest[..bracket_end];
    let (raw_source, raw_kind) = match header.split_once('/') {
        Some((src, kind)) => (src, kind),
        None => (header, "item"),
    };
    let after_bracket = &rest[bracket_end + 2..];
    let (raw_loc, score, raw_snippet) = if let Some(score_start) = after_bracket.find(" (score=") {
        let loc = &after_bracket[..score_start];
        let after_score_tag = &after_bracket[score_start + " (score=".len()..];
        if let Some(score_end) = after_score_tag.find(')') {
            let parsed_score = after_score_tag[..score_end]
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite());
            let tail = &after_score_tag[score_end + 1..];
            let snippet = tail.strip_prefix(": ").unwrap_or("").trim();
            (loc, parsed_score, snippet)
        } else {
            (after_bracket, None, "")
        }
    } else if let Some((loc, snippet)) = after_bracket.split_once(": ") {
        (loc, None, snippet.trim())
    } else {
        (after_bracket, None, "")
    };

    let source = scrub_and_bound_chars(raw_source, MAX_TRACE_ITEM_META_CHARS);
    let kind = scrub_and_bound_chars(raw_kind, MAX_TRACE_ITEM_META_CHARS);
    let path_or_id = scrub_and_bound_chars(raw_loc, MAX_TRACE_ITEM_META_CHARS);
    if source.is_empty() && path_or_id.is_empty() {
        return None;
    }
    let snippet = if raw_snippet.is_empty() {
        String::new()
    } else {
        scrub_and_bound_chars(raw_snippet, MAX_TRACE_ITEM_SNIPPET_CHARS)
    };
    Some(RagTraceItem {
        source,
        kind,
        path_or_id,
        score,
        snippet,
    })
}

pub(super) fn sanitize_rag_trace_payload(payload: RagTracePayload) -> RagTracePayload {
    let retrieved_context = payload.retrieved_context.and_then(|raw| {
        let scrubbed = scrub_for_export(&raw, None);
        let redacted = secrets::redact_string(&scrubbed);
        let bounded = truncate_utf8_bytes(redacted.trim(), MAX_TRACE_CONTEXT_PREVIEW_BYTES).trim();
        if bounded.is_empty() {
            None
        } else {
            Some(bounded.to_owned())
        }
    });
    let items = payload
        .items
        .into_iter()
        .take(MAX_TRACE_RAG_ITEMS)
        .map(|item| RagTraceItem {
            source: scrub_and_bound_chars(&item.source, MAX_TRACE_ITEM_META_CHARS),
            kind: scrub_and_bound_chars(&item.kind, MAX_TRACE_ITEM_META_CHARS),
            path_or_id: scrub_and_bound_chars(&item.path_or_id, MAX_TRACE_ITEM_META_CHARS),
            score: item.score.filter(|v| v.is_finite()),
            snippet: if item.snippet.is_empty() {
                String::new()
            } else {
                scrub_and_bound_chars(&item.snippet, MAX_TRACE_ITEM_SNIPPET_CHARS)
            },
        })
        .collect();
    RagTracePayload {
        reason: bound_redacted_text(&payload.reason, MAX_TRACE_TITLE_CHARS),
        engine: bound_redacted_text(&payload.engine, MAX_TRACE_TITLE_CHARS),
        status: bound_redacted_text(&payload.status, MAX_TRACE_TITLE_CHARS),
        hits: payload.hits,
        latency_ms: payload.latency_ms,
        retrieval_receipt: payload.retrieval_receipt,
        stage_timings: payload.stage_timings,
        injected_bytes: payload.injected_bytes,
        sources: payload
            .sources
            .into_iter()
            .take(MAX_TRACE_RAG_ITEMS)
            .map(|s| scrub_and_bound_chars(&s, MAX_TRACE_ITEM_META_CHARS))
            .collect(),
        items,
        retrieved_context,
    }
}

pub(super) fn build_rag_trace_payload(
    record: &RagTraceRecord,
    pre_rag_len: usize,
    post_rag_prompt: &str,
) -> RagTracePayload {
    let retrieved_context = extract_redacted_rag_context_preview(pre_rag_len, post_rag_prompt);
    let items: Vec<RagTraceItem> = retrieved_context
        .as_deref()
        .map(|ctx| {
            ctx.lines()
                .filter_map(parse_rag_trace_item_line)
                .take(MAX_TRACE_RAG_ITEMS)
                .collect()
        })
        .unwrap_or_default();
    sanitize_rag_trace_payload(RagTracePayload {
        reason: record.rag_reason.clone(),
        engine: record.rag_engine.clone(),
        status: record.rag_status.clone(),
        hits: record.rag_hits,
        latency_ms: record.rag_latency_ms,
        retrieval_receipt: record.retrieval_receipt,
        stage_timings: record.stage_timings,
        injected_bytes: record.injected_bytes,
        sources: record.rag_sources.clone(),
        items,
        retrieved_context,
    })
}
