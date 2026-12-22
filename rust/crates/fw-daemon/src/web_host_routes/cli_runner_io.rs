//! Provider CLI runner I/O, timeouts and output collection.

use super::*;
use fw_core::repetition_guard::RepetitionGuard;

mod exit;
pub(super) use exit::{agy_exit_error, agy_result_error, known_agy_status};
pub(crate) use exit::{CliExit, cli_exit_failure, stderr_indicates_auth_prompt};

/// Use the operator-selected workspace or Documents for scheduled Claude runs.
/// Do not silently promote the entire profile (or the daemon's cwd) to a
/// Claude working directory. Other approved roots can be configured through
/// Claude Code's permissions.additionalDirectories setting.
pub(super) fn scheduled_claude_workspace(
    configured: Option<&Path>,
    home: Option<&Path>,
) -> Result<PathBuf, PromptError> {
    configured
        .map(Path::to_path_buf)
        .or_else(|| home.map(|home| home.join("Documents")))
        .filter(|path| path.is_absolute() && validate_dir_path(path).is_ok())
        .ok_or_else(|| PromptError::Unavailable("scheduled_workspace_unavailable".into()))
}

/// Resolve the effective CLI prompt timeout from an optional [`CLI_PROMPT_TIMEOUT_ENV`] value,
/// clamping valid integer seconds to `[MIN_CLI_PROMPT_TIMEOUT_SECS, MAX_CLI_PROMPT_TIMEOUT_SECS]`
/// and falling back to `default` when unset or unparseable.
#[must_use]
pub fn resolve_cli_prompt_timeout(default: Duration, env_val: Option<&str>) -> Duration {
    let Some(raw) = env_val.map(str::trim).filter(|s| !s.is_empty()) else {
        return default;
    };
    match raw.parse::<u64>() {
        Ok(secs) => Duration::from_secs(secs.clamp(
            MIN_CLI_PROMPT_TIMEOUT_SECS,
            MAX_CLI_PROMPT_TIMEOUT_SECS,
        )),
        Err(_) => default,
    }
}

pub(super) fn effective_cli_prompt_timeout(default: Duration) -> Duration {
    let raw = std::env::var(CLI_PROMPT_TIMEOUT_ENV).ok();
    resolve_cli_prompt_timeout(default, raw.as_deref())
}

/// Default bounded subprocess CLI prompt runner (`claude -p`, `codex exec`, `agy --print` / `gemini -p`)
/// using direct binary execution (plus safe `.cmd` / npm shim resolution on Windows),
/// `CREATE_NO_WINDOW` on Windows, [`CLI_PROMPT_TIMEOUT`] (or [`SCHEDULED_CLI_PROMPT_TIMEOUT`] for
/// scheduled turns, overridable via [`CLI_PROMPT_TIMEOUT_ENV`]), a 1 MiB stdout cap, and secret redaction.
#[derive(Debug, Clone)]
pub struct StdCliPromptRunner {
    pub(super) timeout: Duration,
    pub(super) agy_timeout: Duration,
    pub(super) max_output_bytes: usize,
    pub(super) path_override: Option<OsString>,
    /// Home whose provider configs are checked before launch, instead of the real one.
    #[cfg(test)]
    pub(super) home_override: Option<PathBuf>,
    pub(super) workspace_dir_override: Option<PathBuf>,
    pub(super) scheduled: bool,
    pub(super) managed_policy_path: PathBuf,
    pub(super) media_state: Option<PathBuf>,
    pub(super) codex_api_dir: Option<PathBuf>,
    pub(super) trace_store: Option<Arc<PromptTraceStore>>,
}

impl Default for StdCliPromptRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl StdCliPromptRunner {
    pub(super) fn output_timeout(&self, program: &str) -> Duration {
        match program {
            "agy" | "gemini" => self.agy_timeout,
            _ => self.timeout,
        }
    }

