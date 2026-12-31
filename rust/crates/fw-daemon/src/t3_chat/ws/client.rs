//! One ticket, one socket and one command, on loopback only.
use super::{
    Failure,
    human::HumanSession,
    protocol::{self, MAX_TICKET, Receipt, Respond},
};
use crate::{
    native_harness::{SecretValue, exchange_loopback_http},
    preview_routes::snapshot_ws::CdpSocket,
    t3_chat::runtime_digest,
};
use chrono::Utc;
use std::{
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const TIMEOUT: Duration = Duration::from_secs(12);
/// Sockets tried before the command is sent. Each one needs a new ticket.
const CONNECTS: usize = 2;
/// The first path binds the ticket to the RPC socket. T3 versions without it answer 404.
const TICKET_PATHS: [&str; 2] = ["/api/auth/websocket-ticket/rpc", "/api/auth/websocket-ticket"];
const TEXT: u8 = 0x1;

/// The local T3 server and the session credential to use with it.
pub(crate) struct Target<'a> {
    pub(crate) dir: &'a Path,
    pub(crate) port: u16,
    pub(crate) session: &'a SecretValue,
}

/// Send one person's answer and wait for T3's receipt.
///
/// `recheck` runs just before the command is sent. Use it to confirm that the request is
/// still pending and unchanged and that ESTOP is off. The command is never sent twice.
pub(crate) fn respond(
    human: HumanSession, target: &Target<'_>, command: &Respond, recheck: &dyn Fn() -> bool,
) -> Result<Receipt, Failure> {
    respond_by(human, target, command, recheck, Instant::now() + TIMEOUT)
}

pub(super) fn respond_by(
    _human: HumanSession, target: &Target<'_>, command: &Respond, recheck: &dyn Fn() -> bool,
    deadline: Instant,
) -> Result<Receipt, Failure> {
    let frame = command.frame()?;
    let runtime = runtime_digest(target.dir, target.port).ok_or(Failure::RuntimeChanged)?;
    let mut socket = connect(target, deadline)?;
    if runtime_digest(target.dir, target.port) != Some(runtime) {
        return Err(Failure::RuntimeChanged);
    }
    if !recheck() {
        return Err(Failure::Withdrawn);
    }
    if Instant::now() >= deadline {
        return Err(Failure::Unavailable);
    }
    // From here T3 may have the command, so every failure is unconfirmed.
    socket.send_frame(TEXT, &frame, deadline).map_err(|_| Failure::Unconfirmed)?;
    loop {
        let text = socket
            .recv_text(deadline, deadline, false)
            .ok()
            .flatten()
            .ok_or(Failure::Unconfirmed)?;
        if let Some(receipt) = protocol::receipt(&text)? {
            return Ok(receipt);
        }
    }
}

fn connect(target: &Target<'_>, deadline: Instant) -> Result<CdpSocket, Failure> {
    for _ in 0..CONNECTS {
        let ticket = ticket(target, deadline)?;
        let path = Zeroizing::new(format!("/ws?orchestrationProtocol=2&wsTicket={}", ticket.expose()));
        if let Ok(socket) = CdpSocket::connect(target.port, &path, deadline) {
            return Ok(socket);
        }
    }
    Err(Failure::Unavailable)
}

fn ticket(target: &Target<'_>, deadline: Instant) -> Result<SecretValue, Failure> {
    for path in TICKET_PATHS {
        let (status, body) = post(target, path, deadline).ok_or(Failure::Unavailable)?;
        match status {
            200 => return protocol::ticket(&body, Utc::now()).ok_or(Failure::Unavailable),
            401 | 403 => return Err(Failure::Refused),
            404 => {}
            _ => return Err(Failure::Unavailable),
        }
    }
    Err(Failure::Unavailable)
}

fn post(target: &Target<'_>, path: &str, deadline: Instant) -> Option<(u16, Zeroizing<Vec<u8>>)> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, target.port));
    let timeout = deadline.checked_duration_since(Instant::now()).filter(|left| !left.is_zero())?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    let request = Zeroizing::new(format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAccept: application/json\r\n\
         Content-Length: 0\r\nAuthorization: Bearer {}\r\n\r\n",
        target.session.expose()
    ));
    let response =
        exchange_loopback_http(&mut stream, request.as_bytes(), MAX_TICKET, deadline, |_| {}).ok()?;
    Some((response.status, Zeroizing::new(response.body)))
}
