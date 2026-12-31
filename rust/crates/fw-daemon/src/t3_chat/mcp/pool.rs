//! Reuse one authenticated local T3 session for calls that follow each other.
//!
//! Opening a session starts the T3 CLI, which takes most of the time of a send. A session is
//! checked out by one caller at a time and is returned only after a complete reply. Any
//! failure closes it. A tool call is never sent twice.
use super::{
    CLEANUP_TIMEOUT, Failure, Instant, PROTOCOL, Path, SEND_TIMEOUT, Value, client::LocalClient, json, wire,
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

/// The grant lasts one minute. Leave room for a full call before it ends.
const MAX_AGE: Duration = Duration::from_secs(40);
const PING_TIMEOUT: Duration = Duration::from_secs(1);

pub(super) static SHARED: Pool = Pool::new();

pub(super) struct Call<'a> {
    pub(super) port: u16,
    pub(super) name: &'a str,
    pub(super) args: Value,
    pub(super) recheck: Option<&'a dyn Fn(bool) -> bool>,
    /// Set only for calls that stop work. ESTOP must never prevent those.
    pub(super) during_estop: bool,
}

struct Session {
    /// Only taken on drop.
    client: Option<LocalClient>,
    port: u16,
    version: &'static str,
    session: Option<String>,
    last_id: u64,
    born: Instant,
    /// The T3 server run that issued this session.
    runtime: blake3::Hash,
    epoch: u64,
}

struct State {
    idle: BTreeMap<PathBuf, Session>,
    /// Advances when every session must end, including those checked out.
    epoch: u64,
    watching: bool,
}

pub(super) struct Pool(Mutex<State>);

impl Session {
    /// Authenticate and initialize. Nothing here can run a tool.
    fn open(
        runtime: blake3::Hash,
        epoch: u64,
        dir: &Path,
        call: &Call<'_>,
        open: impl FnOnce() -> Option<LocalClient>,
    ) -> Result<(Self, Instant), Failure> {
        // Count the age from before the grant was issued.
        let born = Instant::now();
        let client = open().ok_or(Failure::Unavailable)?;
        // Initialization and the tool call share one limit.
        let deadline = Instant::now() + SEND_TIMEOUT;
        let mut session = Self {
            client: Some(client), port: call.port, version: PROTOCOL, session: None, last_id: 0,
            born, runtime, epoch,
        };
        // The CLI and daemon must still agree on the local server after issuance.
        if super::super::runtime_digest(dir, call.port) != Some(runtime) {
            // No tools/call was sent, but do not switch transports on a different runtime.
            return Err(Failure::RuntimeChanged);
        }
        if call.recheck.is_some_and(|check| !check(false)) {
            return Err(Failure::NotSendable);
        }
        let params = json!({
            "protocolVersion": PROTOCOL, "capabilities": {},
            "clientInfo":{"name":"orbis-chat","version":env!("CARGO_PKG_VERSION")}
        });
        let initial = session
            .request("initialize", params, deadline, None)
            .map_err(|_| Failure::Unavailable)?;
        session.version = match initial["protocolVersion"].as_str() {
            Some(PROTOCOL) => PROTOCOL,
            Some("2025-03-26") => "2025-03-26",
            _ => return Err(Failure::Unavailable),
        };
        session
            .post(json!({"jsonrpc":"2.0","method":"notifications/initialized"}), deadline, None)
            .map_err(|_| Failure::Unavailable)?;
        Ok((session, deadline))
    }

    fn request(
        &mut self, method: &str, params: Value, deadline: Instant,
        recheck: Option<&dyn Fn(bool) -> bool>,
    ) -> Result<Value, Failure> {
        self.last_id += 1;
        let body = json!({"jsonrpc":"2.0", "id":self.last_id, "method":method, "params":params});
        self.post(body, deadline, recheck)
    }

