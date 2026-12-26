use super::{
    OUTPUT_CHUNK_BYTES, READ_CHUNK_BYTES,
    config::{ActiveRun, RunsState},
    lifecycle::record_and_prune_finished,
    redaction::{
        LineSanitizer, sanitize_stream_text, sanitize_stream_text_with_eof_and_secrets,
    },
};
use crate::{
    runner::{OutputChunk, OutputStream},
    threads::{DelegateState, MAX_SUMMARY_BYTES},
};
use fw_meters::Survivors;
use std::{
    io::{self, Read},
    process::ExitStatus,
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicUsize, Ordering},
        mpsc::SyncSender,
    },
    time::Instant,
};

pub(super) struct StreamOutput {
    pub(super) tx: SyncSender<OutputChunk>,
    pub(super) run_id: String,
    pub(super) parent_thread_id: String,
    pub(super) stream: OutputStream,
    pub(super) remaining: usize,
    pub(super) truncated: bool,
    pub(super) text_remaining: usize,
    pub(super) sanitizer: LineSanitizer,
    pub(super) log_sanitizer: LineSanitizer,
    pub(super) entry: Arc<ActiveRun>,
}

impl StreamOutput {
    fn append_log(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Ok(mut tail) = self.entry.log_tail.lock() {
            let mut redacted = String::new();
            for line in text.split_inclusive('\n') {
                // Drop the full line, including paths containing spaces or mixed separators.
                if line.contains(['/', '\\']) {
                    redacted.push_str("<redacted>\n");
                } else {
                    redacted.push_str(line);
                }
            }
            tail.append_redacted(&redacted);
        }
    }

    pub(super) fn read(&mut self, bytes: &[u8]) {
        if !bytes.is_empty()
            && let Ok(mut last) = self.entry.last_activity.lock()
        {
            *last = Instant::now();
        }
        let mut log = String::new();
        self.log_sanitizer.push_log_bytes(bytes, &mut log);
        self.append_log(&log);
        let n = bytes.len().min(self.remaining);
        self.remaining -= n;
        self.truncated |= n < bytes.len();
        let mut output = String::new();
        self.sanitizer.push_bytes(&bytes[..n], &mut output);
        self.send(&output);
    }

    fn send(&mut self, text: &str) {
        let mut text = truncate_utf8_str(text, self.text_remaining);
        self.text_remaining -= text.len();
        while !text.is_empty() {
            let chunk = truncate_utf8_str(text, OUTPUT_CHUNK_BYTES);
            let _ = self.tx.try_send(OutputChunk {
                run_id: self.run_id.clone(),
                parent_thread_id: self.parent_thread_id.clone(),
                stream: self.stream,
                text: chunk.to_owned(),
            });
            text = &text[chunk.len()..];
        }
    }
}

pub(super) fn count_in_flight(runs: &RunsState) -> usize {
    count_matching(runs, false)
}

pub(super) fn count_matching(runs: &RunsState, write_only: bool) -> usize {
    // The monitor records the terminal state after process cleanup. Completion
    // delivery may still be running, but it no longer holds an execution slot.
    runs.entries
        .values()
        .filter(|entry| !write_only || entry.write)
        .filter(|entry| {
            entry
                .control
                .lock()
                .map(|c| c.terminal_state.is_none())
                .unwrap_or(true)
        })
        .count()
}

pub(super) struct StreamBuffer {
    pub(super) bytes: Vec<u8>,
    pub(super) truncated: bool,
    pub(super) eof: bool,
    aborted: bool,
}

pub(super) struct StreamCapture {
    pub(super) buf: Mutex<StreamBuffer>,
    pub(super) cvar: Condvar,
    exact_secrets: Vec<String>,
}

impl StreamCapture {
    #[cfg(test)]
    pub(super) fn new() -> Self {
        Self::with_exact_secrets(Vec::new())
    }

    pub(super) fn with_exact_secrets(exact_secrets: Vec<String>) -> Self {
        Self {
            buf: Mutex::new(StreamBuffer {
                bytes: Vec::new(),
                truncated: false,
                eof: false,
                aborted: false,
            }),
            cvar: Condvar::new(),
            exact_secrets,
        }
    }

