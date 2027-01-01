use crate::{
    auth_store::device_credentials,
    http::{BearerToken, LoopbackServer},
    phone_pwa::PhonePwaServer,
    runtime::PhonePwaRuntimeConfig,
    storage::{atomic_private, invalid, nonce, read, verify_dir_no_reparse},
};
use chrono::{DateTime, Utc};
use fw_contract::environment::RuntimeEnvironment;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::Path,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const PROBE: Duration = Duration::from_millis(180);
const LIMIT: usize = 256 * 1024;

#[derive(Serialize, Deserialize)]
struct Endpoint {
    port: u16,
    #[serde(
        serialize_with = "serialize_token",
        deserialize_with = "deserialize_token"
    )]
    token: Zeroizing<String>,
    instance: String,
    /// Port of the loopback HTTP v1 API, present only while it is enabled. HTTP
    /// clients send this record's `token` as `Authorization: Bearer <token>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    http_port: Option<u16>,
    /// Port of the opt-in Phone PWA & attachment delivery HTTP listener, present only
    /// while `phone_pwa` is enabled. Clients send `token` as `Authorization: Bearer <token>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phone_pwa_port: Option<u16>,
}

/// The pinned `zeroize` build has no serde support.
fn serialize_token<S: serde::Serializer>(
    token: &Zeroizing<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(token)
}

fn deserialize_token<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(deserializer).map(Zeroizing::new)
}

pub(crate) struct Api {
    listener: TcpListener,
    endpoint: Endpoint,
}

// A failed readiness call falls back to the original short sleep. The
// nonblocking accept still handles stale readiness and transient errors.
// Round up so a fractional millisecond does not wake the loop just before
// its deadline and force another poll for the remainder.
#[cfg(unix)]
#[allow(unsafe_code, reason = "polls the listener socket through libc")]
fn listener_ready(listener: &TcpListener, wait: Duration) -> Option<bool> {
    use std::os::fd::AsRawFd;
    let mut fd = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let ms = i32::try_from(wait.as_nanos().div_ceil(1_000_000)).ok()?;
    // SAFETY: one writable entry with a descriptor borrowed for this call.
    let n = unsafe { libc::poll(&mut fd, 1, ms) };
    (n >= 0).then_some(n > 0)
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "polls the listener socket through WSAPoll")]
fn listener_ready(listener: &TcpListener, wait: Duration) -> Option<bool> {
    use std::os::windows::io::AsRawSocket;
    // The pinned windows-sys features omit WinSock. Use the same system
    // library as fw_core::windows_host::SocketWake.
    #[repr(C)]
    struct PollFd { fd: usize, events: i16, revents: i16 }
    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSAPoll(fds: *mut PollFd, count: u32, timeout: i32) -> i32;
    }
    const POLLRDNORM: i16 = 0x0100;
    let mut fd = PollFd { fd: listener.as_raw_socket() as usize, events: POLLRDNORM, revents: 0 };
    let ms = i32::try_from(wait.as_nanos().div_ceil(1_000_000)).ok()?;
    // SAFETY: PollFd has WSAPOLLFD layout and the socket outlives the call.
    let n = unsafe { WSAPoll(&mut fd, 1, ms) };
    (n >= 0).then_some(n > 0)
}

#[cfg(not(any(unix, windows)))]
fn listener_ready(_: &TcpListener, _: Duration) -> Option<bool> {
    None
}

// Each connection carries one newline-terminated JSON request and one status response.
// Use one absolute deadline even if the peer trickles bytes.
fn line(stream: &mut TcpStream, limit: usize) -> io::Result<Vec<u8>> {
    let until = Instant::now() + PROBE;
    let mut buf = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(remaining))?;
        let n = match stream.read(&mut chunk) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if n == 0 {
            return Err(invalid("incomplete local API frame"));
        }
        let end = chunk[..n].iter().position(|b| *b == b'\n');
        buf.extend_from_slice(&chunk[..end.unwrap_or(n)]);
        if buf.len() > limit {
            return Err(invalid("oversized local API frame"));
        }
        if end.is_some() {
            return Ok(buf);
        }
    }
}
fn is_transient_accept_error(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock
            | io::ErrorKind::Interrupted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
    )
}

/// Bytes read from an earlier launch's descriptor.
const DESCRIPTOR_LIMIT: usize = 4 * 1024;

