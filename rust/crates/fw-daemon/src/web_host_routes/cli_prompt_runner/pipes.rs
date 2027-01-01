//! Child pipe handling for [`StdCliPromptRunner`]: prompt delivery and output capture.

use super::*;
use fw_meters::pty_query_responder::PtyQueryResponder;

pub(super) fn write_input(
    stdin: Option<impl Write + Send + 'static>,
    prompt: String,
    handoff: &mut dyn FnMut(),
) -> Result<mpsc::Receiver<io::Result<()>>, PromptError> {
    let mut stdin = stdin.ok_or_else(|| PromptError::Backend("cli_stdin_unavailable".into()))?;
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .spawn(move || {
            let result = stdin.write_all(prompt.as_bytes());
            drop(stdin);
            let _ = tx.send(result);
        })
        .map_err(|_| PromptError::Backend("cli_stdin_write_failed".into()))?;
    handoff();
    Ok(rx)
}

pub(super) fn confirm_input(
    input: mpsc::Receiver<io::Result<()>>,
    remaining_wait: impl Fn() -> Option<(&'static str, Duration)>,
    timeout_err: impl Fn(&'static str) -> PromptError,
) -> Result<(), PromptError> {
    loop {
        if thread_prompt_interrupted() {
            return Err(PromptError::InvalidInput("prompt_interrupted".into()));
        }
        let Some((code, remaining)) = remaining_wait() else {
            return Err(timeout_err("cli_idle_timeout"));
        };
        let interval = remaining.min(Duration::from_millis(20));
        match input.recv_timeout(interval) {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(PromptError::Backend("cli_stdin_write_failed".into()));
            }
            Err(mpsc::RecvTimeoutError::Timeout) if interval == remaining => {
                return Err(timeout_err(code));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

pub(super) struct NonWsTracker<R> {
    pub(super) inner: R,
    pub(super) flag: Arc<AtomicBool>,
}

impl<R: Read> Read for NonWsTracker<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 && !self.flag.load(Ordering::Relaxed) && buf[..n].iter().any(|b| !b.is_ascii_whitespace()) {
            self.flag.store(true, Ordering::Release);
        }
        Ok(n)
    }
}

/// Removes the terminal queries it recognises from the output and answers them.
/// Every other byte passes through unchanged. Without a reply sink the queries are only
/// removed, because a one-shot prompt closes stdin.
pub(super) struct TerminalQueryReader<R> {
    inner: R,
    responder: PtyQueryResponder,
    replies: Option<Box<dyn Write + Send>>,
    /// Output that is ready to return but did not fit the last buffer.
    ready: Vec<u8>,
}

impl<R: Read> TerminalQueryReader<R> {
    pub(super) fn new(inner: R, replies: Option<Box<dyn Write + Send>>) -> Self {
        Self { inner, responder: PtyQueryResponder::new(), replies, ready: Vec::new() }
    }
}

impl<R: Read> Read for TerminalQueryReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // A read that held only queries must not look like the end of the output.
        while self.ready.is_empty() && !buf.is_empty() {
            let n = self.inner.read(buf)?;
            if n == 0 {
                self.responder.finish(&mut self.ready);
                break;
            }
            let reply = self.responder.strip(&buf[..n], &mut self.ready);
            if !reply.is_empty()
                && let Some(sink) = &mut self.replies
                && sink.write_all(&reply).and_then(|()| sink.flush()).is_err()
            {
                // The child closed its input. Its output is still good.
                self.replies = None;
            }
        }
        let n = self.ready.len().min(buf.len());
        buf[..n].copy_from_slice(&self.ready[..n]);
        self.ready.drain(..n);
        Ok(n)
    }
}

// Backpressure the child instead of dropping trace lines (including replay
// blockers). The detached pump unblocks when timeout/cancellation drops rx.
pub(super) const STDOUT_QUEUE: usize = 16;

pub(super) fn stdout_channel() -> (mpsc::SyncSender<StdoutMsg>, mpsc::Receiver<StdoutMsg>) {
    mpsc::sync_channel(STDOUT_QUEUE)
}

pub(super) fn pump_stdout_pipe(
    reader: impl Read, max_out: usize, stream_json: bool, streaming: bool,
    started: Instant, activity: &std::sync::atomic::AtomicU64, tx: &mpsc::SyncSender<StdoutMsg>,
) {
    let mut send_line = |line: &[u8]| { let _ = tx.send(StdoutMsg::Line(line.to_vec())); };
    let on_line: Option<&mut LineSink<'_>> = streaming.then_some(&mut send_line as &mut LineSink<'_>);
    let msg = match read_and_stream_stdout(
        TerminalQueryReader::new(reader, None), max_out, stream_json, on_line, || { let _ = tx.send(StdoutMsg::Repetition); }, started, activity,
    ) {
        Ok(capture) => StdoutMsg::Done(capture),
        Err(capture) => StdoutMsg::ReadError(capture),
    };
    let _ = tx.send(msg);
}

pub(super) fn record_cli_stream_outcome(
    trace: Option<(&str, &PromptTraceStore)>, reports_tools: bool, stdout_ok: bool, stderr_ok: bool,
) {
    let Some((pid, store)) = trace else { return };
    if !stdout_ok || !stderr_ok {
        store.block_replay(pid);
    } else if reports_tools {
        store.cli_stream_complete(pid);
    }
}
