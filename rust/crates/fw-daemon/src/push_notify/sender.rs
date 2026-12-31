use super::{Payload, PushError, Registry, Severity, registry::Lease};
use crate::{
    browser_url_policy::{UrlResolveError, resolve_public_addrs_with_deadline},
    preview_routes::fetch::DeadlineTcpStream,
    tls::Mode,
};
use rustls::{ClientConnection, StreamOwned, pki_types::ServerName};
use std::{
    io::{self, Read, Write},
    net::TcpStream,
    path::Path,
    sync::{
        Arc,
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use url::{Position, Url};

const QUEUE_CAPACITY: usize = 256;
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

/// A single bounded worker owns the network. Dropping a receipt never stalls
/// the worker. Dropping the sender cancels outstanding deliveries.
pub struct PushSender {
    registry: Arc<Registry>,
    queue: Option<SyncSender<Job>>,
    worker: Option<JoinHandle<()>>,
}

impl PushSender {
    pub fn open(dir: &Path) -> Result<Self, PushError> {
        Self::start(Registry::open(dir, false)?)
    }

    pub(super) fn start(registry: Registry) -> Result<Self, PushError> {
        let registry = Arc::new(registry);
        let store = registry.clone();
        let (queue, pending) = mpsc::sync_channel::<Job>(QUEUE_CAPACITY);
        let worker = thread::Builder::new()
            .name("orbis-push".into())
            .spawn(move || {
                for job in pending {
                    let _ = job.result.send(job.deliver(&store));
                }
            })
            .map_err(|_| PushError::Unavailable)?;
        Ok(Self {
            registry,
            queue: Some(queue),
            worker: Some(worker),
        })
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Generate one Payload per source event, reusing it for repeated triggers.
    /// Busy means the caller may retry admission with the same payload.
    pub fn try_send(&self, id: &str, payload: &Payload) -> Result<Delivery, PushError> {
        self.registry.admit(id, payload.event_id(), |url, lease| {
            let (result, receipt) = mpsc::sync_channel(1);
            self.queue
                .as_ref()
                .ok_or(PushError::Unavailable)?
                .try_send(Job {
                    id: id.to_owned(),
                    lease,
                    url,
                    payload: payload.clone(),
                    result,
                })
                .map_err(|err| match err {
                    TrySendError::Full(_) => PushError::Busy,
                    TrySendError::Disconnected(_) => PushError::Unavailable,
                })?;
            Ok(receipt)
        })
    }
}

impl Drop for PushSender {
    fn drop(&mut self) {
        self.registry.cancel_all();
        self.queue.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Job {
    fn deliver(&self, registry: &Registry) -> Result<u16, PushError> {
        let mut delays = BACKOFF.into_iter();
        loop {
            self.lease.check()?;
            let result = self.attempt();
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
                        self.lease.backoff(delay)?;
                    } else {
                        return result.and_then(|s| Err(PushError::Rejected(s)));
                    }
                }
                Ok(status) => return Err(PushError::Rejected(status)),
                Err(err) => return Err(err),
            }
        }
    }

    fn attempt(&self) -> Result<u16, PushError> {
        let deadline = Instant::now() + ATTEMPT_TIMEOUT;
        let url = &self.url;
        let addrs = if cfg!(test) && url.scheme() == "http" {
            // Validated literal loopback only. No DNS in the test override.
            url.socket_addrs(|| None)
                .map_err(|_| PushError::InvalidRegistration)?
        } else {
            resolve_public_addrs_with_deadline(url, deadline).map_err(|err| match err {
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