/// Keep phones working that were paired with the last launch's bearer. Runs once per
/// environment, before that descriptor is replaced. See `device_credentials`. A failure
/// only means such a phone must be paired again, so the daemon starts anyway.
pub(crate) fn adopt_previous_bearer(dir: &Path, descriptor: &str, environment: RuntimeEnvironment) {
    let previous = || {
        let bytes = read(&dir.join(descriptor), DESCRIPTOR_LIMIT).ok()?;
        let token = serde_json::from_slice::<Endpoint>(&bytes).ok()?.token;
        BearerToken::new(&token).is_ok().then_some(token)
    };
    let now = Utc::now().timestamp().max(0) as u64;
    if let Err(e) = device_credentials::adopt_previous_bearer(dir, environment, previous, now) {
        eprintln!("fw-daemon: could not keep the last launch's phone pairing: {e}");
    }
}

impl Api {
    #[cfg(test)]
    pub(crate) fn bind(dir: &Path) -> io::Result<Self> {
        Ok(Self::bind_with_listeners(dir, "local-api.json", true, None, None, || {})?.0)
    }
    /// Bind the line API and, when enabled, the bearer-authenticated loopback HTTP API
    /// and/or Phone PWA listener. All enabled listeners share the per-launch private
    /// token. Every listener is bound and the token validated before the single atomic
    /// write of `local-api.json`, so a failure publishes nothing and no unauthenticated
    /// HTTP listener can exist.
    pub(crate) fn bind_with_listeners(
        dir: &Path,
        descriptor: &str,
        allow_env_tls: bool,
        http_port: Option<u16>,
        phone_pwa_config: Option<&PhonePwaRuntimeConfig>,
        before_publish: impl FnOnce(),
    ) -> io::Result<(Self, Option<LoopbackServer>, Option<PhonePwaServer>)> {
        verify_dir_no_reparse(dir)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let token = nonce()?;
        let http = match http_port {
            None => None,
            Some(port) => {
                let bearer = BearerToken::new(&token)
                    .map_err(|_| invalid("loopback HTTP API requires a valid private token"))?;
                let mut server = LoopbackServer::bind(port, Some(bearer))?;
                if allow_env_tls {
                    server.tls = crate::tls::Listener::from_env()?;
                }
                if !server.local_addr()?.ip().is_loopback() {
                    return Err(invalid("loopback HTTP API bound a non-loopback address"));
                }
                Some(server)
            }
        };
        let phone_pwa = match phone_pwa_config.filter(|cfg| cfg.phone_pwa_enabled) {
            None => None,
            Some(cfg) => {
                let bearer = BearerToken::new(&token)
                    .map_err(|_| invalid("Phone PWA API requires a valid private token"))?;
                cfg.start(dir, bearer)?
            }
        };
        let endpoint = Endpoint {
            port: listener.local_addr()?.port(),
            token: Zeroizing::new(token),
            instance: nonce()?,
            http_port: http
                .as_ref()
                .map(|s| s.local_addr())
                .transpose()?
                .map(|a| a.port()),
            phone_pwa_port: phone_pwa
                .as_ref()
                .map(|s| s.local_addr())
                .transpose()?
                .map(|a| a.port()),
        };
        before_publish();
        atomic_private(&dir.join(descriptor), &serde_json::to_vec(&endpoint)?)?;
        Ok((Self { listener, endpoint }, http, phone_pwa))
    }
    /// Park the heartbeat on the loopback listener. Incoming probes wake it
    /// immediately. Limit the wait for shutdown flags and other workers that
    /// do not have a socket, even when the next meter poll is minutes away.
    pub(crate) fn wait_until(&self, deadline: Instant) -> bool {
        let wait = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(250));
        if wait.is_zero() {
            return true;
        }
        listener_ready(&self.listener, wait).unwrap_or_else(|| {
            std::thread::sleep(wait.min(Duration::from_millis(20)));
            true
        })
    }

    pub(crate) fn serve_one(&self, status: &Value) -> io::Result<()> {
        let (mut stream, _) = match self.listener.accept() {
            Ok(pair) => pair,
            Err(e) if is_transient_accept_error(&e) => return Ok(()),
            Err(e) => return Err(e),
        };
        // Accepted sockets inherit non-blocking mode on Windows and macOS; switch
        // back to blocking so read/write timeouts wait instead of failing immediately.
        if stream.set_nonblocking(false).is_err() {
            return Ok(());
        }
        // A broken or unauthorized client only loses its own connection.
        if let Ok(bytes) = line(&mut stream, 256)
            && let Ok(req) = serde_json::from_slice::<Value>(&bytes)
            && req["status"]
                .as_str()
                .is_some_and(|s| BearerToken::new(&self.endpoint.token).is_ok_and(|t| t.matches(s)))
            && stream.set_write_timeout(Some(PROBE)).is_ok()
        {
            let mut frame = respond(&self.endpoint.instance, &req, status)?;
            frame.push(b'\n');
            let _ = stream.write_all(&frame);
        }
        Ok(())
    }
}