    fn post(
        &mut self, body: Value, deadline: Instant, recheck: Option<&dyn Fn(bool) -> bool>,
    ) -> Result<Value, Failure> {
        let client = self.client.as_ref().ok_or(Failure::Unavailable)?;
        let mut transport = wire::Transport::new(self.port, &client.token);
        transport.version = self.version;
        transport.session = self.session.take();
        let result = transport.post(body, deadline, recheck);
        self.session = transport.session.take();
        result
    }

    fn current(&self, runtime: blake3::Hash, port: u16) -> bool {
        self.runtime == runtime && self.port == port && self.born.elapsed() < MAX_AGE
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let Some(client) = self.client.take() else { return };
        let (port, version, session) = (self.port, self.version, self.session.take());
        // Closing starts the CLI. The caller already has its result, so do not make it wait.
        // If this fails, the grant still expires within its minute.
        let _ = std::thread::Builder::new().name("t3-session-close".into()).spawn(move || {
            let mut transport = wire::Transport::new(port, &client.token);
            transport.version = version;
            transport.session = session;
            transport.close(Instant::now() + CLEANUP_TIMEOUT);
        });
    }
}

impl Pool {
    pub(super) const fn new() -> Self {
        Self(Mutex::new(State { idle: BTreeMap::new(), epoch: 0, watching: false }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn close(&self) {
        let sessions = {
            let mut state = self.state();
            state.epoch += 1;
            std::mem::take(&mut state.idle)
        };
        drop(sessions);
    }

    pub(super) fn call(
        &'static self, dir: &Path, call: Call<'_>, open: impl FnOnce() -> Option<LocalClient>,
    ) -> Result<Value, Failure> {
        let runtime = super::super::runtime_digest(dir, call.port).ok_or(Failure::RuntimeChanged)?;
        let (idle, epoch) = {
            let mut state = self.state();
            (state.idle.remove(dir), state.epoch)
        };
        // A ping proves that the server still accepts the session before anything is sent.
        let warm = idle.filter(|session| session.current(runtime, call.port)).and_then(|mut session| {
            session.request("ping", json!({}), Instant::now() + PING_TIMEOUT, None).ok()?;
            Some(session)
        });
        let (mut session, deadline) = match warm {
            Some(session) => (session, Instant::now() + SEND_TIMEOUT),
            None => Session::open(runtime, epoch, dir, &call, open)?,
        };
        // Preparing the session can span a rebind, a new question or an emergency stop.
        // Ask the caller first, so that it can record its own reason.
        if call.recheck.is_some_and(|check| !check(false)) {
            return Err(Failure::NotSendable);
        }
        // Only ESTOP advances the epoch. It may already be cleared again.
        if !call.during_estop && self.state().epoch != epoch {
            return Err(Failure::Stopped);
        }
        let params = json!({"name":call.name,"arguments":call.args});
        let tool = session.request("tools/call", params, deadline, call.recheck)?;
        self.keep(dir, session);
        Ok(tool)
    }

    fn keep(&'static self, dir: &Path, session: Session) {
        let mut state = self.state();
        if session.epoch != state.epoch || session.born.elapsed() >= MAX_AGE {
            drop(state);
            return;
        }
        if !state.watching {
            state.watching = std::thread::Builder::new()
                .name("t3-session-expiry".into())
                .spawn(move || self.expire())
                .is_ok();
        }
        // Without the watcher nothing would close an unused session.
        let replaced = if state.watching { state.idle.insert(dir.to_owned(), session) } else { Some(session) };
        drop(state);
        drop(replaced);
    }

    fn expire(&self) {
        loop {
            let mut state = self.state();
            let (old, idle) = std::mem::take(&mut state.idle)
                .into_iter()
                .partition(|(_, session)| session.born.elapsed() >= MAX_AGE);
            state.idle = idle;
            let next = state.idle.values().map(|session| MAX_AGE.saturating_sub(session.born.elapsed())).min();
            state.watching = next.is_some();
            drop(state);
            let old: BTreeMap<PathBuf, Session> = old;
            drop(old);
            match next {
                Some(wait) => std::thread::sleep(wait.max(Duration::from_millis(10))),
                None => return,
            }
        }
    }
}
