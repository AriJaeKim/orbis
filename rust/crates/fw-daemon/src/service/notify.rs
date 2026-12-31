//! systemd readiness and watchdog messages over `NOTIFY_SOCKET`, without a crate.
//!
//! Outside a `Type=notify` unit every call does nothing. The daemon runs below the
//! supervisor, so the unit sets `NotifyAccess=all`.
#![forbid(unsafe_code)]

use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// `WatchdogSec` of the generated unit.
#[cfg(any(target_os = "linux", test))]
pub(super) const WATCHDOG_SEC: u64 = 30;
/// Three messages fit in one watchdog period, so one lost message is harmless.
pub(super) const PING_INTERVAL: Duration = Duration::from_secs(10);
/// Longest single loop pass that still counts as progress. Provider polls run on the loop
/// and may take minutes, so this is much longer than the watchdog period.
const STALL_BUDGET: Duration = Duration::from_secs(300);
/// How quickly the heartbeat thread notices that it should end.
const STOP_POLL: Duration = Duration::from_millis(50);
#[cfg(unix)]
const SOCKET_ENV_VAR: &str = "NOTIFY_SOCKET";

pub(super) const READY: &str = "READY=1";
pub(super) const WATCHDOG: &str = "WATCHDOG=1";
pub(super) const STOPPING: &str = "STOPPING=1";

fn enabled() -> bool {
    #[cfg(unix)]
    return std::env::var_os(SOCKET_ENV_VAR).is_some_and(|path| !path.is_empty());
    #[cfg(not(unix))]
    false
}

/// Sends one state message. Returns false when there is no service manager to tell.
pub(super) fn send(state: &str) -> bool {
    #[cfg(unix)]
    return std::env::var_os(SOCKET_ENV_VAR)
        .is_some_and(|path| send_to(&path, state).is_ok());
    #[cfg(not(unix))]
    {
        let _ = state;
        false
    }
}

#[cfg(unix)]
fn send_to(path: &std::ffi::OsStr, state: &str) -> std::io::Result<()> {
    use std::os::unix::net::UnixDatagram;
    let socket = UnixDatagram::unbound()?;
    // A leading `@` is systemd's spelling of the Linux abstract namespace.
    #[cfg(target_os = "linux")]
    {
        use std::os::{
            linux::net::SocketAddrExt,
            unix::{ffi::OsStrExt, net::SocketAddr},
        };
        if let Some(name) = path.as_bytes().strip_prefix(b"@") {
            let address = SocketAddr::from_abstract_name(name)?;
            return socket.send_to_addr(state.as_bytes(), &address).map(drop);
        }
    }
    socket.send_to(state.as_bytes(), path).map(drop)
}

/// True while the loop made progress recently enough to vouch for it.
fn progressing(last_progress: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_progress) < STALL_BUDGET
}

struct Shared {
    last_progress: Mutex<Instant>,
    stop: AtomicBool,
}

/// Keeps the systemd watchdog fed while the daemon loop makes progress. A loop that hangs
/// stops the messages, and systemd restarts the unit.
pub(crate) struct LoopHeartbeat(Option<(Arc<Shared>, JoinHandle<()>)>);

impl LoopHeartbeat {
    pub(crate) fn start() -> Self {
        if !enabled() {
            return Self(None);
        }
        let shared = Arc::new(Shared {
            last_progress: Mutex::new(Instant::now()),
            stop: AtomicBool::new(false),
        });
        let seen = Arc::clone(&shared);
        Self(Some((shared, thread::spawn(move || feed(&seen, send)))))
    }

    /// The daemon accepts requests.
    pub(crate) fn ready(&self) {
        if self.0.is_some() {
            send(READY);
        }
    }

    pub(crate) fn tick(&self) {
        if let Some((shared, _)) = &self.0 {
            *shared.last_progress.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
        }
    }
}

impl Drop for LoopHeartbeat {
    fn drop(&mut self) {
        if let Some((shared, thread)) = self.0.take() {
            shared.stop.store(true, Ordering::Release);
            let _ = thread.join();
        }
    }
}

fn feed(shared: &Shared, mut send: impl FnMut(&str) -> bool) {
    let mut next = Instant::now();
    while !shared.stop.load(Ordering::Acquire) {
        let now = Instant::now();
        if now >= next {
            let last = *shared.last_progress.lock().unwrap_or_else(PoisonError::into_inner);
            if progressing(last, now) {
                send(WATCHDOG);
            }
            next = now + PING_INTERVAL;
        }
        thread::sleep(STOP_POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stalled_loop_stops_feeding_the_watchdog() {
        let start = Instant::now();
        assert!(progressing(start, start));
        assert!(progressing(start, start + STALL_BUDGET - Duration::from_millis(1)));
        assert!(!progressing(start, start + STALL_BUDGET));
        assert!(PING_INTERVAL.as_secs() * 3 <= WATCHDOG_SEC);
    }

    #[test]
    fn the_heartbeat_thread_reports_at_once_and_ends_on_request() {
        let shared = Shared { last_progress: Mutex::new(Instant::now()), stop: AtomicBool::new(false) };
        let mut sent = Vec::new();
        feed(&shared, |state| {
            sent.push(state.to_owned());
            shared.stop.store(true, Ordering::Release);
            true
        });
        assert_eq!(sent, [WATCHDOG]);
    }

    // Linux only: a macOS temporary path can exceed the socket path limit.
    #[cfg(target_os = "linux")]
    #[test]
    fn messages_reach_a_datagram_socket() {
        use std::os::unix::net::UnixDatagram;
        let dir = crate::storage::tests::temp_root("fw-notify");
        let path = dir.join("n.sock");
        let server = UnixDatagram::bind(&path).unwrap();
        send_to(path.as_os_str(), READY).unwrap();
        let mut buffer = [0; 32];
        let length = server.recv(&mut buffer).unwrap();
        assert_eq!(&buffer[..length], READY.as_bytes());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn messages_reach_an_abstract_socket() {
        use std::os::{
            linux::net::SocketAddrExt,
            unix::net::{SocketAddr, UnixDatagram},
        };
        let name = format!("fw-notify-{}", crate::storage::nonce().unwrap());
        let server =
            UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(&name).unwrap()).unwrap();
        send_to(format!("@{name}").as_ref(), WATCHDOG).unwrap();
        let mut buffer = [0; 32];
        let length = server.recv(&mut buffer).unwrap();
        assert_eq!(&buffer[..length], WATCHDOG.as_bytes());
    }
}