// Optional request fields, all opt-in so a token-only request keeps the v1 frame
// byte for byte: "etag": true asks for a validator, "if_none_match" sends one back
// (the 304 analogue), and "compact" asks for the compact status representation.
struct Options<'a> {
    etag: bool,
    if_none_match: Option<&'a str>,
    compact: bool,
}

fn flag(v: &Value) -> bool {
    matches!(v, Value::Bool(true))
        || v.as_u64() == Some(1)
        || matches!(v.as_str(), Some("1" | "true"))
}

impl<'a> Options<'a> {
    fn parse(req: &'a Value) -> Self {
        let if_none_match = req["if_none_match"].as_str();
        let compact = flag(&req["compact"]);
        Self {
            etag: flag(&req["etag"]) || if_none_match.is_some(),
            if_none_match,
            compact,
        }
    }
}

/// Hex digits of SHA-256 kept in an ETag (128 bits); the quoted tag is two longer.
const ETAG_HEX: usize = 32;

// Strong validator over the exact representation bytes, bound to the daemon instance
// so a restarted daemon never revalidates a body cached from another process.
fn etag_for(instance: &str, body: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::new()
        .chain_update(instance.as_bytes())
        .chain_update([0])
        .chain_update(body)
        .finalize();
    format!("\"{}\"", &hex::encode(digest)[..ETAG_HEX])
}

// RFC 9110 weak comparison for If-None-Match: a "W/" prefix does not prevent a match.
fn etag_matches(sent: &str, current: &str) -> bool {
    sent.split(',')
        .map(str::trim)
        .any(|t| t == "*" || t.strip_prefix("W/").unwrap_or(t) == current)
}

// Compact representation: top-level unknowns (null) leave the status object and are
// listed by key in "unknown", so they stay explicitly unknown and never become 0.
fn compact_body(status: &Value) -> Value {
    let Some(map) = status.as_object() else {
        return serde_json::json!({"status": status, "unknown": []});
    };
    let mut known = serde_json::Map::new();
    let mut unknown = Vec::new();
    for (k, v) in map {
        if v.is_null() {
            unknown.push(Value::String(k.clone()));
        } else {
            known.insert(k.clone(), v.clone());
        }
    }
    serde_json::json!({"status": known, "unknown": unknown})
}

fn respond(instance: &str, req: &Value, status: &Value) -> io::Result<Vec<u8>> {
    let opts = Options::parse(req);
    if !opts.etag && !opts.compact {
        return Ok(serde_json::to_vec(
            &serde_json::json!({"instance":instance,"status":status}),
        )?);
    }
    // The "unknown" array is the compact marker; no extra envelope field is spent on it.
    let mut body = if opts.compact {
        compact_body(status)
    } else {
        serde_json::json!({"status": status})
    };
    if opts.etag {
        let etag = etag_for(instance, &serde_json::to_vec(&body)?);
        if opts
            .if_none_match
            .is_some_and(|sent| etag_matches(sent, &etag))
        {
            return Ok(serde_json::to_vec(
                &serde_json::json!({"instance":instance,"not_modified":true,"etag":etag}),
            )?);
        }
        body["etag"] = Value::String(etag);
    }
    body["instance"] = Value::String(instance.to_owned());
    Ok(serde_json::to_vec(&body)?)
}

/// Reply to a conditional status probe.
#[derive(Debug)]
pub enum Conditional {
    /// The status changed (or no validator was sent). `status` is always the full v1
    /// shape: compact replies are expanded so unknowns come back as null.
    Modified { status: Value, etag: String },
    /// The client's validator still matches: no status bytes were sent.
    NotModified { etag: String },
}

/// Query the current process using its per-launch, owner-readable loopback capability.
/// A cached status, a failed connect or an old timestamp cannot establish readiness.
pub fn live_status(dir: &Path) -> io::Result<Value> {
    let (ep, mut response) = exchange(dir, serde_json::Map::new())?;
    verify_heartbeat(&ep, &mut response)
}

