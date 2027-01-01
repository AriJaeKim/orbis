use super::{Payload, PushError, Registry, Severity, registry::Lease};
use crate::{
    browser_url_policy::{UrlResolveError, resolve_url},
    preview_routes::fetch::DeadlineTcpStream,
    tls::Mode,
};
use rustls::{ClientConnection, StreamOwned, pki_types::ServerName};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, Read, Write},
    net::TcpStream,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use url::{Position, Url};

const DEVICE_QUEUE_CAPACITY: usize = 256;
const ESTOP_RESERVE: usize = 1;
// Registration saves can hold the registry through a slow disk flush.
// Only the background worker waits. Relay delivery keeps its own backoff.
const ESTOP_ADMIT_WAIT: Duration = Duration::from_secs(5);
const ESTOP_ADMIT_POLL: Duration = Duration::from_millis(100);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
const BACKOFF: [Duration; 2] = [Duration::from_millis(150), Duration::from_millis(450)];
const MAX_HEADER_BYTES: usize = 16 * 1024;

/// A 2xx acknowledges acceptance by the relay, not receipt by a phone.
pub type Delivery = Receiver<Result<u16, PushError>>;

struct Job {
    id: String,
    lease: Arc<Lease>,
    url: Url,
    payload: Payload,
    result: SyncSender<Result<u16, PushError>>,
}

/// A device has at most one in-flight request. Workers exit when their
/// queue drains, so idle registrations cost no threads.
type Queues = Arc<Mutex<BTreeMap<String, VecDeque<Job>>>>;

/// Refused ESTOP alerts. `active` and `latest` change under one lock, so an alert that
/// arrives while the worker stops is never stranded.
#[derive(Default)]
pub(super) struct EstopRetry {
    pub(super) active: bool,
    pub(super) latest: Option<(Payload, Option<Vec<String>>)>,
}

/// Takes the newest refused alert and retries it. Returns false once the worker may stop.
fn admit_latest_estop(sender: &Weak<PushSender>) -> bool {
    let next = sender.upgrade().and_then(|sender| {
        let mut retry = sender.estop_retry();
        let next = retry.latest.take();
        retry.active = next.is_some();
        next
    });
    let Some((payload, mut pending)) = next else {
        return false;
    };
    let deadline = Instant::now() + ESTOP_ADMIT_WAIT;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        thread::sleep(ESTOP_ADMIT_POLL.min(remaining));
        let Some(sender) = sender.upgrade() else {
            eprintln!("ESTOP push dropped: sender stopped");
            return false;
        };
        match sender.fan_out(&payload, pending) {
            Ok(()) => return true,
            Err(remaining) => pending = remaining,
        }
    }
    eprintln!("ESTOP push dropped: admission retries exhausted");
    true
}

pub struct PushSender {
    registry: Arc<Registry>,
    queues: Queues,
    workers: Mutex<Vec<JoinHandle<()>>>,
    estop_retry: Mutex<EstopRetry>,
}

impl PushSender {
    pub fn open(dir: &Path) -> Result<Self, PushError> {
        Self::start(Registry::open(dir, false)?)
    }

    /// Only the daemon owner may supply the relay configuration.
    pub fn open_with_relays(dir: &Path, relays: super::RelayAllowlist) -> Result<Self, PushError> {
        Self::start(Registry::with_relays(dir, false, relays)?)
    }

    pub(super) fn start(registry: Registry) -> Result<Self, PushError> {
        Ok(Self {
            registry: Arc::new(registry),
            queues: Arc::default(),
            workers: Mutex::default(),
            estop_retry: Mutex::default(),
        })
    }

    #[cfg(test)]
    pub(crate) fn loopback(
        dir: &Path,
        environment: fw_contract::environment::RuntimeEnvironment,
    ) -> Self {
        let mut registry = Registry::open(dir, true).unwrap();
        registry.environment = Some(environment);
        Self::start(registry).unwrap()
    }

