//! One `agy` process and the stream-json events it exchanges with the daemon.
use super::*;
use std::io::{BufRead, BufReader, Read as _};

pub(super) type Spawner = dyn Fn(&mut Command) -> io::Result<Proc> + Send + Sync;

const MAX_QUEUED_LINES: usize = 256;

pub(super) enum Read {
    Line(Vec<u8>),
    Waiting,
    Closed,
}

/// Fields drop in order: input closes, the process tree is killed, then its home is deleted.
pub(super) struct Proc {
    input: Option<mpsc::SyncSender<String>>,
    lines: mpsc::Receiver<Vec<u8>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    /// Counters of the previous result. The CLI reports totals for the whole session.
    totals: Map<String, Value>,
    _child: Box<dyn Send>,
    pub(super) home: Option<PrivateHome>,
}

impl Proc {
    pub(super) fn new(
        input: mpsc::SyncSender<String>,
        lines: mpsc::Receiver<Vec<u8>>,
        stderr: Arc<Mutex<Vec<u8>>>,
        child: Box<dyn Send>,
    ) -> Self {
        Self { input: Some(input), lines, stderr, totals: Map::new(), _child: child, home: None }
    }

    /// Discard events left over from the previous turn. False once the process has ended.
    pub(super) fn usable(&self) -> bool {
        for _ in 0..MAX_QUEUED_LINES {
            match self.lines.try_recv() {
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => return false,
            }
        }
        false
    }

    /// One outstanding turn per process. Refuse a full queue before handoff
    /// so the caller can retire a stalled child without blocking on stdin.
    pub(super) fn send(&self, prompt: &str) -> bool {
        let frame = json!({"event": "user", "message": {"content": prompt}});
        self.input.as_ref().is_some_and(|input| input.try_send(format!("{frame}\n")).is_ok())
    }

    pub(super) fn close_input(&mut self) {
        self.input = None;
    }

    pub(super) fn next(&self, wait: Duration) -> Read {
        match self.lines.recv_timeout(wait) {
            Ok(line) => Read::Line(line),
            Err(mpsc::RecvTimeoutError::Timeout) => Read::Waiting,
            Err(mpsc::RecvTimeoutError::Disconnected) => Read::Closed,
        }
    }

    pub(super) fn wait_closed(&self, until: Instant) {
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || matches!(self.next(left), Read::Closed) {
                return;
            }
        }
    }

    pub(super) fn stderr(&self) -> Vec<u8> {
        self.stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    pub(super) fn clear_stderr(&self) {
        self.stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    }

    /// Replace the session totals in a result with the amounts of this turn.
    pub(super) fn usage_for_turn(&mut self, event: &mut Value) {
        let Some(result) = event.get_mut("result").and_then(Value::as_object_mut) else { return };
        let mut fields: Vec<(String, &mut Value)> = Vec::new();
        for (key, value) in result {
            match key.as_str() {
                "usage" => fields.extend(value.as_object_mut().into_iter().flatten()
                    .map(|(name, count)| (format!("usage.{name}"), count))),
                "duration_seconds" | "total_cost_usd" => fields.push((key.clone(), value)),
                _ => {}
            }
        }
        for (key, value) in fields {
            let Some(before) = self.totals.insert(key, value.clone()) else { continue };
            let whole = value.as_u64().zip(before.as_u64());
            let part = value.as_f64().zip(before.as_f64());
            if let Some((now, before)) = whole {
                *value = json!(now.saturating_sub(before));
            } else if let Some((now, before)) = part {
                *value = json!((now - before).max(0.0));
            }
        }
    }
}

/// Close the input of every process, wait briefly for them to exit, then kill what is left.
pub(super) fn retire(mut procs: Vec<Proc>) {
    procs.iter_mut().for_each(Proc::close_input);
    let until = Instant::now() + EXIT_GRACE;
    for proc in &procs {
        proc.wait_closed(until);
    }
}

pub(super) fn spawn(cmd: &mut Command) -> io::Result<Proc> {
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = ChildGuard::spawn_in_tree(cmd)?;
    let pipes = child.child_mut();
    let (Some(mut stdin), Some(stdout), Some(mut stderr)) =
        (pipes.stdin.take(), pipes.stdout.take(), pipes.stderr.take())
    else {
        return Err(io::ErrorKind::BrokenPipe.into());
    };
    let (input, prompts) = mpsc::sync_channel::<String>(1);
    thread::spawn(move || {
        for prompt in prompts {
            if stdin.write_all(prompt.as_bytes()).and_then(|()| stdin.flush()).is_err() {
                return;
            }
        }
    });
    let (events, lines) = mpsc::sync_channel(MAX_QUEUED_LINES);
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let limit = MAX_CLI_PROMPT_OUTPUT_BYTES as u64 + 1;
        loop {
            let mut line = Vec::new();
            match reader.by_ref().take(limit).read_until(b'\n', &mut line) {
                Ok(read) if read > 0 && (read as u64) < limit => {}
                _ => return,
            }
            if !line.trim_ascii().is_empty() && events.send(line.trim_ascii().to_vec()).is_err() {
                return;
            }
        }
    });
    let errors = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&errors);
    thread::spawn(move || {
        let mut chunk = [0; 4096];
        while let Ok(read @ 1..) = stderr.read(&mut chunk) {
            let mut kept = sink.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let room = MAX_CLI_STDERR_BYTES.saturating_sub(kept.len());
            kept.extend_from_slice(&chunk[..read.min(room)]);
        }
    });
    Ok(Proc::new(input, lines, errors, Box::new(child)))
}

#[derive(Clone, Copy)]
pub(super) enum Event {
    /// The session opened or echoed the prompt. The model has not been asked yet.
    Setup,
    Reply,
    Result,
    Error,
    Other,
}

impl Event {
    pub(super) fn of(event: &Value) -> Self {
        match event["event"].as_str() {
            Some("init") => Self::Setup,
            Some("result") => Self::Result,
            Some("error") => Self::Error,
            Some("step_update") => match event["step_update"]["step_type"].as_str() {
                Some("user_input") => Self::Setup,
                Some("agent_response") => Self::Reply,
                _ => Self::Other,
            },
            _ => Self::Other,
        }
    }

    pub(super) fn conversation_id(event: &Value) -> Option<&str> {
        let name = event["event"].as_str()?;
        event["conversation_id"].as_str().or_else(|| event[name]["conversation_id"].as_str())
    }
}