    pub(super) fn pump<R: Read>(&self, mut reader: R, max_bytes: usize, output: StreamOutput) {
        struct EofGuard<'a> {
            capture: &'a StreamCapture,
            aborted: bool,
        }
        impl Drop for EofGuard<'_> {
            fn drop(&mut self) {
                self.capture.mark_finished(self.aborted);
            }
        }
        let mut guard = EofGuard {
            capture: self,
            aborted: true,
        };
        let mut output = output;
        let mut chunk = [0u8; READ_CHUNK_BYTES];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => {
                    let mut log = String::new();
                    output.log_sanitizer.finish_pending(&mut log);
                    output.append_log(&log);
                    // A partial line at the raw capture boundary may contain a
                    // credential whose suffix was cut off. Flush only at known EOF.
                    if !output.truncated
                        && (!output.sanitizer.line.is_empty()
                            || !output.sanitizer.is_exact_empty())
                    {
                        let mut tail = String::new();
                        output.sanitizer.finish_pending(&mut tail);
                        output.send(&tail);
                    }
                    guard.aborted = false;
                    break;
                }
                Ok(n) => {
                    let Ok(mut state) = self.buf.lock() else {
                        break;
                    };
                    let captured = n.min(max_bytes.saturating_sub(state.bytes.len()));
                    state.bytes.extend_from_slice(&chunk[..captured]);
                    state.truncated |= captured < n;
                    drop(state);
                    output.read(&chunk[..n]);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        drop(output);
    }

    pub(super) fn mark_eof(&self) {
        self.mark_finished(false);
    }

    fn mark_finished(&self, aborted: bool) {
        if let Ok(mut state) = self.buf.lock() {
            state.aborted = aborted;
            state.eof = true;
            self.cvar.notify_all();
        }
    }

    /// Text, whether the byte cap cut it, and whether it is all that the process wrote.
    pub(super) fn wait_and_snapshot(&self, deadline: Instant, max_bytes: usize) -> (String, bool, bool) {
        let Ok(mut state) = self.buf.lock() else {
            return (String::new(), false, false);
        };
        while !state.eof {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            match self.cvar.wait_timeout(state, remaining) {
                Ok((guard, _)) => state = guard,
                Err(_) => return (String::new(), false, false),
            }
        }
        let (decoded, mut truncated) =
            decode_bounded_utf8(&state.bytes, max_bytes, state.truncated);
        // Drop any incomplete trailing line when capture aborted, was truncated or the
        // drain deadline expired before EOF so a cut-off token prefix is never
        // flushed unredacted.
        let complete = state.eof && !state.aborted && !truncated;
        let sanitized = sanitize_stream_text_with_eof_and_secrets(
            &decoded,
            complete,
            &self.exact_secrets,
        );
        if sanitized.len() <= max_bytes {
            (sanitized, truncated, complete)
        } else {
            truncated = true;
            (
                truncate_utf8_str(&sanitized, max_bytes).to_owned(),
                truncated,
                false,
            )
        }
    }
}

pub(super) struct MonitorCompletionGuard {
    pub(super) run_id: String,
    pub(super) seq: u64,
    pub(super) entry: Arc<ActiveRun>,
    pub(super) runs: Weak<Mutex<RunsState>>,
    pub(super) max_retained_finished_runs: usize,
}

impl Drop for MonitorCompletionGuard {
    fn drop(&mut self) {
        // Ensure the ChildGuard (process handle + Windows Job Object / Unix process group)
        // is always dropped immediately on completion, even if `sink.emit` panics.
        // Drop the mutex guard before dropping ChildGuard (which runs kill_and_wait).
        let guard = self
            .entry
            .child
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        drop(guard);
        if let Ok(mut ctrl) = self.entry.control.lock() {
            if ctrl.terminal_state.is_none() {
                ctrl.terminal_state = Some(DelegateState::Failed);
            }
            ctrl.done = true;
            self.entry.cvar.notify_all();
        }
        if let Some(runs_arc) = self.runs.upgrade()
            && let Ok(mut runs) = runs_arc.lock()
        {
            record_and_prune_finished(
                &mut runs,
                self.run_id.clone(),
                self.seq,
                self.max_retained_finished_runs,
            );
        }
    }
}