    #[must_use]
    pub fn new() -> Self {
        Self {
            timeout: effective_cli_prompt_timeout(CLI_PROMPT_TIMEOUT),
            // Zero means no deadline for interactive Gemini, including the legacy CLI.
            agy_timeout: effective_cli_prompt_timeout(Duration::ZERO),
            max_output_bytes: MAX_CLI_PROMPT_OUTPUT_BYTES,
            path_override: None,
            #[cfg(test)]
            home_override: None,
            workspace_dir_override: None,
            scheduled: false,
            managed_policy_path: managed_policy_path(PolicyPlatform::current()),
            media_state: None,
            codex_api_dir: None,
            trace_store: None,
        }
    }

    pub(crate) fn with_media_state(mut self, dir: PathBuf) -> Self {
        self.media_state = Some(dir);
        self
    }

    pub(crate) fn with_codex_api_dir(mut self, dir: PathBuf) -> Self {
        self.codex_api_dir = Some(dir);
        self
    }

    /// Re-read managed policy before any provider starts, so a limit added since
    /// admission still applies. Every task type and launch path uses this request.
    pub(super) fn launch_request(
        &self,
        request: &ResolvedPromptRequest,
    ) -> Result<ResolvedPromptRequest, PromptError> {
        let policy = fw_core::managed_policy::read_managed_policy_file(&self.managed_policy_path)
            .map_err(|_| PromptError::Unavailable(crate::managed::UNAVAILABLE.into()))?;
        if self.scheduled && request.provider == "claude" {
            schedule_runner::admission::check_scheduled_mode("claude", policy.as_ref())
                .map_err(|code| PromptError::Unavailable(code.into()))?;
        }
        let mut launch = request.clone();
        launch.agy_mode = launch.agy_mode.clamp(policy.and_then(|p| p.limits.max_runtime_mode));
        Ok(launch)
    }

    /// Construct a CLI prompt runner sized for multi-step scheduled autopilot turns using
    /// [`SCHEDULED_CLI_PROMPT_TIMEOUT`] (still honoring bounded [`CLI_PROMPT_TIMEOUT_ENV`]).
    #[must_use]
    pub fn for_scheduled() -> Self {
        Self {
            timeout: effective_cli_prompt_timeout(SCHEDULED_CLI_PROMPT_TIMEOUT),
            agy_timeout: effective_cli_prompt_timeout(SCHEDULED_CLI_PROMPT_TIMEOUT),
            scheduled: true,
            ..Self::new()
        }
    }

    /// Return the configured wall-clock timeout for this runner.
    #[must_use]
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout.max(MIN_CLI_RUNNER_TIMEOUT);
        self.agy_timeout = self.timeout;
        self
    }

    /// Override the working directory applied to spawned CLI child processes.
    #[must_use]
    pub fn with_workspace_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.workspace_dir_override = Some(dir.into());
        self
    }

    #[must_use]
    pub fn with_trace_store(mut self, store: Arc<PromptTraceStore>) -> Self {
        self.trace_store = Some(store);
        self
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn with_path_override(mut self, path: impl Into<OsString>) -> Self {
        self.path_override = Some(path.into());
        self
    }
}