    pub(crate) fn for_daemon(
        dir: &Path,
        environment: fw_contract::environment::RuntimeEnvironment,
    ) -> Result<Self, PushError> {
        let relays = match std::env::var("ORBIS_PUSH_TAILNET_RELAYS") {
            Err(std::env::VarError::NotPresent) => super::RelayAllowlist::default(),
            Err(_) => return Err(PushError::InvalidRegistration),
            Ok(raw) => {
                let entries: Vec<(&str, u16)> =
                    serde_json::from_str(&raw).map_err(|_| PushError::InvalidRegistration)?;
                super::RelayAllowlist::new(&entries)?
            }
        };
        let mut registry = Registry::with_relays(dir, false, relays)?;
        registry.environment = Some(environment);
        Self::start(registry)
    }

    /// Never wait for a relay or let a failed registration block other devices.
    pub(crate) fn alert(self: &Arc<Self>, severity: Severity) {
        let Ok(payload) = Payload::generate(severity) else {
            if severity == Severity::Estop {
                eprintln!("ESTOP push dropped: payload generation failed");
            }
            return;
        };
        let Err(pending) = self.fan_out(&payload, None) else {
            return;
        };
        if severity != Severity::Estop {
            return;
        }
        self.retry_estop(payload, pending);
    }

    /// Keeps the newest refused alert. One worker drains the slot after its current retry.
    pub(super) fn retry_estop(self: &Arc<Self>, payload: Payload, pending: Option<Vec<String>>) {
        {
            let mut retry = self.estop_retry();
            if retry.latest.replace((payload, pending)).is_some() {
                eprintln!("ESTOP push superseded by a newer alert");
            }
            if std::mem::replace(&mut retry.active, true) {
                return;
            }
        }
        eprintln!("ESTOP push busy: retrying admission");
        let weak = Arc::downgrade(self);
        let worker = thread::Builder::new()
            .name("orbis-estop-retry".into())
            .spawn(move || while admit_latest_estop(&weak) {});
        if worker.is_err() {
            *self.estop_retry() = EstopRetry::default();
            eprintln!("ESTOP push dropped: retry worker unavailable");
        }
    }

    pub(super) fn estop_retry(&self) -> MutexGuard<'_, EstopRetry> {
        self.estop_retry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // None retries discovery. Once enumerated, retry only busy devices with
    // the original event ID, even if another device has already acknowledged.
    fn fan_out(
        &self,
        payload: &Payload,
        pending: Option<Vec<String>>,
    ) -> Result<(), Option<Vec<String>>> {
        let ids = match pending {
            Some(ids) => ids,
            None => self.registry.active_ids().map_err(|_| None)?,
        };
        let mut busy = Vec::new();
        for id in ids {
            match self.try_send(&id, payload) {
                Err(PushError::Busy) => busy.push(id),
                Err(err) if payload.severity == Severity::Estop => {
                    eprintln!("ESTOP push admission failed: {err:?}")
                }
                _ => {}
            }
        }
        if busy.is_empty() {
            Ok(())
        } else {
            Err(Some(busy))
        }
    }

    fn enqueue(&self, job: Job) -> Result<(), PushError> {
        let mut queues = self.queues.lock().map_err(|_| PushError::Unavailable)?;
        if let Some(queue) = queues.get_mut(&job.id) {
            // A replacement never waits for a full queue of obsolete jobs.
            if queue
                .front()
                .is_some_and(|old| !Arc::ptr_eq(&old.lease, &job.lease))
            {
                for old in queue.drain(..) {
                    let _ = old.result.send(Err(PushError::Cancelled));
                }
            }
            let urgent = job.payload.severity == Severity::Estop;
            let capacity = DEVICE_QUEUE_CAPACITY + if urgent { ESTOP_RESERVE } else { 0 };
            if queue.len() >= capacity {
                return Err(PushError::Busy);
            }
            let index = if urgent {
                queue.partition_point(|j| j.payload.severity == Severity::Estop)
            } else {
                queue.len()
            };
            queue.insert(index, job);
        } else {
            // Also bound churn from unregistering and adding new IDs.
            if queues.len() >= super::registry::MAX_DEVICES {
                return Err(PushError::Busy);
            }
            let mut workers = self.workers.lock().map_err(|_| PushError::Unavailable)?;
            workers.retain(|handle| !handle.is_finished());
            let registry = self.registry.clone();
            let pending = self.queues.clone();
            let id = job.id.clone();
            let worker = thread::Builder::new()
                .name("orbis-push".into())
                .spawn(move || run_device(&id, pending, registry))
                .map_err(|_| PushError::Unavailable)?;
            workers.push(worker);
            queues.insert(job.id.clone(), VecDeque::from([job]));
        }
        Ok(())
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Generate one Payload per source event, reusing it for repeated triggers.
    /// Busy means the caller may retry admission with the same payload.
    pub fn try_send(&self, id: &str, payload: &Payload) -> Result<Delivery, PushError> {
        self.registry.admit(id, payload.event_id(), |url, lease| {
            let (result, receipt) = mpsc::sync_channel(1);
            self.enqueue(Job {
                id: id.to_owned(),
                lease,
                url,
                payload: payload.clone(),
                result,
            })?;
            Ok(receipt)
        })
    }
}

impl Drop for PushSender {
    fn drop(&mut self) {
        self.registry.cancel_all();
        for worker in self
            .workers
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            let _ = worker.join();
        }
    }
}