pub(super) enum ExitReason {
    Exited(ExitStatus),
    Cancelled,
    IdleReaped(u64),
    TimedOut,
    WaitError(io::Error),
}

pub(super) struct OutputDispatchGuard(pub(super) Arc<AtomicUsize>);

impl Drop for OutputDispatchGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Truncate an arbitrary byte slice to at most `max_bytes` bytes without splitting a trailing
/// multi-byte UTF-8 sequence, re-truncating after lossy UTF-8 decoding so the resulting `String`
/// never exceeds `max_bytes` bytes even on invalid UTF-8 input.
pub fn truncate_utf8_bytes(bytes: &[u8], max_bytes: usize) -> (String, bool) {
    let was_truncated = bytes.len() > max_bytes;
    let capped = if was_truncated {
        &bytes[..max_bytes]
    } else {
        bytes
    };
    decode_bounded_utf8(capped, max_bytes, was_truncated)
}

/// Truncate a `&str` to at most `max_bytes` bytes on a valid UTF-8 character boundary.
pub fn truncate_utf8_str(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub(super) fn decode_bounded_utf8(
    bytes: &[u8],
    max_bytes: usize,
    was_truncated: bool,
) -> (String, bool) {
    let slice = if was_truncated {
        strip_incomplete_trailing_utf8(bytes)
    } else {
        bytes
    };
    let decoded = String::from_utf8_lossy(slice);
    if decoded.len() <= max_bytes {
        (decoded.into_owned(), was_truncated)
    } else {
        (truncate_utf8_str(&decoded, max_bytes).to_owned(), true)
    }
}

pub(super) fn strip_incomplete_trailing_utf8(bytes: &[u8]) -> &[u8] {
    let len = bytes.len();
    if len == 0 {
        return bytes;
    }
    // A valid UTF-8 sequence is at most 4 bytes, so an incomplete trailing sequence can
    // start at most 3 bytes before the end.
    let min_start = len.saturating_sub(3);
    for idx in (min_start..len).rev() {
        let b = bytes[idx];
        if (b & 0b1100_0000) == 0b1000_0000 {
            continue;
        }
        let expected_len = if b < 0x80 {
            1
        } else if (b & 0b1110_0000) == 0b1100_0000 {
            2
        } else if (b & 0b1111_0000) == 0b1110_0000 {
            3
        } else if (b & 0b1111_1000) == 0b1111_0000 {
            4
        } else {
            return bytes;
        };
        if len - idx < expected_len {
            return &bytes[..idx];
        }
        return bytes;
    }
    bytes
}

pub(super) fn truncate_summary(text: &str) -> String {
    truncate_utf8_str(text, MAX_SUMMARY_BYTES).to_owned()
}

/// Separates a summary from the survivor note that follows it.
const SURVIVOR_NOTE_MARK: &str = "; cleanup: ";

/// Appends a survivor note to `summary`. Unchanged when the tree is confirmed gone.
pub(crate) fn with_survivor_note(summary: &str, survivors: Survivors) -> String {
    match survivors.note() {
        Some(note) => append_note(summary, &note),
        None => summary.to_owned(),
    }
}

/// Moves the survivor note from the runner's own `emitted` summary onto a stored cancel
/// `reason`, which replaces that summary.
pub(crate) fn carry_survivor_note(reason: &str, emitted: Option<&str>) -> String {
    match emitted.and_then(|text| text.rsplit_once(SURVIVOR_NOTE_MARK)) {
        Some((_, note)) => append_note(reason, note),
        None => reason.to_owned(),
    }
}

/// Shortens `summary`, never the note, to stay within [`MAX_SUMMARY_BYTES`].
fn append_note(summary: &str, note: &str) -> String {
    let room = MAX_SUMMARY_BYTES.saturating_sub(SURVIVOR_NOTE_MARK.len() + note.len());
    let summary = truncate_utf8_str(summary, room);
    truncate_summary(&format!("{summary}{SURVIVOR_NOTE_MARK}{note}"))
}

pub(super) fn sanitize_summary_detail(text: &str) -> String {
    sanitize_stream_text(text)
}

pub(super) fn extract_codex_jsonl_summary(stdout: &str) -> Option<String> {
    let mut saw_codex_event = false;
    let mut last_agent_message: Option<String> = None;
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() || !line.starts_with('{') {
            continue;
        }
        let Ok(serde_json::Value::Object(obj)) = serde_json::from_str::<serde_json::Value>(line)
        else {
            continue;
        };
        let Some(kind) = obj.get("type").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if matches!(
            kind,
            "thread.started" | "turn.started" | "turn.completed" | "item.started" | "item.completed"
        ) {
            saw_codex_event = true;
        }
        if kind == "item.completed"
            && let Some(item) = obj.get("item").and_then(serde_json::Value::as_object)
            && item.get("type").and_then(serde_json::Value::as_str) == Some("agent_message")
            && let Some(text) = item
                .get("text")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            last_agent_message = Some(text.to_owned());
        }
    }
    if saw_codex_event {
        last_agent_message
    } else {
        None
    }
}