/// Conditional probe: send the last `etag` to receive `NotModified` (0 status bytes)
/// while the heartbeat is unchanged; `compact` asks for the compact wire form.
/// A `NotModified` reply still proves the same daemon instance answered, but it carries
/// no heartbeat: the caller re-checks the age of its cached status's `updated_at`.
pub fn live_status_conditional(
    dir: &Path,
    if_none_match: Option<&str>,
    compact: bool,
) -> io::Result<Conditional> {
    let mut extra = serde_json::Map::new();
    extra.insert("etag".into(), Value::Bool(true));
    if let Some(tag) = if_none_match {
        extra.insert("if_none_match".into(), Value::String(tag.to_owned()));
    }
    if compact {
        extra.insert("compact".into(), Value::Bool(true));
    }
    let (ep, mut response) = exchange(dir, extra)?;
    if response["instance"].as_str() != Some(&ep.instance) {
        return Err(invalid("wrong daemon instance"));
    }
    let etag = response["etag"]
        .as_str()
        .filter(|t| t.len() == ETAG_HEX + 2)
        .ok_or_else(|| invalid("missing etag"))?
        .to_owned();
    if response["not_modified"] == Value::Bool(true) {
        if if_none_match.is_none() {
            return Err(invalid("unsolicited not-modified reply"));
        }
        return Ok(Conditional::NotModified { etag });
    }
    if compact {
        let bad = || invalid("invalid compact status");
        let unknown = response["unknown"].take();
        let keys = unknown.as_array().ok_or_else(bad)?;
        let map = response["status"].as_object_mut().ok_or_else(bad)?;
        for key in keys {
            map.insert(key.as_str().ok_or_else(bad)?.to_owned(), Value::Null);
        }
    }
    let status = verify_heartbeat(&ep, &mut response)?;
    Ok(Conditional::Modified { status, etag })
}

fn exchange(dir: &Path, extra: serde_json::Map<String, Value>) -> io::Result<(Endpoint, Value)> {
    verify_dir_no_reparse(dir)?;
    let ep: Endpoint = serde_json::from_slice(&read(&dir.join("local-api.json"), 512)?)?;
    if [ep.token.as_str(), ep.instance.as_str()]
        .iter()
        .any(|s| s.len() != 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(invalid("invalid local API endpoint"));
    }
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, ep.port));
    let mut stream = TcpStream::connect_timeout(&addr, PROBE)?;
    stream.set_write_timeout(Some(PROBE))?;
    // Token first; an empty `extra` sends the unchanged v1 request.
    let mut req = serde_json::Map::new();
    req.insert("status".into(), Value::String(ep.token.to_string()));
    req.extend(extra);
    writeln!(stream, "{}", Value::Object(req))?;
    let response: Value = serde_json::from_slice(&line(&mut stream, LIMIT)?)?;
    Ok((ep, response))
}

/// HTTP port and bearer token of the live daemon. The instance check comes first, so a
/// stale record never sends the token to another process that reused the port.
pub(crate) fn http_endpoint(dir: &Path) -> io::Result<(u16, String)> {
    let (ep, mut response) = exchange(dir, serde_json::Map::new())?;
    verify_heartbeat(&ep, &mut response)?;
    let port = ep.http_port.ok_or_else(|| {
        io::Error::new(io::ErrorKind::Unsupported, "the daemon HTTP API is disabled")
    })?;
    Ok((port, ep.token.to_string()))
}

