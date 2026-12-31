//! Bounded in-memory prompt trace buffer behind `/v1/prompt/trace`.

use super::*;
use super::prompt_execution_response::tool_calls;
use crate::threads::ToolCallRecord;

mod accounting;
mod history;
mod marks;
pub(super) use accounting::{CompletedPrompt, SentPrompt};
pub(super) use marks::TurnMarks;
pub use accounting::PromptAccounting;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounting: Option<PromptAccounting>,
}

#[derive(Debug, Default)]
pub(super) struct PromptTraceEntry {
    reported_model: bool,
    replay_blocked: bool,
    // Kept outside `events`, whose ring drops early calls once a reply streams.
    tool_calls: Vec<ToolCallRecord>,
    // Tool-call evidence for scheduled runs. See `schedule_tool_evidence`.
    // `tool_calls` is bounded, so the total is counted separately.
    tool_call_count: u64,
    marks: TurnMarks,
    stream_lost: bool,
    cli_started: u32,
    cli_complete: u32,
    execution: Map<String, Value>,
    events: VecDeque<PromptTraceEvent>,
    base_seq: usize,
    done: bool,
    defer_terminal: bool,
    updated_seq: u64,
    rag: Option<RagTraceRecord>,
    rag_trace: Option<RagTracePayload>,
    attempts: Vec<PromptAttemptRecord>,
    accounting: Option<PromptAccounting>,
}

#[derive(Debug, Default)]
pub(super) struct PromptTraceInner {
    entries: BTreeMap<String, PromptTraceEntry>,
    /// Digests of the last completed prompt, keyed by thread.
    baselines: BTreeMap<String, accounting::ThreadBaseline>,
    seq_counter: u64,
}

/// Names one process lifetime of the buffer. Sequences restart with it.
#[derive(Debug)]
struct Epoch(String);

impl Default for Epoch {
    fn default() -> Self {
        Self(crate::sse::generate_bus_epoch())
    }
}

/// Thread-safe, bounded in-memory ring buffer of live [`PromptTraceEvent`]s keyed by `prompt_id`.
#[derive(Debug, Default)]
pub struct PromptTraceStore {
    inner: Mutex<PromptTraceInner>,
    changed: Condvar,
    history: history::HistoryLink,
    epoch: Epoch,
}

