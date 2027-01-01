//! OBP/1 over RFC 6455. The server sends HELLO first. The client answers
//! with its hashes and last applied (epoch, cursor), or epoch zero for a
//! replacement snapshot. One binary message holds one complete OBP frame.
//! COMMAND/ENTITIES accepts {client_request_id, patch: {expected_revision, ...}}.
//! Authentication errors are terminal, including after the upgrade.
use super::*;
use crate::{auth_store::StreamSession, tls::HttpStream};
use command::Caller;
use feed::Feed;
use fw_contract::obp;
use websocket::{Message, send};

mod command;
mod feed;
#[cfg(test)]
mod tests;
mod websocket;

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const WS_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const WS_PING_INTERVAL: Duration = Duration::from_secs(20);

fn next_wait(
    last_input: Instant,
    last_ping: Instant,
    hello_deadline: Option<Instant>,
    session: Option<&StreamSession>,
) -> Duration {
    let mut deadline = (last_input + WS_IDLE_TIMEOUT).min(last_ping + WS_PING_INTERVAL);
    if let Some(hello) = hello_deadline {
        deadline = deadline.min(hello);
    }
    let wait = deadline.saturating_duration_since(Instant::now());
    session.map_or(wait, |session| wait.min(session.remaining()))
}

fn bundle_hash(web: &WebHostConfig) -> Result<[u8; 32], Response> {
    if !web.has_web_ui() {
        return Ok([0; 32]);
    }
    let reply =
        crate::web_host_routes::respond_web_ui_asset("manifest.json", None, Some(web), None, None);
    serde_json::from_slice::<Value>(&reply.body)
        .ok()
        .and_then(|v| {
            hex::decode(v["bundle_hash"].as_str()?)
                .ok()?
                .try_into()
                .ok()
        })
        .ok_or_else(|| error(503, "bundle_unavailable"))
}

impl LoopbackServer {
    #[expect(
        clippy::too_many_arguments,
        reason = "the connection loop hands over each socket and request part separately"
    )]
    pub(super) fn start_sync(
        &self,
        mut stream: HttpStream,
        slot: ActiveSlotGuard,
        head: &Head<'_>,
        raw: &[u8],
        snap: &Snapshot,
        peer: SocketAddr,
        session: Option<StreamSession>,
    ) {
        let prepare = || {
            let accept = websocket::upgrade(head, raw)?;
            let feed = Feed::subscribe(&self.events, snap, bundle_hash(&self.web_host)?)?;
            let caller = Caller::new(
                self,
                head,
                raw,
                peer,
                crate::demo::is_demo_snapshot(snap.status),
            );
            Ok((accept, feed, caller))
        };
        let (accept, feed, caller) = match prepare() {
            Ok(context) => context,
            Err(reason) => return reject_from_head(&mut stream, &reason),
        };
        let shutdown = self.shutdown.clone();
        let timeout = self.sse_config.write_timeout;
        // Retain the original DeadlineSocket (and its shutdown signal) for reads.
        let Ok(mut failure) = stream.try_clone() else {
            return reject_from_head(&mut stream, &error(503, "sync_unavailable"));
        };
        if spawn_response_worker("fw-obp", move || {
            let _slot = slot;
            let _ = serve(
                &mut stream,
                accept,
                feed,
                caller,
                session,
                &shutdown,
                timeout,
            );
        })
        .is_err()
        {
            reject_from_head(&mut failure, &error(503, "sync_unavailable"));
        }
    }
}

fn packet(
    out: &mut impl Write,
    kind: u8,
    domain: u8,
    data: &impl serde::Serialize,
) -> io::Result<()> {
    let bytes = obp::Frame::encode(kind, obp::CODEC_RAW, domain, &serde_json::to_vec(data)?)
        .map_err(|_| io::ErrorKind::InvalidData)?;
    send(out, 2, &bytes)
}

fn close(out: &mut impl Write, code: u16) -> io::Result<()> {
    send(out, 8, &code.to_be_bytes())
}

fn serve(
    stream: &mut HttpStream,
    accept: String,
    mut feed: Feed,
    caller: Caller,
    mut session: Option<StreamSession>,
    shutdown: &AtomicBool,
    timeout: Duration,
) -> io::Result<()> {
    stream.set_write_timeout(Some(timeout))?;
    stream.set_nodelay(true)?;
    write!(
        stream,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
        Sec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: obp.v1\r\n\r\n"
    )?;
    send(stream, 2, &feed.hello.encode().expect("server OBP version"))?;
    let deadline = Instant::now() + HELLO_TIMEOUT;
    let mut reader = websocket::Reader::default();
    let mut ready = false;
    let mut last_input = Instant::now();
    let mut last_ping = last_input;
    while !shutdown.load(Ordering::Acquire) {
        if session.as_mut().is_some_and(StreamSession::revoked) {
            return close(stream, 1008);
        }
        if (!ready && Instant::now() >= deadline) || last_input.elapsed() >= WS_IDLE_TIMEOUT {
            return close(stream, 1001);
        }
        if last_ping.elapsed() >= WS_PING_INTERVAL {
            send(stream, 9, &[])?;
            last_ping = Instant::now();
        }
        let wait = next_wait(
            last_input,
            last_ping,
            (!ready).then_some(deadline),
            session.as_ref(),
        );
        let readable = feed.wait_readable(stream, ready, shutdown, wait)?;
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        if session.as_mut().is_some_and(StreamSession::revoked) {
            return close(stream, 1008);
        }
        if !readable {
            if ready && !feed.poll(stream, &caller, Duration::ZERO)? {
                break;
            }
            continue;
        }
        let until = if ready {
            Instant::now() + HELLO_TIMEOUT
        } else {
            deadline
        };
        stream.set_read_deadline(until, HELLO_TIMEOUT)?;
        let message = reader.read(stream);
        stream.clear_read_deadline();
        last_input = Instant::now();
        if session.as_mut().is_some_and(StreamSession::revoked) {
            return close(stream, 1008);
        }
        match message {
            Err(_) => return close(stream, 1002),
            Ok(Message::Close(body)) => return send(stream, 8, &body),
            Ok(Message::Ping(body)) => send(stream, 10, &body)?,
            Ok(Message::Pending) => {}
            Ok(Message::Binary(bytes)) if !ready => {
                let Ok(client) = obp::Hello::decode(&bytes) else {
                    return close(stream, 1002);
                };
                if !feed.negotiate(stream, &caller, client)? {
                    return close(stream, 1008);
                }
                ready = true;
            }
            Ok(Message::Binary(bytes)) => {
                // Commands have no negotiated compression and cannot tunnel HTTP.
                let Ok(frame) = obp::Frame::decode(&bytes) else {
                    return close(stream, 1002);
                };
                match frame.kind {
                    obp::PING => send(stream, 2, &bytes)?,
                    obp::COMMAND => {
                        let response = if feed.theme_patch {
                            caller.execute(&frame)
                        } else {
                            error(403, "write_not_negotiated")
                        };
                        let kind = if matches!(response.status, 200 | 202) {
                            obp::RECEIPT
                        } else {
                            obp::ERROR
                        };
                        let body: Value = serde_json::from_slice(&response.body)?;
                        packet(
                            stream,
                            kind,
                            frame.domain,
                            &json!({"status":response.status, "body":body}),
                        )?;
                        if matches!(response.status, 401 | 403) {
                            return close(stream, 1008);
                        }
                    }
                    _ => return close(stream, 1002),
                }
            }
        }
        if ready && !feed.poll(stream, &caller, Duration::ZERO)? {
            break;
        }
    }
    close(stream, 1001)
}
