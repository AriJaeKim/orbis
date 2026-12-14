//! Bounded in-memory prompt trace buffer behind `/v1/prompt/trace`.

use super::*;

/// Snapshot of buffered [`PromptTraceEvent`] entries for one `prompt_id`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PromptTraceSnapshot {
    pub prompt_id: String,
    pub found: bool,
    pub done: bool,
    pub events: Vec<PromptTraceEvent>,
    pub next_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag: Option<RagTraceRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag_trace: Option<RagTracePayload>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<PromptAttemptRecord>,
}

#[derive(Debug, Default)]
pub(super) struct PromptTraceEntry {
    events: VecDeque<PromptTraceEvent>,
    base_seq: usize,
    done: bool,
    defer_terminal: bool,
    updated_seq: u64,
    rag: Option<RagTraceRecord>,
    rag_trace: Option<RagTracePayload>,
    attempts: Vec<PromptAttemptRecord>,
}

#[derive(Debug, Default)]
pub(super) struct PromptTraceInner {
    entries: BTreeMap<String, PromptTraceEntry>,
    seq_counter: u64,
}

/// Thread-safe, bounded in-memory ring buffer of live [`PromptTraceEvent`]s keyed by `prompt_id`.
#[derive(Debug, Default)]
pub struct PromptTraceStore {
    inner: Mutex<PromptTraceInner>,
    changed: Condvar,
}