// A capture limit must never close a live pipe. Even discarded bytes count as
// activity, and a writer can panic on BrokenPipe if we return before EOF.
// Returns `true` only on clean EOF; an I/O error returns `false` so callers
// never certify an incomplete stream as having zero tool calls.
pub(super) fn drain_cli_pipe(
    mut reader: impl Read,
    started: Instant,
    last_activity_ms: &std::sync::atomic::AtomicU64,
    mut consume: impl FnMut(&[u8]),
) -> bool {
    let mut chunk = [0u8; PROMPT_STDOUT_READ_CHUNK_BYTES];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => return true,
            Ok(n) => {
                last_activity_ms.store(elapsed_millis_u64(started), Ordering::Release);
                consume(&chunk[..n]);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
pub(super) fn read_bounded_pipe_with_activity(
    reader: impl Read,
    limit: usize,
    started: Instant,
    last_activity_ms: &std::sync::atomic::AtomicU64,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(limit.min(MAX_CLI_STDERR_BYTES));
    drain_cli_pipe(reader, started, last_activity_ms, |bytes| {
        out.extend_from_slice(&bytes[..bytes.len().min(limit - out.len())]);
    });
    out
}

pub(super) fn elapsed_millis_u64(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

pub(super) fn emit_stream_line_to_trace(
    line_bytes: &[u8],
    prompt_id: &str,
    trace_store: &PromptTraceStore,
    started: Instant,
    saw_terminal: &AtomicBool,
) {
    let raw = String::from_utf8_lossy(line_bytes);
    let elapsed_ms = elapsed_millis_u64(started);
    let (events, unknown_activity) = stream_json::parse_cli_stream_line_observed(&raw);
    if unknown_activity {
        trace_store.block_replay(prompt_id);
    }
    for mut ev in events {
        if ev.kind == "done" && ev.detail.trim().is_empty() {
            continue;
        }
        if ev.elapsed_ms == 0 {
            ev.elapsed_ms = elapsed_ms;
        }
        if matches!(ev.kind.as_str(), "done" | "error") {
            saw_terminal.store(true, Ordering::Release);
        }
        trace_store.push_event(prompt_id, ev);
    }
}

pub(super) type LineSink<'a> = dyn FnMut(&[u8]) + 'a;

// Observe only response text from already parsed frames. Repeated envelopes,
// tool events, heartbeats and the terminal replay are not generated tokens.
fn observe_response(
    obj: &Map<String, Value>,
    saw_text_delta: &mut bool,
    mut observe: impl FnMut(&str),
) {
    let mut obj = obj;
    for _ in 0..2 {
        if obj.get("type").and_then(Value::as_str) != Some("stream_event") {
            break;
        }
        let Some(inner) = obj.get("event").and_then(Value::as_object) else {
            return;
        };
        obj = inner;
    }
    let kind = obj
        .get("type")
        .or_else(|| obj.get("event"))
        .and_then(Value::as_str);
    let text = match kind {
        Some("content_block_delta") => obj
            .get("delta")
            .filter(|delta| delta.get("type").and_then(Value::as_str) == Some("text_delta"))
            .and_then(|delta| delta.get("text")),
        Some("step_update") => {
            let step = obj
                .get("step_update")
                .and_then(Value::as_object)
                .unwrap_or(obj);
            if step.get("step_type").and_then(Value::as_str) != Some("agent_response") {
                return;
            }
            step.get("text_delta").or_else(|| step.get("delta"))
        }
        Some("item.completed") => obj
            .get("item")
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("agent_message"))
            .and_then(|item| item.get("text")),
        Some("message_start") => {
            *saw_text_delta = false;
            return;
        }
        // Claude replays streamed text in the assistant summary; scope dedup per message.
        Some("assistant") => {
            if !std::mem::take(saw_text_delta)
                && let Some(blocks) = obj
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .or_else(|| obj.get("content"))
                    .and_then(Value::as_array)
            {
                for block in blocks {
                    if block.get("type").and_then(Value::as_str) == Some("text")
                        && let Some(text) = block.get("text").and_then(Value::as_str)
                    {
                        observe(text);
                    }
                }
            }
            return;
        }
        Some("message")
            if obj
                .get("role")
                .and_then(Value::as_str)
                .is_some_and(|role| !matches!(role, "assistant" | "model")) =>
        {
            return;
        }
        Some("delta" | "text" | "message") => ["text", "content", "delta", "text_delta"]
            .iter()
            .find_map(|key| obj.get(*key).filter(|v| v.is_string())),
        _ => return,
    };
    if let Some(text) = text.and_then(Value::as_str) {
        if kind == Some("content_block_delta") && !text.is_empty() {
            *saw_text_delta = true;
        }
        observe(text);
    }
}

pub(super) type CliCapture = (Vec<u8>, Vec<PathBuf>);

// Keep the normal parser and overflow sentinel for short streams and plain
// output. For verbose NDJSON, retain one complete reply frame independently
// of the trace budget. Never parse the suffix of an oversized line.
pub(super) fn read_and_stream_stdout(
    reader: impl Read,
    limit: usize,
    stream_json: bool,
    mut on_line: Option<&mut LineSink<'_>>,
    on_repetition: impl FnOnce(),
    started: Instant,
    last_activity_ms: &std::sync::atomic::AtomicU64,
) -> Result<CliCapture, CliCapture> {
    let hard_cap = limit.saturating_add(1);
    let mut guard = RepetitionGuard::default();
    let mut advisory = Some(on_repetition);
    let mut observe = |text: &str| {
        if !text.is_empty()
            && advisory.is_some()
            && guard.push_text(text).is_some()
            && let Some(report) = advisory.take()
        {
            report();
        }
    };
    if !stream_json {
        let mut out = Vec::with_capacity(hard_cap.min(MAX_CLI_STDERR_BYTES));
        let mut observed = 0;
        let clean_eof = drain_cli_pipe(reader, started, last_activity_ms, |bytes| {
            out.extend_from_slice(&bytes[..bytes.len().min(hard_cap - out.len())]);
            // Borrow the capture buffer so a split UTF-8 scalar waits for its next byte.
            while observed < out.len() {
                let pending = &out[observed..];
                match std::str::from_utf8(pending) {
                    Ok(text) => {
                        observe(text);
                        observed = out.len();
                    }
                    Err(err) => {
                        if let Ok(prefix) = std::str::from_utf8(&pending[..err.valid_up_to()]) {
                            observe(prefix);
                        }
                        observed += err.valid_up_to();
                        let Some(invalid) = err.error_len() else {
                            break;
                        };
                        observed += invalid;
                    }
                }
            }
        });
        let capture = (out, Vec::new());
        return if clean_eof { Ok(capture) } else { Err(capture) };
    }

    let mut images = Vec::new();
    let mut lost_frame = false;
    let mut out = Vec::new();
    let mut line = Vec::new();
    let mut overflowed = false;
    let mut reply = Vec::new();
    let mut trace_remaining = limit;
    let mut reported_gap = false;
    let mut saw_text_delta = false;
    let mut finish_line = |line: &[u8], overflowed: bool| {
        // Empty lines are otherwise ignored. Signal a trace gap once so
        // Auto cannot replay a turn with an unobserved tool call.
        if !reported_gap && (overflowed || line.len() > MAX_STREAM_LINE_BYTES || line.len() > trace_remaining)
            && let Some(send) = on_line.as_mut()
        {
            reported_gap = true;
            send(&[]);
        }
        if overflowed {
            lost_frame = true;
            reply.clear();
            return;
        }
        if line.is_empty() {
            return;
        }
        // Bound the total queued trace data even when the child writes indefinitely.
        if line.len() <= MAX_STREAM_LINE_BYTES
            && line.len() <= trace_remaining
            && let Some(send) = on_line.as_mut()
        {
            send(line);
        }
        trace_remaining = trace_remaining.saturating_sub(line.len() + 1);
        if let Ok(Value::Object(obj)) = serde_json::from_slice(line) {
            // Keep only bounded paths, independently of the reply and trace budgets.
            super::generated_media::collect(&mut images, &obj);
            observe_response(&obj, &mut saw_text_delta, &mut observe);
            let kind = obj
                .get("type")
                .or_else(|| obj.get("event"))
                .and_then(Value::as_str);
            if matches!(
                kind,
                Some(
                    "result"
                        | "done"
                        | "complete"
                        | "completed"
                        | "error"
                        | "turn.failed"
                        | "assistant"
                )
            ) || (kind == Some("item.completed")
                && obj
                    .get("item")
                    .and_then(|item| item.get("type"))
                    .and_then(Value::as_str)
                    == Some("agent_message"))
            {
                reply.clear();
                reply.extend_from_slice(line);
            }
        }
    };
    let clean_eof = drain_cli_pipe(reader, started, last_activity_ms, |bytes| {
        out.extend_from_slice(&bytes[..bytes.len().min(hard_cap - out.len())]);
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            let content = part.strip_suffix(b"\n").unwrap_or(part);
            if content.len() > limit - line.len() {
                overflowed = true;
            } else if !overflowed {
                line.extend_from_slice(content);
            }
            if part.ends_with(b"\n") {
                finish_line(&line, overflowed);
                line.clear();
                overflowed = false;
            }
        }
    });
    finish_line(&line, overflowed);
    if !clean_eof && !reported_gap
        && let Some(send) = on_line.as_mut()
    {
        send(&[]);
    }
    // An image-only completion can have no agent_message at all. Never
    // use an image to turn a discarded oversized frame into success.
    if out.len() > limit && (!reply.is_empty() || (!lost_frame && !images.is_empty())) {
        out = reply;
    }
    let capture = (out, images);
    if clean_eof { Ok(capture) } else { Err(capture) }
}

pub(super) enum StdoutMsg {
    Repetition,
    Line(Vec<u8>),
    Done(CliCapture),
    ReadError(CliCapture),
}

#[cfg(test)]
pub(super) fn extract_cli_stream_reply(raw_out: &str) -> Result<String, PromptError> {
    extract_cli_stream_reply_with_usage(raw_out, None)
}

pub(super) fn extract_cli_stream_reply_with_usage(
    raw_out: &str,
    mut api_usage: Option<&mut Value>,
) -> Result<String, PromptError> {
    let trimmed = raw_out.trim();
    if trimmed.is_empty() {
        return Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()));
    }

    let mut last_done_text: Option<String> = None;
    let mut codex_agent_messages: Vec<String> = Vec::new();
    let mut deltas: Vec<String> = Vec::new();
    let mut has_token_deltas = false;
    let mut last_error_text: Option<String> = None;

    for line in trimmed.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) {
            let kind = obj
                .get("type")
                .or_else(|| obj.get("event"))
                .and_then(Value::as_str);
            if obj.get("event").and_then(Value::as_str) == Some("result")
                && let Some(error) = agy_result_error(&obj)
            {
                return Err(error);
            }
            match kind {
                Some("result" | "done" | "complete" | "completed") => {
                    let is_err = obj
                        .get("is_error")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                        || obj
                            .get("subtype")
                            .and_then(Value::as_str)
                            .is_some_and(|s| s.to_ascii_lowercase().contains("error"))
                        || obj
                            .get("result")
                            .and_then(Value::as_object)
                            .and_then(|r| r.get("status"))
                            .and_then(Value::as_str)
                            .is_some_and(|s| {
                                matches!(s.to_ascii_uppercase().as_str(), "FAILED" | "ERROR")
                            });
                    let text = if obj.get("event").and_then(Value::as_str) == Some("result") {
                        agy_reply_text(&obj).unwrap_or_default().to_owned()
                    } else {
                        extract_result_text_from_obj(&obj)
                    };
                    if is_err {
                        last_error_text = Some(if text.is_empty() { "cli_result_error".into() } else { text });
                    } else if !text.is_empty() {
                        last_done_text = Some(text);
                    }
                    continue;
                }
                Some("init") => {
                    continue;
                }
                Some("step_update") => {
                    let step_obj = obj
                        .get("step_update")
                        .and_then(Value::as_object)
                        .unwrap_or(&obj);
                    if step_obj.get("step_type").and_then(Value::as_str) == Some("agent_response")
                        && step_obj.get("text_delta").and_then(Value::as_str).is_some()
                    {
                        has_token_deltas = true;
                    }
                }
                Some("item.completed") => {
                    if let Some(item) = obj.get("item").and_then(Value::as_object)
                        && item.get("type").and_then(Value::as_str) == Some("agent_message")
                        && let Some(text) = item
                            .get("text")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        codex_agent_messages.push(text.to_owned());
                        continue;
                    }
                }
                Some("turn.completed") => {
                    // API profiles suppress raw streaming. Carry only numeric turn counters
                    // into the terminal event after the assembled reply has been scrubbed.
                    if let Some(fields) = api_usage.as_deref_mut() {
                        *fields = stream_json_object::turn_usage(&obj);
                    }
                    continue;
                }
                Some("content_block_delta") => {
                    has_token_deltas = true;
                }
                _ => {
                    if let Some(status) = obj.get("status").and_then(Value::as_str) {
                        let upper = status.to_ascii_uppercase();
                        if matches!(upper.as_str(), "SUCCESS" | "OK") {
                            let text = extract_result_text_from_obj(&obj);
                            if !text.is_empty() {
                                last_done_text = Some(text);
                                continue;
                            }
                        } else if matches!(upper.as_str(), "FAILED" | "ERROR") {
                            let text = extract_result_text_from_obj(&obj);
                            last_error_text = Some(if text.is_empty() {
                                format!("cli_status_{}", status.to_ascii_lowercase())
                            } else {
                                text
                            });
                            continue;
                        }
                    }
                }
            }
        }

        for ev in parse_cli_stream_line(line) {
            if ev.kind == "delta" && !ev.detail.is_empty() {
                deltas.push(ev.detail);
            } else if ev.kind == "error" && !ev.detail.is_empty() {
                last_error_text = Some(ev.detail);
            }
        }
    }

    if let Some(done) = last_done_text.filter(|s| !s.trim().is_empty()) {
        return Ok(secrets::redact_string(done.trim()));
    }
    if !codex_agent_messages.is_empty() {
        return Ok(secrets::redact_string(
            codex_agent_messages.join("\n").trim(),
        ));
    }
    if !deltas.is_empty() {
        let joined = if has_token_deltas {
            deltas.concat()
        } else {
            deltas.join("\n")
        };
        let redacted = secrets::redact_string(joined.trim());
        if !redacted.is_empty() {
            return Ok(redacted);
        }
    }
    if let Some(err) = last_error_text {
        let redacted = secrets::redact_string(&err);
        // Keep a structured category at the parser boundary so Auto can still retry locally.
        let tagged = if BackendFailure::classify(&redacted) == BackendFailure::Unknown {
            format!("cli_error: {redacted}")
        } else {
            redacted
        };
        return Err(PromptError::Backend(tagged));
    }
    // Plain text is already collected as deltas. A lifecycle-only stream has no reply.
    Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    #[test]
    fn noisy_codex_stream_keeps_bounded_images_with_or_without_text() {
        let limit = MAX_CLI_PROMPT_OUTPUT_BYTES;
        let status = format!("{{\"type\":\"init\",\"detail\":\"{}\"}}\n", "a".repeat(8192));
        let noise = status.repeat(limit / status.len() + 1);
        let image = r#"{"type":"item.completed","item":{"type":"image_generation","savedPath":"one.png"}}"#;
        let message = r#"{"type":"item.completed","item":{"type":"agent_message","text":"done"}}"#;
        for tail in ["", message] {
            let input = format!("{image}\n{noise}{image}\n{tail}");
            assert!(input.len() > limit);
            let (bytes, images) = read_and_stream_stdout(
                input.as_bytes(), limit, true, None, || {}, Instant::now(), &AtomicU64::new(0),
            ).unwrap();
            assert_eq!(bytes, tail.as_bytes());
            assert_eq!(images, [PathBuf::from("one.png")]);
        }
    }

    #[test]
    fn normal_chunks_and_repeated_status_frames_are_quiet() {
        let status = "{\"type\":\"status\",\"message\":\"still working\"}\n".repeat(10);
        let text = "Checking the first file.\nPreparing a summary.\nThe final check passed.\n";
        let stream = format!(
            "{status}{{\"type\":\"delta\",\"text\":\"{0}\"}}\n{status}",
            text.trim().replace('\n', " ")
        );
        for (input, json) in [(text, false), (&stream, true)] {
            let (a, b) = input.as_bytes().split_at(input.len() / 2);
            let (out, _) = read_and_stream_stdout(
                a.chain(b),
                input.len(),
                json,
                None,
                || panic!("unexpected repetition advisory"),
                Instant::now(),
                &AtomicU64::new(0),
            ).unwrap();
            assert_eq!(out, input.as_bytes());
        }
    }

    #[test]
    fn repeated_deltas_warn_once_and_preserve_trace_and_final_reply() {
        let event = concat!(
            r#"{"type":"stream_event","event":{"type":"content_block_delta","#,
            r#""delta":{"type":"text_delta","text":"retry the same route\n"}}}"#,
            "\n"
        );
        let first = event.repeat(3);
        let rest = format!(
            "{}{}",
            event.repeat(6),
            r#"{"type":"result","result":"finished"}"#
        );
        let input = format!("{first}{rest}");
        let mut traces = Vec::new();
        let mut warned = false;
        let (out, _) = read_and_stream_stdout(
            first.as_bytes().chain(rest.as_bytes()),
            input.len(),
            true,
            Some(&mut |line| traces.push(line.to_vec())),
            || warned = true,
            Instant::now(),
            &AtomicU64::new(0),
        ).unwrap();
        assert!(warned);
        assert_eq!(out, input.as_bytes());
        assert!(
            traces
                .iter()
                .map(Vec::as_slice)
                .eq(input.lines().map(str::as_bytes))
        );
        assert_eq!(
            extract_cli_stream_reply(std::str::from_utf8(&out).unwrap()).unwrap(),
            "finished"
        );
    }

    #[test]
    fn assistant_summary_counts_only_without_streamed_text() {
        let line = "retry the same route\n";
        let delta = serde_json::json!({
            "type": "stream_event",
            "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": line}}
        });
        let summary = serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "text", "text": line.repeat(2)}]}
        });
        // Two lines plus their replay would falsely reach the four-line threshold,
        // while a subsequent summary-only assistant turn after a streamed turn still counts.
        let user_msg = serde_json::json!({
            "type": "message",
            "role": "user",
            "text": line.repeat(4)
        });
        let assistant_msg = serde_json::json!({
            "type": "message",
            "role": "assistant",
            "text": line.repeat(4)
        });
        for (input, expected) in [
            (format!("{delta}\n{delta}\n{summary}"), false),
            (format!("{summary}\n{summary}"), true),
            (format!("{delta}\n{delta}\n{summary}\n{summary}"), true),
            (format!("{user_msg}"), false),
            (format!("{assistant_msg}"), true),
        ] {
            let mut warned = false;
            let (out, _) = read_and_stream_stdout(
                input.as_bytes(),
                input.len(),
                true,
                None,
                || warned = true,
                Instant::now(),
                &AtomicU64::new(0),
            ).unwrap();
            assert_eq!(warned, expected);
            assert_eq!(out, input.as_bytes());
        }
    }

    #[test]
    fn plain_loop_crosses_a_split_utf8_character_and_still_drains() {
        let phrase = "try the same route \u{2603}\n";
        let input = phrase.repeat(4);
        let (a, b) = input.as_bytes().split_at(phrase.len() - 2);
        let mut reader = a.chain(b).chain(&b"extra bytes past the capture limit"[..]);
        let mut warned = false;
        let (out, _) = read_and_stream_stdout(
            &mut reader,
            input.len() - 1,
            false,
            None,
            || warned = true,
            Instant::now(),
            &AtomicU64::new(0),
        ).unwrap();
        assert!(warned);
        assert_eq!(out, input.as_bytes());
        assert_eq!(reader.read(&mut [0]).unwrap(), 0);
    }
}