pub(super) enum ProviderSuccessOutcome {
    Reply {
        summary: String,
        reply_text: String,
    },
    Failed(String),
}

pub(super) fn extract_provider_success_output(
    program: &str,
    stdout: &str,
    truncated: bool,
) -> ProviderSuccessOutcome {
    if program == "agy" {
        return match crate::web_host_routes::parse_agy_json_reply(stdout) {
            Ok(reply) => ProviderSuccessOutcome::Reply {
                summary: format_success_summary(&reply, truncated),
                reply_text: reply,
            },
            Err(_) if truncated => ProviderSuccessOutcome::Reply {
                summary: format_success_summary(stdout, true),
                reply_text: stdout.to_owned(),
            },
            Err(crate::web_host_routes::PromptError::Backend(reason)) => {
                let message = match reason.as_str() {
                    "agy_empty_output" => "agy returned empty output (agy_empty_output)".to_owned(),
                    "agy_empty_reply" => "agy returned empty response (agy_empty_reply)".to_owned(),
                    "agy_bad_json" => "agy returned invalid JSON output (agy_bad_json)".to_owned(),
                    _ => format!("agy failed ({reason})"),
                };
                ProviderSuccessOutcome::Failed(message)
            }
            Err(other) => ProviderSuccessOutcome::Failed(format!("agy failed ({other})")),
        };
    }
    if !truncated && stdout.trim_start().starts_with('{') {
        let provider = match program {
            "claude" => Some(fw_core::direct_cli_runner::Provider::Claude),
            "codex" => Some(fw_core::direct_cli_runner::Provider::Codex),
            _ => None,
        };
        if let Some(kind) = provider
            && let Ok(reply) = fw_core::direct_cli_runner::parse_reply(kind, stdout.as_bytes())
        {
            return ProviderSuccessOutcome::Reply {
                summary: format_success_summary(&reply.text, false),
                reply_text: reply.text,
            };
        }
    }
    ProviderSuccessOutcome::Reply {
        summary: format_success_summary(stdout, truncated),
        reply_text: stdout.to_owned(),
    }
}

pub(super) fn format_success_summary(stdout: &str, truncated: bool) -> String {
    let stdout = sanitize_summary_detail(stdout);
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return "completed".to_owned();
    }
    let extracted = extract_codex_jsonl_summary(trimmed);
    let body = extracted.as_deref().unwrap_or(trimmed);
    if !truncated {
        return truncate_summary(body);
    }
    const SUFFIX: &str = "\n[truncated]";
    let budget = MAX_SUMMARY_BYTES.saturating_sub(SUFFIX.len());
    let mut out = truncate_utf8_str(body, budget).to_owned();
    out.push_str(SUFFIX);
    out
}