impl PromptTraceStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Append one redacted, bounded trace event for `prompt_id`.
    pub fn push_event(&self, prompt_id: &str, event: PromptTraceEvent) {
        if !is_valid_thread_output_id(prompt_id) {
            return;
        }
        let mut event = event.normalized();
        let is_terminal = matches!(event.kind.as_str(), "done" | "error");
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.seq_counter = inner.seq_counter.saturating_add(1);
        let seq = inner.seq_counter;
        if !inner.entries.contains_key(prompt_id) && inner.entries.len() >= MAX_PROMPT_TRACE_PROMPTS
            && let Some(evict_key) = inner
                .entries
                .iter()
                .min_by_key(|(_, entry)| (!entry.done, entry.updated_seq))
                .map(|(k, _)| k.clone())
        {
            inner.entries.remove(&evict_key);
        }
        let entry = inner.entries.entry(prompt_id.to_owned()).or_default();
        if is_terminal && entry.defer_terminal {
            if event.kind == "done" {
                return;
            }
            event.kind = "status".to_owned();
        }
        if entry.events.len() >= MAX_PROMPT_TRACE_EVENTS_PER_PROMPT {
            entry.events.pop_front();
            entry.base_seq = entry.base_seq.saturating_add(1);
        }
        entry.events.push_back(event);
        entry.updated_seq = seq;
        if is_terminal && !entry.defer_terminal {
            entry.done = true;
        }
        drop(inner);
        self.changed.notify_all();
    }

    pub(super) fn defer_terminal(&self, prompt_id: &str, defer: bool) {
        if !is_valid_thread_output_id(prompt_id) {
            return;
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if defer {
            if !inner.entries.contains_key(prompt_id) && inner.entries.len() >= MAX_PROMPT_TRACE_PROMPTS
                && let Some(evict_key) = inner
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| (!entry.done, entry.updated_seq))
                    .map(|(k, _)| k.clone())
            {
                inner.entries.remove(&evict_key);
            }
            inner.entries.entry(prompt_id.to_owned()).or_default().defer_terminal = true;
        } else if let Some(entry) = inner.entries.get_mut(prompt_id) {
            entry.defer_terminal = false;
        }
    }

    /// Record one bounded, redacted provider/model execution attempt for `prompt_id`.
    pub fn record_attempt(&self, prompt_id: &str, record: PromptAttemptRecord) {
        if !is_valid_thread_output_id(prompt_id) {
            return;
        }
        let sanitized = PromptAttemptRecord {
            attempt: record.attempt,
            provider: bound_redacted_text(&record.provider, MAX_TRACE_TITLE_CHARS),
            model: record
                .model
                .map(|m| bound_redacted_text(&m, MAX_TRACE_TITLE_CHARS)),
            status: record.status,
            failure_reason: record
                .failure_reason
                .map(|r| bound_redacted_text(&r, MAX_TRACE_DETAIL_CHARS)),
            elapsed_ms: record.elapsed_ms,
        };
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.seq_counter = inner.seq_counter.saturating_add(1);
        let seq = inner.seq_counter;
        if !inner.entries.contains_key(prompt_id) && inner.entries.len() >= MAX_PROMPT_TRACE_PROMPTS
            && let Some(evict_key) = inner
                .entries
                .iter()
                .min_by_key(|(_, entry)| (!entry.done, entry.updated_seq))
                .map(|(k, _)| k.clone())
        {
            inner.entries.remove(&evict_key);
        }
        let entry = inner.entries.entry(prompt_id.to_owned()).or_default();
        if entry.attempts.len() < MAX_PROMPT_TRACE_EVENTS_PER_PROMPT {
            entry.attempts.push(sanitized);
        }
        entry.updated_seq = seq;
        drop(inner);
        self.changed.notify_all();
    }

    /// Record structured pre-execution RAG stage metadata `{rag_engine, rag_hits, rag_latency_ms, rag_status}`
    /// and emit a live `"rag"` trace event for `prompt_id`.
    pub fn record_rag_stage(&self, prompt_id: &str, record: RagTraceRecord) {
        let fallback_trace = RagTracePayload {
            engine: record.rag_engine.clone(),
            status: record.rag_status.clone(),
            hits: record.rag_hits,
            latency_ms: record.rag_latency_ms,
            retrieval_receipt: record.retrieval_receipt,
            stage_timings: record.stage_timings,
            injected_bytes: record.injected_bytes,
            sources: record.rag_sources.clone(),
            items: Vec::new(),
            retrieved_context: None,
        };
        self.record_rag_stage_with_trace(prompt_id, record, fallback_trace);
    }

    /// Record structured pre-execution RAG stage metadata alongside bounded, redacted
    /// retrieved items/context preview for Engineer & Complex trace inspection.
    pub fn record_rag_stage_with_trace(
        &self,
        prompt_id: &str,
        record: RagTraceRecord,
        detail_trace: RagTracePayload,
    ) {
        if !is_valid_thread_output_id(prompt_id) {
            return;
        }
        let sanitized = RagTraceRecord {
            rag_engine: bound_redacted_text(&record.rag_engine, MAX_TRACE_TITLE_CHARS),
            rag_hits: record.rag_hits,
            rag_latency_ms: record.rag_latency_ms,
            retrieval_receipt: record.retrieval_receipt,
            stage_timings: record.stage_timings,
            rag_status: bound_redacted_text(&record.rag_status, MAX_TRACE_TITLE_CHARS),
            rag_sources: record
                .rag_sources
                .into_iter()
                .map(|s| bound_redacted_text(&s, MAX_TRACE_TITLE_CHARS))
                .collect(),
            injected_bytes: record.injected_bytes,
        };
        let sanitized_detail = sanitize_rag_trace_payload(detail_trace);
        let event = PromptTraceEvent::from_rag_trace(&sanitized);
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.seq_counter = inner.seq_counter.saturating_add(1);
        let seq = inner.seq_counter;
        if !inner.entries.contains_key(prompt_id) && inner.entries.len() >= MAX_PROMPT_TRACE_PROMPTS
            && let Some(evict_key) = inner
                .entries
                .iter()
                .min_by_key(|(_, entry)| (!entry.done, entry.updated_seq))
                .map(|(k, _)| k.clone())
        {
            inner.entries.remove(&evict_key);
        }
        let entry = inner.entries.entry(prompt_id.to_owned()).or_default();
        if entry.events.len() >= MAX_PROMPT_TRACE_EVENTS_PER_PROMPT {
            entry.events.pop_front();
            entry.base_seq = entry.base_seq.saturating_add(1);
        }
        entry.rag = Some(sanitized);
        entry.rag_trace = Some(sanitized_detail);
        entry.events.push_back(event);
        entry.updated_seq = seq;
        drop(inner);
        self.changed.notify_all();
    }

    /// Read buffered trace events for `prompt_id`, optionally skipping up to `after` sequence index.
    #[must_use]
    pub fn snapshot(&self, prompt_id: &str, after: Option<usize>) -> PromptTraceSnapshot {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = inner.entries.get(prompt_id) else {
            return PromptTraceSnapshot {
                prompt_id: prompt_id.to_owned(),
                found: false,
                done: false,
                events: Vec::new(),
                next_index: 0,
                rag: None,
                rag_trace: None,
                attempts: Vec::new(),
            };
        };
        let skip = after.unwrap_or(0).saturating_sub(entry.base_seq);
        let events: Vec<PromptTraceEvent> = entry.events.iter().skip(skip).cloned().collect();
        let next_index = entry.base_seq.saturating_add(entry.events.len());
        PromptTraceSnapshot {
            prompt_id: prompt_id.to_owned(),
            found: true,
            done: entry.done,
            events,
            next_index,
            rag: entry.rag.clone(),
            rag_trace: entry.rag_trace.clone(),
            attempts: entry.attempts.clone(),
        }
    }

    /// Stream buffered and live [`PromptTraceEvent`] frames for `prompt_id` over SSE.
    pub(crate) fn serve_sse(
        &self,
        mut stream: crate::tls::HttpStream,
        prompt_id: &str,
        after: Option<usize>,
        shutdown: Option<&AtomicBool>,
    ) {
        if stream
            .set_write_timeout(Some(PROMPT_TRACE_SSE_WRITE_TIMEOUT))
            .is_err()
        {
            return;
        }
        let head = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: text/event-stream\r\n",
            "Cache-Control: no-store\r\n",
            "X-Content-Type-Options: nosniff\r\n",
            "Connection: close\r\n\r\n",
        );
        if stream.write_all(head.as_bytes()).is_err() || stream.flush().is_err() {
            return;
        }

        let started = Instant::now();
        let mut cursor = after.unwrap_or(0);
        let mut last_send = Instant::now();

        loop {
            if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire))
                || started.elapsed() >= MAX_PROMPT_TRACE_SSE_DURATION
            {
                break;
            }
            let snap = self.snapshot(prompt_id, Some(cursor));
            if !snap.events.is_empty() {
                let mut seq = snap.next_index.saturating_sub(snap.events.len());
                for ev in &snap.events {
                    seq = seq.saturating_add(1);
                    let Ok(payload) = serde_json::to_string(ev) else {
                        continue;
                    };
                    let frame = format!("id: {seq}\nevent: trace\ndata: {payload}\n\n");
                    if stream.write_all(frame.as_bytes()).is_err() {
                        return;
                    }
                }
                if stream.flush().is_err() {
                    return;
                }
                cursor = snap.next_index;
                last_send = Instant::now();
            }
            if snap.done {
                let _ = stream.write_all(b"event: done\ndata: {\"done\":true}\n\n");
                let _ = stream.flush();
                return;
            }
            if crate::http_guards::reserve_heartbeat(
                &mut last_send,
                Instant::now(),
                Some(PROMPT_TRACE_SSE_HEARTBEAT),
            ) && (stream.write_all(b": keepalive\n\n").is_err() || stream.flush().is_err()) {
                return;
            }
            let wait_for = PROMPT_TRACE_SSE_HEARTBEAT
                .saturating_sub(last_send.elapsed())
                .min(Duration::from_millis(500));
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let current_next = inner
                .entries
                .get(prompt_id)
                .map_or(0, |e| e.base_seq.saturating_add(e.events.len()));
            let current_done = inner.entries.get(prompt_id).is_some_and(|e| e.done);
            if current_next <= cursor && !current_done {
                let _ = self.changed.wait_timeout(inner, wait_for);
            }
        }
    }
}