impl PromptTraceStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn execution(&self, id: &str, provider: &str) -> Map<String, Value> {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.entries.get(id)
            .filter(|e| e.execution.get("provider").and_then(Value::as_str) == Some(provider))
            .map(|e| {
                let mut fields = e.execution.clone();
                if !e.reported_model {
                    fields.remove("model");
                }
                fields
            }).unwrap_or_default()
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
        entry.tool_call_count = entry.tool_call_count.saturating_add(u64::from(event.kind == "tool_call"));
        entry.replay_blocked |= matches!(event.kind.as_str(), "tool_call" | "tool_result");
        tool_calls::record(&mut entry.tool_calls, &event);
        entry.marks.observe(&event);
        // Retain only the latest attempt, even if its start leaves the event ring.
        if let Some(Value::Object(fields)) = &event.execution {
            if fields.contains_key("provider") {
                entry.execution.clear();
                entry.reported_model = false;
            } else if fields.get("model").and_then(Value::as_str).is_some_and(|m| !m.is_empty()) {
                entry.reported_model = true;
            }
            entry.execution.extend(fields.clone());
            event.execution = Some(Value::Object(entry.execution.clone()));
        }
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
        let persisted = self.history.wants(&event).then(|| event.clone());
        entry.events.push_back(event);
        entry.updated_seq = seq;
        let ended = is_terminal && !entry.defer_terminal;
        if ended {
            entry.done = true;
        }
        drop(inner);
        // Wake readers first; the disk write happens outside the buffer lock.
        self.changed.notify_all();
        if let Some(event) = persisted {
            self.history.persist(prompt_id, &event);
        }
        if ended {
            self.bind_thread(prompt_id, None);
        }
    }

    /// The newest tool calls of a prompt, however many events followed them.
    pub(super) fn tool_calls(&self, id: &str) -> Vec<ToolCallRecord> {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.entries.get(id).map(|e| e.tool_calls.clone()).unwrap_or_default()
    }

    // A tool start can leave the bounded event ring. Missing or evicted
    // traces also cannot establish that replay is safe.
    pub(super) fn replay_safe(&self, id: &str) -> bool {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.entries.get(id).is_some_and(|e| e.defer_terminal && !e.replay_blocked)
    }

    /// A tool ran or an event was lost. A missing trace counts too, since it proves nothing.
    pub(super) fn replay_blocked(&self, id: &str) -> bool {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.entries.get(id).is_none_or(|e| e.replay_blocked)
    }

    pub(super) fn block_replay(&self, id: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = inner.entries.get_mut(id) {
            entry.replay_blocked = true;
            entry.stream_lost = true;
        }
    }

    /// A CLI process now owns the prompt. Its tool use is unknown until
    /// [`Self::cli_stream_complete`] confirms the whole event stream was read.
    pub(super) fn cli_started(&self, id: &str) {
        self.with_entry(id, |entry| entry.cli_started = entry.cli_started.saturating_add(1));
    }

    /// CLI processes started so far under `id`.
    pub(super) fn cli_starts(&self, id: &str) -> usize {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.entries.get(id).map_or(0, |entry| entry.cli_started as usize)
    }

    pub(super) fn cli_stream_complete(&self, id: &str) {
        self.with_entry(id, |entry| entry.cli_complete = entry.cli_complete.saturating_add(1));
    }

    fn with_entry(&self, id: &str, edit: impl FnOnce(&mut PromptTraceEntry)) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = inner.entries.get_mut(id) {
            edit(entry);
        }
    }

    /// `None`: no CLI started. `Some(None)`: one did, but its tool use is unknown.
    pub(super) fn cli_tool_calls(&self, id: &str) -> Option<Option<u64>> {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = inner.entries.get(id).filter(|entry| entry.cli_started > 0)?;
        let observed = entry.cli_started == entry.cli_complete
            && !entry.stream_lost
            && !(entry.replay_blocked && entry.tool_call_count == 0);
        Some(observed.then_some(entry.tool_call_count))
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
            reason: record.rag_reason.clone(),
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
            rag_reason: bound_redacted_text(&record.rag_reason, MAX_TRACE_TITLE_CHARS),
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
        self.read_snapshot(prompt_id, after, true)
    }

    fn read_snapshot(
        &self,
        prompt_id: &str,
        after: Option<usize>,
        detail: bool,
    ) -> PromptTraceSnapshot {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::snapshot_of(inner.entries.get(prompt_id), prompt_id, after, detail)
    }

    fn snapshot_of(
        entry: Option<&PromptTraceEntry>,
        prompt_id: &str,
        after: Option<usize>,
        detail: bool,
    ) -> PromptTraceSnapshot {
        let Some(entry) = entry else {
            return PromptTraceSnapshot {
                prompt_id: prompt_id.to_owned(),
                found: false,
                done: false,
                events: Vec::new(),
                next_index: 0,
                rag: None,
                rag_trace: None,
                attempts: Vec::new(),
                accounting: None,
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
            rag: if detail { entry.rag.clone() } else { None },
            rag_trace: if detail {
                entry.rag_trace.clone()
            } else {
                None
            },
            attempts: if detail {
                entry.attempts.clone()
            } else {
                Vec::new()
            },
            accounting: entry.accounting.clone().filter(|_| detail),
        }
    }

    /// Where a reconnect resumes. A browser's `Last-Event-ID` is newer than the
    /// `after` in its original URL; one from another epoch resumes from the start.
    fn resume_point(&self, after: Option<usize>, last_event_id: Option<&str>) -> (usize, Option<&'static str>) {
        let Some(id) = last_event_id else {
            return (after.unwrap_or(0), None);
        };
        id.split_once('-')
            .filter(|(epoch, _)| *epoch == self.epoch.0)
            .and_then(|(_, seq)| seq.parse().ok())
            .map_or((0, Some("epoch_mismatch")), |seq| (seq, None))
    }

    /// Events after `cursor`, plus a `resnapshot_required` frame when they cannot
    /// all be sent (`cursor` then moves to the oldest one that can). `stale` forces
    /// the frame. Both are read under one lock so no eviction slips between them.
    fn read_resumed(
        &self,
        prompt_id: &str,
        cursor: &mut usize,
        resumed: bool,
        stale: Option<&str>,
    ) -> (Option<String>, PromptTraceSnapshot) {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = inner.entries.get(prompt_id);
        let (oldest, current) =
            entry.map_or((0, 0), |e| (e.base_seq, e.base_seq.saturating_add(e.events.len())));
        let reason = match stale {
            Some(reason) => Some(reason),
            None if *cursor > current => Some("cursor_ahead"),
            None if *cursor < oldest && (resumed || *cursor > 0) => Some("cursor_evicted"),
            None => None,
        };
        let gap = reason.map(|reason| {
            *cursor = oldest;
            let data = json!({"reason": reason, "oldest_seq": oldest, "current_seq": current});
            format!("event: resnapshot_required\ndata: {data}\n\n")
        });
        (gap, Self::snapshot_of(entry, prompt_id, Some(*cursor), false))
    }

    /// Stream buffered and live [`PromptTraceEvent`] frames for `prompt_id` over SSE.
    pub(crate) fn serve_sse(
        &self,
        mut stream: crate::tls::HttpStream,
        prompt_id: &str,
        after: Option<usize>,
        last_event_id: Option<String>,
        mut session: Option<crate::auth_store::StreamSession>,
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
        let resumed = after.is_some() || last_event_id.is_some();
        let (mut cursor, mut stale) = self.resume_point(after, last_event_id.as_deref());
        let mut last_send = Instant::now();

        loop {
            if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire))
                || started.elapsed() >= MAX_PROMPT_TRACE_SSE_DURATION
                || session.as_mut().is_some_and(|s| s.revoked())
            {
                break;
            }
            let (gap, snap) = self.read_resumed(prompt_id, &mut cursor, resumed, stale.take());
            if let Some(frame) = gap
                && (stream.write_all(frame.as_bytes()).is_err() || stream.flush().is_err())
            {
                return;
            }
            if !snap.events.is_empty() {
                let mut seq = snap.next_index.saturating_sub(snap.events.len());
                for ev in &snap.events {
                    seq = seq.saturating_add(1);
                    let Ok(payload) = serde_json::to_string(ev) else {
                        continue;
                    };
                    let frame = format!("id: {}-{seq}\nevent: trace\ndata: {payload}\n\n", self.epoch.0);
                    if session.as_mut().is_some_and(|s| s.revoked())
                        || stream.write_all(frame.as_bytes()).is_err()
                    {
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

#[cfg(test)]
mod live_execution {
    use super::*;

    #[test]
    fn event_snapshot_preserves_cursor_without_copying_rag_detail() {
        let store = PromptTraceStore::new();
        store.record_rag_stage(
            "turn",
            serde_json::from_value(json!({
                "rag_engine":"hybrid","rag_hits":1,"rag_latency_ms":4,"rag_status":"ok"
            }))
            .unwrap(),
        );
        let full = store.snapshot("turn", None);
        assert!(full.rag_trace.is_some());
        let slim = store.read_snapshot("turn", None, false);
        assert_eq!(slim.events, full.events);
        assert_eq!(slim.next_index, full.next_index);
        assert_eq!(slim.done, full.done);
        assert!(slim.rag_trace.is_none() && slim.rag.is_none());
        assert!(
            store
                .read_snapshot("turn", Some(slim.next_index), false)
                .events
                .is_empty()
        );
    }

    #[test]
    fn deferred_done_preserves_turn_counters_and_context_until_fallback() {
        let store = PromptTraceStore::new();
        let id = "turn-42";
        let start = |provider| PromptTraceEvent::new("status", "Run", "", "running", 0)
            .with_execution(json!({"provider": provider}));
        store.push_event(id, start("codex"));
        store.defer_terminal(id, true);
        for line in [
            r#"{"type":"turn_context","payload":{"model":"sol","effort":"medium","cwd":"private"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":8,"cached_input_tokens":0,"output_tokens":3,"quota":12}}"#,
        ] {
            for event in parse_cli_stream_line(line) {
                store.push_event(id, event);
            }
        }
        let meta = store.execution(id, "codex");
        assert_eq!(meta["effort"], "medium");
        assert_eq!(meta["model"], "sol");
        assert!(!meta.contains_key("cwd"));
        assert_eq!(meta["usage"], json!({"input_tokens":8,"cached_input_tokens":0,"output_tokens":3}));
        assert!(!store.snapshot(id, None).done);
        store.push_event(id, start("claude"));
        assert!(store.execution(id, "codex").is_empty());
        assert_eq!(store.execution(id, "claude").len(), 1);
    }

    #[test]
    fn agy_init_and_terminal_usage_merge_without_empty_counters() {
        let store = PromptTraceStore::new();
        let id = "agy-42";
        store.push_event(id, PromptTraceEvent::new("status", "Run", "", "running", 0)
            .with_execution(json!({"provider":"agy","effort":"high"})));
        for line in [
            r#"{"event":"init","init":{"model":"gemini-4-neon"}}"#,
            r#"{"event":"result","result":{"status":"SUCCESS","usage":{"cache_read_tokens":0,"input_tokens":8}}}"#,
        ] {
            store.push_event(id, parse_cli_stream_line(line).remove(0));
        }
        let meta = store.execution(id, "agy");
        assert_eq!(meta["model"], "gemini-4-neon");
        assert_eq!(meta["effort"], "high");
        assert_eq!(meta["usage"], json!({"input_tokens":8,"cache_read_tokens":0}));
        let plain = parse_cli_stream_line(r#"{"status":"SUCCESS","usage":{"cache_read_tokens":2}}"#);
        assert_eq!(plain[0].execution, Some(json!({"usage":{"cache_read_tokens":2}})));
        for line in [
            r#"{"type":"result","usage":{"input_tokens":-1,"quota":3}}"#,
            r#"{"event":"result","result":{"status":"SUCCESS"}}"#,
            r#"{"type":"turn.completed","usage":{}}"#,
        ] {
            assert!(parse_cli_stream_line(line)[0].execution.is_none());
        }
    }

    fn streamed(store: &PromptTraceStore, after: Option<usize>, last_event_id: Option<String>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let server = listener.accept().unwrap().0;
        std::thread::scope(|scope| {
            scope.spawn(|| store.serve_sse(server.into(), "turn", after, last_event_id, None, None));
            let mut reply = String::new();
            std::io::Read::read_to_string(&mut client, &mut reply).unwrap();
            reply
        })
    }

    #[test]
    fn reconnects_across_a_gap_or_restart_are_told_to_resnapshot() {
        let store = PromptTraceStore::new();
        let push = |kind: &str| store.push_event("turn", PromptTraceEvent::new(kind, "Run", "", "ok", 0));
        for _ in 0..MAX_PROMPT_TRACE_EVENTS_PER_PROMPT + 1 {
            push("status");
        }
        push("done");
        let next = MAX_PROMPT_TRACE_EVENTS_PER_PROMPT + 2;
        let epoch = store.epoch.0.clone();

        let fresh = streamed(&store, None, None);
        assert!(!fresh.contains("resnapshot_required"));
        assert!(fresh.contains(&format!("id: {epoch}-{next}\n")));
        let resumed = streamed(&store, None, Some(format!("{epoch}-{}", next - 1)));
        assert!(!resumed.contains("resnapshot_required"));
        assert_eq!(resumed.matches("event: trace").count(), 1);
        for (after, id, reason) in [
            (Some(1), None, "cursor_evicted"),
            (Some(next + 1), None, "cursor_ahead"),
            (None, Some(format!("0000-{next}")), "epoch_mismatch"),
        ] {
            let reply = streamed(&store, after, id);
            assert!(reply.contains("event: resnapshot_required"), "{reason}");
            assert!(reply.contains(&format!("\"reason\":\"{reason}\"")), "{reply}");
        }
        assert_ne!(PromptTraceStore::new().epoch.0, epoch);
    }

    #[test]
    fn execution_fields_are_redacted_and_bounded_before_display_and_storage() {
        let secret = format!("sk-{}", "x".repeat(42));
        let secret = secret.as_str();
        let store = PromptTraceStore::new();
        for field in ["provider", "model", "effort"] {
            let make = |text: &str| PromptTraceEvent::new("status", "Run", "", "running", 0)
                .with_execution(json!({(field):text,"unrelated":secret}));
            let event = make(secret);
            assert!(!serde_json::to_string(&event).unwrap().contains(secret));
            store.push_event(field, event);
            store.push_event(field, make(&"x".repeat(MAX_TRACE_TITLE_CHARS + 1)));
            let snapshot = store.snapshot(field, None);
            assert!(!format!("{snapshot:?}").contains(secret));
            let fields = snapshot.events[1].execution.as_ref().unwrap();
            assert_eq!(fields[field].as_str().unwrap().len(), MAX_TRACE_TITLE_CHARS);
        }
    }

    #[test]
    fn result_usage_excludes_account_and_invalid_values() {
        let events = parse_cli_stream_line(r#"{"type":"result","total_cost_usd":0,"usage":{"input_tokens":-1,"cache_read_input_tokens":2,"output_tokens":null},"rate_limits":{}}"#);
        assert_eq!(events[0].execution.as_ref().unwrap()["usage"],
                   json!({"cost_usd":0.0,"cache_read_input_tokens":2}));
    }
}