fn verify_heartbeat(ep: &Endpoint, response: &mut Value) -> io::Result<Value> {
    if response["instance"].as_str() != Some(&ep.instance) {
        return Err(invalid("wrong daemon instance"));
    }
    let status = response["status"].take();
    let stamp = status["updated_at"]
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .ok_or_else(|| invalid("missing heartbeat"))?;
    let age = Utc::now().signed_duration_since(stamp);
    if age < chrono::Duration::zero()
        || age > chrono::Duration::minutes(10)
        || status["pid"].as_u64().unwrap_or(0) == 0
    {
        return Err(invalid("unverified heartbeat"));
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::{RedirectFixture, temp_root};
    use std::{fs, thread};

    const INSTANCE: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn startup_record_runs_after_binding_and_before_descriptor_publication() {
        let dir = crate::storage::tests::TempDir::new("api-ready");
        let descriptor = dir.path().join("local-api.json");
        let busy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = busy.local_addr().unwrap().port();
        let bind = |port, record: &dyn Fn()| {
            Api::bind_with_listeners(dir.path(), "local-api.json", false, Some(port), None, record)
        };
        assert!(bind(port, &|| panic!("failed bind must not log a launch")).is_err());
        assert!(!descriptor.exists());
        let recorded = std::cell::Cell::new(false);
        let _listeners = bind(0, &|| {
            assert!(!descriptor.exists());
            recorded.set(true);
        }).unwrap();
        assert!(recorded.get());
        assert!(descriptor.is_file());
    }

    fn sample() -> Value {
        serde_json::json!({"pid":7,"session_pct":0.0,"weekly_pct":null,"error":null,
            "updated_at":"2026-12-05T00:00:00+00:00"})
    }

    #[test]
    fn token_only_request_keeps_v1_frame_byte_for_byte() {
        let status = sample();
        let v1 =
            serde_json::to_vec(&serde_json::json!({"instance":INSTANCE,"status":status})).unwrap();
        for req in [
            serde_json::json!({"status":"t"}),
            serde_json::json!({"status":"t","compact":false}),
            serde_json::json!({"status":"t","compact":0,"etag":false}),
            serde_json::json!({"status":"t","compact":"yes","if_none_match":7}),
        ] {
            assert_eq!(respond(INSTANCE, &req, &status).unwrap(), v1, "{req}");
        }
    }

    #[test]
    fn etag_is_deterministic_quoted_hex_and_bound_to_instance_and_form() {
        let status = sample();
        let get = |inst: &str, req: Value| -> Value {
            serde_json::from_slice(&respond(inst, &req, &status).unwrap()).unwrap()
        };
        let a = get(INSTANCE, serde_json::json!({"status":"t","etag":true}));
        let b = get(INSTANCE, serde_json::json!({"status":"t","etag":1}));
        let tag = a["etag"].as_str().unwrap();
        assert_eq!(tag.len(), ETAG_HEX + 2);
        assert!(tag.starts_with('"') && tag.ends_with('"'));
        assert!(tag[1..=ETAG_HEX].bytes().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(a["etag"], b["etag"]);
        assert_eq!(a["status"], status);
        let other = get(
            &"f".repeat(32),
            serde_json::json!({"status":"t","etag":true}),
        );
        assert_ne!(other["etag"], a["etag"]);
        let compact = get(
            INSTANCE,
            serde_json::json!({"status":"t","compact":true,"etag":true}),
        );
        assert_ne!(compact["etag"], a["etag"]);
        // Compact alone does not spend bytes on a validator.
        let bare = get(INSTANCE, serde_json::json!({"status":"t","compact":true}));
        assert!(bare.get("etag").is_none());
    }

    #[test]
    fn if_none_match_uses_weak_comparison_lists_and_star() {
        let cur = "\"abc\"";
        for sent in ["\"abc\"", "W/\"abc\"", "\"x\", \"abc\"", "*"] {
            assert!(etag_matches(sent, cur), "{sent}");
        }
        for sent in ["abc", "\"abd\"", "", "W/abc"] {
            assert!(!etag_matches(sent, cur), "{sent}");
        }
    }

    #[test]
    fn not_modified_frame_carries_no_status_and_miss_returns_full_body() {
        let status = sample();
        let first: Value = serde_json::from_slice(
            &respond(
                INSTANCE,
                &serde_json::json!({"status":"t","etag":true}),
                &status,
            )
            .unwrap(),
        )
        .unwrap();
        let tag = first["etag"].clone();
        let hit = respond(
            INSTANCE,
            &serde_json::json!({"status":"t","if_none_match":tag}),
            &status,
        )
        .unwrap();
        let hit: Value = serde_json::from_slice(&hit).unwrap();
        assert_eq!(
            hit,
            serde_json::json!({"instance":INSTANCE,"not_modified":true,"etag":tag})
        );
        let miss: Value = serde_json::from_slice(
            &respond(
                INSTANCE,
                &serde_json::json!({"status":"t","if_none_match":"\"stale\""}),
                &status,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(miss["status"], status);
        assert_eq!(miss["etag"], tag);
    }

    #[test]
    fn compact_lists_unknowns_and_never_turns_them_into_zero() {
        let status = sample();
        let body: Value = serde_json::from_slice(
            &respond(
                INSTANCE,
                &serde_json::json!({"status":"t","compact":"1"}),
                &status,
            )
            .unwrap(),
        )
        .unwrap();
        // Key order depends on whether serde_json's `preserve_order` feature is unified
        // into this build (it is under `cargo test --workspace`), so compare the key set.
        let mut keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["instance", "status", "unknown"]);
        assert_eq!(body["status"]["session_pct"], 0.0);
        assert!(body["status"].get("weekly_pct").is_none());
        let mut unknown: Vec<_> = body["unknown"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        unknown.sort_unstable();
        assert_eq!(unknown, ["error", "weekly_pct"]);
        // A non-object status passes through untouched.
        let odd = compact_body(&Value::from(3));
        assert_eq!(odd, serde_json::json!({"status":3,"unknown":[]}));
    }

    #[test]
    fn transient_accept_errors_are_ignored_while_fatal_errors_propagate() {
        for kind in [
            io::ErrorKind::WouldBlock,
            io::ErrorKind::Interrupted,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::ConnectionAborted,
        ] {
            assert!(is_transient_accept_error(&io::Error::from(kind)));
        }
        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::InvalidInput,
            io::ErrorKind::AddrNotAvailable,
        ] {
            assert!(!is_transient_accept_error(&io::Error::from(kind)));
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn idle_listener_times_out_then_wakes_for_a_queued_probe() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(listener_ready(&listener, Duration::from_millis(10)), Some(false));
        let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        assert_eq!(listener_ready(&listener, Duration::from_secs(1)), Some(true));
        listener.accept().unwrap();
        assert_eq!(listener_ready(&listener, Duration::from_millis(10)), Some(false));
    }

    #[test]
    fn accepted_socket_blocks_until_delayed_client_request_arrives() {
        let dir = temp_root("fw-api-blocking");
        let api = Api::bind(&dir).unwrap();
        let port = api.endpoint.port;
        let token = api.endpoint.token.to_string();
        let instance = api.endpoint.instance.clone();
        let status = serde_json::json!({
            "pid": std::process::id(),
            "updated_at": Utc::now().to_rfc3339(),
        });

        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            // Delay longer than immediate nonblocking read would tolerate, well inside PROBE.
            thread::sleep(Duration::from_millis(30));
            writeln!(stream, "{}", serde_json::json!({"status": token})).unwrap();
            let reply = line(&mut stream, LIMIT).unwrap();
            serde_json::from_slice::<Value>(&reply).unwrap()
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut accepted = false;
        while Instant::now() < deadline {
            api.serve_one(&status).unwrap();
            if client.is_finished() {
                accepted = true;
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(accepted, "server did not finish serving delayed client");
        let response = client.join().unwrap();
        assert_eq!(response["instance"], instance);
        assert_eq!(response["status"]["pid"], std::process::id());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deeply_nested_json_errors_cleanly_without_stack_overflow() {
        // Guards against workspace feature unification enabling serde_json
        // `unbounded_depth`, which would recurse unboundedly on this input.
        let nested = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
        assert!(serde_json::from_slice::<Value>(nested.as_bytes()).is_err());
        assert!(serde_json::from_slice::<Value>("[".repeat(600).as_bytes()).is_err());

        // Over the socket: unauthenticated deep nesting is dropped, server survives.
        let dir = temp_root("fw-api-deep");
        let api = Api::bind(&dir).unwrap();
        let port = api.endpoint.port;
        let status = serde_json::json!({"pid": std::process::id()});
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let _ = writeln!(stream, "{}", "[".repeat(200));
            let mut sink = Vec::new();
            let _ = stream.read_to_end(&mut sink);
            sink
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !client.is_finished() {
            api.serve_one(&status).unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        assert!(client.join().unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn serve_one_survives_aborted_connection_and_still_serves_live_status() {
        let dir = temp_root("fw-api-abort");
        let api = Api::bind(&dir).unwrap();
        let port = api.endpoint.port;
        let status = serde_json::json!({
            "pid": std::process::id(),
            "updated_at": Utc::now().to_rfc3339(),
        });

        // Connect and drop immediately without writing anything.
        let aborted = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        drop(aborted);
        api.serve_one(&status).unwrap();

        let dir_clone = dir.clone();
        let probe = thread::spawn(move || live_status(&dir_clone));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !probe.is_finished() && Instant::now() < deadline {
            api.serve_one(&status).unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        let live = probe.join().unwrap().unwrap();
        assert_eq!(live["pid"], std::process::id());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bind_and_live_status_reject_redirected_dir() {
        let f = RedirectFixture::new("fw-api-reparse");
        assert!(Api::bind(&f.link).is_err());
        assert!(live_status(&f.link).is_err());
        assert!(live_status(&f.link.join("nested")).is_err());
    }
}