fn run_device(id: &str, queues: Queues, registry: Arc<Registry>) {
    loop {
        let job = {
            let mut queues = queues.lock().unwrap_or_else(|e| e.into_inner());
            let Some(job) = queues.get_mut(id).and_then(VecDeque::pop_front) else {
                queues.remove(id);
                return;
            };
            job
        };
        job.complete(&registry, &queues);
    }
}

impl Job {
    fn complete(self, registry: &Registry, queues: &Queues) {
        let result = self.deliver(registry, queues);
        let result = self.lease.finish(self.payload.event_id(), result);
        if self.payload.severity == Severity::Estop
            && let Err(err) = result
        {
            eprintln!("ESTOP push delivery failed: {err:?}");
        }
        let _ = self.result.send(result);
    }

    fn serve_urgent(&self, registry: &Registry, queues: &Queues) {
        // Only approvals yield. An ESTOP never recurses or resets the
        // interrupted job's retry budget.
        if self.payload.severity != Severity::Approval {
            return;
        }
        loop {
            let urgent = queues
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(&self.id)
                .filter(|q| {
                    q.front()
                        .is_some_and(|j| j.payload.severity == Severity::Estop)
                })
                .and_then(VecDeque::pop_front);
            let Some(job) = urgent else { return };
            job.complete(registry, queues);
        }
    }

    fn deliver(&self, registry: &Registry, queues: &Queues) -> Result<u16, PushError> {
        let mut delays = BACKOFF.into_iter();
        loop {
            self.lease.check()?;
            let result = self.attempt(registry);
            self.lease.detach();
            self.lease.check()?;
            match result {
                Ok(status @ 200..=299) => return Ok(status),
                Ok(status @ (404 | 410)) => {
                    registry.disable(&self.id, Some(&self.lease), false)?;
                    return Err(PushError::Rejected(status));
                }
                Ok(500..=599) | Err(PushError::Transport) => {
                    if let Some(delay) = delays.next() {
                        self.serve_urgent(registry, queues);
                        self.lease.backoff(delay)?;
                        self.serve_urgent(registry, queues);
                    } else {
                        return result.and_then(|s| Err(PushError::Rejected(s)));
                    }
                }
                Ok(status) => return Err(PushError::Rejected(status)),
                Err(err) => return Err(err),
            }
        }
    }

