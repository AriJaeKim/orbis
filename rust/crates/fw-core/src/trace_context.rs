//! W3C Trace Context v00. Only validated ASCII ever reaches a wire or child environment.
use std::{
    cell::RefCell,
    collections::VecDeque,
    marker::PhantomData,
    rc::Rc,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

static ALLOW_ENV_FALLBACK: AtomicBool = AtomicBool::new(true);

/// Disables process-environment `TRACEPARENT`/`TRACESTATE` fallback for `Span::outbound`.
/// Long-lived daemon processes call this at startup so contextless background spans
/// never attach to a stale trace inherited from the launching shell or command.
pub fn disable_env_fallback() {
    ALLOW_ENV_FALLBACK.store(false, Ordering::Relaxed);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceContext {
    trace: u128,
    span: u64,
    flags: u8,
    state: String,
}

fn random<const N: usize>() -> [u8; N] {
    loop {
        let mut bytes = [0; N];
        getrandom::fill(&mut bytes).expect("system randomness unavailable");
        if bytes != [0; N] {
            return bytes;
        }
    }
}

fn key_part(s: &str, max: usize, tenant: bool) -> bool {
    let lower = |b: u8| b.is_ascii_lowercase() || (tenant && b.is_ascii_digit());
    s.len() <= max
        && s.bytes().next().is_some_and(lower)
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_*/-".contains(&b))
}

/// Reject the whole list on a malformed or duplicate member.
pub fn sanitize_state(raw: &str) -> Option<String> {
    if raw.len() > 512 {
        return None;
    }
    let mut keys = Vec::new();
    let mut result = String::new();
    for member in raw.split(',') {
        let (key, value) = member.trim_matches([' ', '\t']).split_once('=')?;
        let key = key.trim_end_matches([' ', '\t']);
        let value = value.trim_start_matches([' ', '\t']);
        let valid = match key.split_once('@') {
            Some((tenant, system)) => key_part(tenant, 241, true) && key_part(system, 14, false),
            None => key_part(key, 256, false),
        };
        if !valid
            || keys.len() == 32
            || keys.contains(&key)
            || !(1..=256).contains(&value.len())
            || !value.bytes().all(|b| (32..=126).contains(&b) && b != b'=')
        {
            return None;
        }
        if !keys.is_empty() {
            result.push(',');
        }
        keys.push(key);
        result.push_str(key);
        result.push('=');
        result.push_str(value);
    }
    Some(result)
}

impl TraceContext {
    pub fn root() -> Self {
        Self {
            trace: u128::from_be_bytes(random()),
            span: u64::from_be_bytes(random()),
            flags: 0,
            state: String::new(),
        }
    }
    /// Invalid state is discarded independently of an otherwise valid parent.
    pub fn parse(parent: &str, state: &str) -> Option<Self> {
        let mut parts = parent.split('-');
        if parent.len() != 55 || parts.next()? != "00" {
            return None;
        }
        let mut field = |len| {
            parts.next().filter(|v| {
                v.len() == len && v.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
            })
        };
        let trace = u128::from_str_radix(field(32)?, 16).ok()?;
        let span = u64::from_str_radix(field(16)?, 16).ok()?;
        let flags = u8::from_str_radix(field(2)?, 16).ok()?;
        (trace != 0 && span != 0).then(|| Self {
            trace,
            span,
            flags,
            state: sanitize_state(state).unwrap_or_default(),
        })
    }
    pub fn from_headers(head: &[u8]) -> Option<Self> {
        let mut parent = None;
        let mut state = String::new();
        let mut invalid = false;
        for line in head.split(|b| *b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                break;
            }
            let Some(i) = line.iter().position(|b| *b == b':') else {
                continue;
            };
            let name = &line[..i];
            let value = || {
                std::str::from_utf8(&line[i + 1..])
                    .ok()
                    .map(|v| v.trim_matches([' ', '\t']))
            };
            if name.eq_ignore_ascii_case(b"traceparent") {
                if parent.replace(value()?).is_some() {
                    return None;
                }
            } else if name.eq_ignore_ascii_case(b"tracestate") && !invalid {
                if !state.is_empty() {
                    state.push(',');
                }
                match value() {
                    Some(v) if !v.is_empty() && state.len() + v.len() <= 512 => state.push_str(v),
                    _ => invalid = true,
                }
            }
        }
        Self::parse(parent?, if invalid { "" } else { &state })
    }
    pub fn from_env() -> Option<Self> {
        Self::parse(
            &std::env::var("TRACEPARENT").ok()?,
            &std::env::var("TRACESTATE").unwrap_or_default(),
        )
    }
    pub fn child_span(&self) -> Self {
        Self {
            span: u64::from_be_bytes(random()),
            ..self.clone()
        }
    }
    pub fn traceparent(&self) -> String {
        format!(
            "00-{:032x}-{:016x}-{:02x}",
            self.trace, self.span, self.flags
        )
    }
    pub fn tracestate(&self) -> &str {
        &self.state
    }
    pub fn headers(&self) -> String {
        let mut out = format!("traceparent: {}\r\n", self.traceparent());
        if !self.state.is_empty() {
            out.push_str(&format!("tracestate: {}\r\n", self.state));
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hop {
    Daemon,
    Peer,
    Hook,
    Delegate,
    Mcp,
    Cli,
}
#[derive(Clone, Debug)]
pub struct Record {
    pub finished_at: chrono::DateTime<chrono::Utc>,
    pub trace_id: u128,
    pub span_id: u64,
    pub parent_span_id: Option<u64>,
    pub hop: Hop,
    pub duration_ms: u128,
    pub status: &'static str,
}
pub const CAPACITY: usize = 1024;
static RECORDS: Mutex<VecDeque<Record>> = Mutex::new(VecDeque::new());
pub fn records() -> Vec<Record> {
    RECORDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .cloned()
        .collect()
}
thread_local! {
    static HTTP_ERROR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static ACTIVE: RefCell<Option<TraceContext>> = const { RefCell::new(None) };
}

pub fn current() -> Option<TraceContext> {
    ACTIVE.with_borrow(Clone::clone)
}

pub fn response_status(status: u16) {
    HTTP_ERROR.set(status >= 400);
}

/// Restore a captured parent for the lifetime of a synchronous worker.
pub struct WorkerContext(Option<TraceContext>, PhantomData<Rc<()>>);
impl WorkerContext {
    pub fn enter(parent: Option<TraceContext>) -> Self {
        Self(ACTIVE.replace(parent), PhantomData)
    }
}
impl Drop for WorkerContext {
    fn drop(&mut self) {
        ACTIVE.replace(self.0.take());
    }
}

pub fn mcp_headers() -> String {
    current()
        .unwrap_or_else(|| {
            TraceContext::from_env().map_or_else(TraceContext::root, |p| p.child_span())
        })
        .headers()
}

/// A synchronous scope. Capture current() before moving work to another thread.
pub struct Span {
    context: TraceContext,
    previous: Option<TraceContext>,
    parent: Option<u64>,
    hop: Hop,
    start: Instant,
    previous_error: bool,
    status: &'static str,
    _local: PhantomData<Rc<()>>,
}
impl Span {
    pub fn start(hop: Hop, parent: Option<TraceContext>) -> Self {
        let context = parent
            .as_ref()
            .map_or_else(TraceContext::root, TraceContext::child_span);
        let previous = ACTIVE.replace(Some(context.clone()));
        Self {
            context,
            previous,
            previous_error: HTTP_ERROR.replace(false),
            parent: parent.map(|p| p.span),
            hop,
            start: Instant::now(),
            status: "ok",
            _local: PhantomData,
        }
    }
    pub fn outbound(hop: Hop) -> Self {
        let parent = current().or_else(|| {
            if ALLOW_ENV_FALLBACK.load(Ordering::Relaxed) {
                TraceContext::from_env()
            } else {
                None
            }
        });
        Self::start(hop, parent)
    }
    pub fn context(&self) -> &TraceContext {
        &self.context
    }
    pub fn set_success(&mut self, ok: bool) {
        self.status = if ok { "ok" } else { "error" };
    }
}
fn append(queue: &mut VecDeque<Record>, record: Record) {
    if queue.len() == CAPACITY {
        queue.pop_front();
    }
    queue.push_back(record);
}
impl Drop for Span {
    fn drop(&mut self) {
        ACTIVE.replace(self.previous.take());
        let record = Record {
            finished_at: chrono::Utc::now(),
            trace_id: self.context.trace,
            span_id: self.context.span,
            parent_span_id: self.parent,
            hop: self.hop,
            duration_ms: self.start.elapsed().as_millis(),
            status: if HTTP_ERROR.replace(self.previous_error) || std::thread::panicking() {
                "error"
            } else {
                self.status
            },
        };
        append(
            &mut RECORDS.lock().unwrap_or_else(|e| e.into_inner()),
            record,
        );
    }
}

#[cfg(test)]
mod tests;