pub(super) fn format_failure_summary(exit_code: Option<i32>, stderr: &str, stdout: &str) -> String {
    let prefix = match exit_code {
        Some(code) => format!("exited with code {code}"),
        None => "terminated by signal".to_owned(),
    };
    let mut detail = sanitize_summary_detail(stderr);
    if detail.trim().is_empty() {
        detail = sanitize_summary_detail(stdout);
    }
    let detail = detail.trim();
    if detail.is_empty() {
        return prefix;
    }
    truncate_summary(&format!("{prefix}: {detail}"))
}

pub(super) fn format_timeout_summary(timeout_ms: u64, stderr: &str) -> String {
    let base = format!("timed out after {timeout_ms}ms");
    let stderr = sanitize_summary_detail(stderr);
    let detail = stderr.trim();
    if detail.is_empty() {
        return base;
    }
    truncate_summary(&format!("{base}: {detail}"))
}

#[cfg(test)]
mod provider_output_tests {
    use super::*;

    #[test]
    fn agy_extracts_human_reply_and_fails_on_empty_or_error() {
        let ok = extract_provider_success_output(
            "agy",
            r#"{"status":"SUCCESS","response":"Fixed the bug.","usage":{"input_tokens":100,"output_tokens":20}}"#,
            false,
        );
        match ok {
            ProviderSuccessOutcome::Reply { summary, reply_text } => {
                assert_eq!(summary, "Fixed the bug.");
                assert_eq!(reply_text, "Fixed the bug.");
            }
            ProviderSuccessOutcome::Failed(err) => panic!("unexpected failure: {err}"),
        }

        let empty_reply = extract_provider_success_output(
            "agy",
            r#"{"status":"SUCCESS","response":"","usage":{"input_tokens":14183,"output_tokens":483}}"#,
            false,
        );
        assert!(matches!(
            empty_reply,
            ProviderSuccessOutcome::Failed(ref msg) if msg.contains("agy_empty_reply") && !msg.contains('{')
        ));

        let empty_out = extract_provider_success_output("agy", "   \n", false);
        assert!(matches!(
            empty_out,
            ProviderSuccessOutcome::Failed(ref msg) if msg.contains("agy_empty_output")
        ));

        let status_fail = extract_provider_success_output(
            "agy",
            r#"{"status":"FAILED","response":"quota exceeded"}"#,
            false,
        );
        assert!(matches!(
            status_fail,
            ProviderSuccessOutcome::Failed(ref msg) if msg.contains("agy_status_failed") && !msg.contains('{')
        ));
    }

    #[test]
    fn claude_and_codex_unwrap_json_envelopes_while_preserving_plain_text() {
        let claude = extract_provider_success_output(
            "claude",
            r#"{"type":"result","subtype":"success","is_error":false,"result":"All checks passed"}"#,
            false,
        );
        match claude {
            ProviderSuccessOutcome::Reply { summary, reply_text } => {
                assert_eq!(summary, "All checks passed");
                assert_eq!(reply_text, "All checks passed");
            }
            ProviderSuccessOutcome::Failed(err) => panic!("unexpected failure: {err}"),
        }

        let codex = extract_provider_success_output(
            "codex",
            concat!(
                r#"{"type":"item.completed","item":{"type":"agent_message","text":"Codex reply"}}"#,
                "\n",
                r#"{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":5}}"#
            ),
            false,
        );
        match codex {
            ProviderSuccessOutcome::Reply { summary, reply_text } => {
                assert_eq!(summary, "Codex reply");
                assert_eq!(reply_text, "Codex reply");
            }
            ProviderSuccessOutcome::Failed(err) => panic!("unexpected failure: {err}"),
        }

        let plain = extract_provider_success_output("claude", "plain output", false);
        match plain {
            ProviderSuccessOutcome::Reply { summary, .. } => assert_eq!(summary, "plain output"),
            ProviderSuccessOutcome::Failed(err) => panic!("unexpected failure: {err}"),
        }
    }
}