    fn attempt(&self, registry: &Registry) -> Result<u16, PushError> {
        if !registry.authorized(&self.id) {
            return Err(PushError::Inactive);
        }
        let deadline = Instant::now() + ATTEMPT_TIMEOUT;
        let url = &self.url;
        let addrs = if cfg!(test) && url.scheme() == "http" {
            // Validated literal loopback only. No DNS in the test override.
            url.socket_addrs(|| None)
                .map_err(|_| PushError::InvalidRegistration)?
        } else {
            resolve_url(registry.relays.policy(url), url, deadline).map_err(|err| match err {
                UrlResolveError::Blocked(_) => PushError::InvalidRegistration,
                _ => PushError::Transport,
            })?
        };
        let mut stream = None;
        for addr in addrs {
            self.lease.check()?;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            if let Ok(socket) = TcpStream::connect_timeout(&addr, left) {
                stream = Some(socket);
                break;
            }
        }
        let stream = stream.ok_or(PushError::Transport)?;
        self.lease.attach(&stream)?;
        // Windows shutdown on a duplicate handle need not interrupt a pending recv.
        stream
            .set_nonblocking(true)
            .map_err(|_| PushError::Transport)?;
        let mut wire = CancellableStream {
            inner: DeadlineTcpStream::new(stream, deadline),
            lease: &self.lease,
            deadline,
        };
        if cfg!(test) && url.scheme() == "http" {
            return self.post(&mut wire);
        }
        let host = url.host_str().ok_or(PushError::InvalidRegistration)?;
        let name = ServerName::try_from(host.trim_matches(['[', ']']).to_owned())
            .map_err(|_| PushError::InvalidRegistration)?;
        let config = Mode::HybridPreferred
            .cached_client()
            .map_err(|_| PushError::Unavailable)?;
        let conn = ClientConnection::new(config, name).map_err(|_| PushError::Unavailable)?;
        self.post(&mut StreamOwned::new(conn, wire))
    }

    fn post(&self, stream: &mut (impl Read + Write)) -> Result<u16, PushError> {
        let priority = match self.payload.severity {
            Severity::Approval => "high",
            Severity::Estop | Severity::Critical => "urgent",
        };
        let body = self.payload.as_bytes();
        let head = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nPriority: {priority}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            &self.url[Position::BeforePath..Position::AfterQuery],
            &self.url[Position::BeforeHost..Position::AfterPort],
            body.len()
        );
        self.lease.check()?;
        stream
            .write_all(head.as_bytes())
            .map_err(|_| PushError::Transport)?;
        self.lease.check()?;
        stream
            .write_all(body)
            .and_then(|()| stream.flush())
            .map_err(|_| PushError::Transport)?;
        status(stream)
    }
}

/// Wait only during an active request. Cancellation wakes the condition variable
/// even when the peer never sends a byte, including during the TLS handshake.
struct CancellableStream<'a> {
    inner: DeadlineTcpStream,
    lease: &'a Lease,
    deadline: Instant,
}

impl CancellableStream<'_> {
    fn run<T>(
        &mut self,
        mut op: impl FnMut(&mut DeadlineTcpStream) -> io::Result<T>,
    ) -> io::Result<T> {
        const READY_POLL: Duration = Duration::from_millis(5);
        let stopped = |_| io::Error::from(io::ErrorKind::ConnectionAborted);
        loop {
            self.lease.check().map_err(stopped)?;
            match op(&mut self.inner) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let left = self.deadline.saturating_duration_since(Instant::now());
                    self.lease.backoff(left.min(READY_POLL)).map_err(stopped)?;
                }
                result => return result,
            }
        }
    }
}

impl Read for CancellableStream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.run(|stream| stream.read(buf))
    }
}

impl Write for CancellableStream<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.run(|stream| stream.write(buf))
    }
    fn flush(&mut self) -> io::Result<()> {
        self.run(Write::flush)
    }
}

/// Ignore the body and Location entirely. Bound even a stream of interim replies.
fn status(stream: &mut impl Read) -> Result<u16, PushError> {
    let mut data = [0; MAX_HEADER_BYTES];
    let (mut start, mut end) = (0, 0);
    loop {
        let mut headers = [httparse::EMPTY_HEADER; 96];
        let mut response = httparse::Response::new(&mut headers);
        match response
            .parse(&data[start..end])
            .map_err(|_| PushError::InvalidResponse)?
        {
            httparse::Status::Complete(count) => {
                let code = response.code.ok_or(PushError::InvalidResponse)?;
                match code {
                    100 | 102 | 103 => start += count,
                    200..=599 => return Ok(code),
                    _ => return Err(PushError::InvalidResponse),
                }
            }
            httparse::Status::Partial => {
                if end == data.len() {
                    return Err(PushError::InvalidResponse);
                }
                let n = stream
                    .read(&mut data[end..])
                    .map_err(|_| PushError::Transport)?;
                if n == 0 {
                    return Err(PushError::Transport);
                }
                end += n;
            }
        }
    }
}
