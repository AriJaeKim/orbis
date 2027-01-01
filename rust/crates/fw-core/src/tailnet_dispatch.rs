//! Version 1 of the direct fw-daemon peer protocol. Each transport frame carries one
//! signed envelope. Limit frames to `MAX_FRAME_BYTES` before reading them into memory.
//! The sender supplies a signer and a fresh random nonce for every transmission.
//! Use one receiver per configured peer key across connections. Its replay and
//! request records are process-local. A daemon requiring crash-safe execution must
//! durably claim (sender, client_request_id) before starting the accepted task.

use crate::signing::verify_ed25519;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::str::FromStr;

const TAILSCALE_ULA_PREFIX: [u16; 3] = [0xfd7a, 0x115c, 0xa1e0];

const DOMAIN: &[u8] = b"fw-daemon/tailnet-dispatch/v1\0";
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
const MAX_ID_BYTES: usize = 128;
pub const MAX_FRAME_BYTES: usize =
    DOMAIN.len() + 1 + 16 + 8 + 8 + 3 * 2 + 2 * 253 + MAX_ID_BYTES + MAX_PAYLOAD_BYTES + 64;
pub const MAX_SKEW_SECS: u64 = 120;
pub const REQUEST_RETENTION_SECS: u64 = 24 * 60 * 60;
const MAX_REQUESTS: usize = 256;
const MAX_NONCES: usize = 4096;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    InvalidHost,
    Resolution,
    InvalidFrame,
    InvalidRequestId,
    PayloadTooLarge,
    WrongPeer,
    BadSignature,
    ClockSkew,
    Replay,
    RequestConflict,
    UnknownRequest,
    StreamOrder,
    Capacity,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct TailnetHost(String);

fn tailnet_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

fn tailnet_ipv6(ip: Ipv6Addr) -> bool {
    let [a, b, c, ..] = ip.segments();
    [a, b, c] == TAILSCALE_ULA_PREFIX
}

/// Return `true` when `ip` is a Tailscale CGNAT IPv4 (`100.64.0.0/10`)
/// or Tailscale IPv6 ULA (`fd7a:115c:a1e0::/48`) address.
#[must_use]
pub fn is_tailnet_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => tailnet_ipv4(v4),
        IpAddr::V6(v6) => tailnet_ipv6(v6),
    }
}

impl FromStr for TailnetHost {
    type Err = Error;

    fn from_str(host: &str) -> Result<Self, Error> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return is_tailnet_ip(ip)
                .then(|| Self(ip.to_string()))
                .ok_or(Error::InvalidHost);
        }
        if host.len() > 253 || !host.is_ascii() {
            return Err(Error::InvalidHost);
        }
        let host = host.to_ascii_lowercase();
        let label_ok = |s: &str| {
            (1..=63).contains(&s.len())
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        };
        if !host.ends_with(".ts.net") || !host.split('.').all(label_ok) {
            return Err(Error::InvalidHost);
        }
        Ok(Self(host))
    }
}

impl TailnetHost {
    /// Connect using one of these exact socket addresses, without a second DNS lookup.
    pub fn resolve(&self, port: u16) -> Result<Vec<SocketAddr>, Error> {
        if let Ok(ip) = self.0.parse::<IpAddr>() {
            return checked_addresses(std::iter::once(SocketAddr::new(ip, port)));
        }
        let addresses = (self.0.as_str(), port)
            .to_socket_addrs()
            .map_err(|_| Error::Resolution)?;
        checked_addresses(addresses)
    }
}

fn checked_addresses(
    addresses: impl Iterator<Item = SocketAddr>,
) -> Result<Vec<SocketAddr>, Error> {
    let mut checked = Vec::new();
    for addr in addresses {
        if !is_tailnet_ip(addr.ip()) {
            return Err(Error::InvalidHost);
        }
        checked.push(addr);
    }
    if checked.is_empty() {
        Err(Error::Resolution)
    } else {
        Ok(checked)
    }
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "overlapped named-pipe I/O through Win32")]
pub fn exchange_tailscale_localapi_pipe(
    path: &str,
    request: &[u8],
    max_response_bytes: usize,
    timeout: std::time::Duration,
) -> std::io::Result<Vec<u8>> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr::{null, null_mut};
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{
        ERROR_BROKEN_PIPE, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
        WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, ReadFile,
        SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    if !path.starts_with(r"\\.\pipe\") || path.contains('\0') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "tailscale localapi path must be a Windows named pipe",
        ));
    }
    let deadline = Instant::now() + timeout;
    let wide: Vec<u16> = OsStr::new(path).encode_wide().chain(Some(0)).collect();
    let flags = FILE_ATTRIBUTE_NORMAL
        | FILE_FLAG_OVERLAPPED
        | SECURITY_SQOS_PRESENT
        | SECURITY_IDENTIFICATION;
    // SAFETY: `wide` is NUL-terminated; valid handles are wrapped in `OwnedHandle`.
    let raw_pipe = unsafe {
        CreateFileW(
            wide.as_ptr(), GENERIC_READ | GENERIC_WRITE, 0, null(), OPEN_EXISTING, flags, null_mut(),
        )
    };
    if raw_pipe == INVALID_HANDLE_VALUE { return Err(std::io::Error::last_os_error()); }
    // SAFETY: valid handle from `CreateFileW`, with no other owner.
    let pipe = unsafe { OwnedHandle::from_raw_handle(raw_pipe) };
    // SAFETY: null attributes and a null name are allowed.
    let raw_evt = unsafe { CreateEventW(null(), 1, 0, null()) };
    if raw_evt.is_null() { return Err(std::io::Error::last_os_error()); }
    // SAFETY: valid handle from `CreateEventW`, with no other owner.
    let event = unsafe { OwnedHandle::from_raw_handle(raw_evt) };

    let finish = |ok: i32, imm: u32, ov: &mut OVERLAPPED, deadline: Instant| -> std::io::Result<usize> {
        if ok != 0 { return Ok(imm as usize); }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_IO_PENDING as i32) { return Err(err); }
        let rem = deadline.saturating_duration_since(Instant::now()).as_millis();
        let ms = rem.min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: `event` keeps its handle open for the wait.
        let ready = ms > 0 && unsafe { WaitForSingleObject(event.as_raw_handle(), ms) } == WAIT_OBJECT_0;
        if !ready {
            // SAFETY: Cancel and drain completion before `ov`/buffer can go out of scope.
            unsafe {
                CancelIoEx(pipe.as_raw_handle(), ov);
                let mut ignored = 0u32;
                GetOverlappedResult(pipe.as_raw_handle(), ov, &mut ignored, 1);
            }
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        let mut n = 0u32;
        // SAFETY: the event says the operation in `ov` is done. `n` is writable.
        if unsafe { GetOverlappedResult(pipe.as_raw_handle(), ov, &mut n, 0) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(n as usize)
    };

    let mut written = 0usize;
    while written < request.len() {
        // SAFETY: integers and a nullable handle, so all zeros is valid.
        let (mut ov, mut imm) = (unsafe { std::mem::zeroed::<OVERLAPPED>() }, 0u32);
        ov.hEvent = event.as_raw_handle();
        let slice = &request[written..];
        // SAFETY: `slice` is readable for the length passed. `finish` completes or
        // drains the write, so `slice`, `imm` and `ov` outlive it.
        let ok = unsafe {
            WriteFile(
                pipe.as_raw_handle(), slice.as_ptr(),
                slice.len().min(u32::MAX as usize) as u32, &mut imm, &mut ov,
            )
        };
        let n = finish(ok, imm, &mut ov, deadline)?;
        if n == 0 { return Err(std::io::ErrorKind::WriteZero.into()); }
        written += n;
    }

    let (mut out, mut buf) = (Vec::new(), [0u8; 4096]);
    loop {
        if out.len() > max_response_bytes {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "localapi response too large"));
        }
        // SAFETY: integers and a nullable handle, so all zeros is valid.
        let (mut ov, mut imm) = (unsafe { std::mem::zeroed::<OVERLAPPED>() }, 0u32);
        ov.hEvent = event.as_raw_handle();
        // SAFETY: `buf` is writable for the length passed. `finish` completes or
        // drains the read before `buf`, `imm` or `ov` is used or dropped.
        let ok = unsafe {
            ReadFile(pipe.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, &mut imm, &mut ov)
        };
        match finish(ok, imm, &mut ov, deadline) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if e.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => break,
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Dispatch,
    Status,
    Result,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    pub sender: TailnetHost,
    pub recipient: TailnetHost,
    pub client_request_id: String,
    pub nonce: [u8; 16],
    pub issued_at_secs: u64,
    pub kind: Kind,
    /// Dispatch and the first handback both use zero. Each further handback increments by one.
    pub sequence: u64,
    pub payload: Vec<u8>,
}

fn valid_id(id: &str) -> bool {
    (1..=MAX_ID_BYTES).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

impl Envelope {
    // All integers are big-endian. Hosts and request ID have u16 byte lengths.
    // The payload occupies the rest of the frame before the 64-byte signature.
    fn signing_bytes(&self) -> Result<Vec<u8>, Error> {
        if !valid_id(&self.client_request_id) {
            return Err(Error::InvalidRequestId);
        }
        if self.payload.len() > MAX_PAYLOAD_BYTES {
            return Err(Error::PayloadTooLarge);
        }
        if self.kind == Kind::Dispatch && self.sequence != 0 {
            return Err(Error::StreamOrder);
        }
        let mut frame = DOMAIN.to_vec();
        frame.push(match self.kind {
            Kind::Dispatch => 0,
            Kind::Status => 1,
            Kind::Result => 2,
        });
        frame.extend_from_slice(&self.nonce);
        frame.extend_from_slice(&self.issued_at_secs.to_be_bytes());
        frame.extend_from_slice(&self.sequence.to_be_bytes());
        for field in [&self.sender.0, &self.recipient.0, &self.client_request_id] {
            frame.extend_from_slice(&(field.len() as u16).to_be_bytes());
            frame.extend_from_slice(field.as_bytes());
        }
        frame.extend_from_slice(&self.payload);
        Ok(frame)
    }

    /// Supply the local daemon's Ed25519 signer. The signature covers the entire frame prefix.
    pub fn sign(&self, signer: impl FnOnce(&[u8]) -> [u8; 64]) -> Result<Vec<u8>, Error> {
        let mut frame = self.signing_bytes()?;
        let signature = signer(&frame);
        frame.extend_from_slice(&signature);
        Ok(frame)
    }

    fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let mut input = bytes.strip_prefix(DOMAIN).ok_or(Error::InvalidFrame)?;
        let kind = match take::<1>(&mut input)? {
            [0] => Kind::Dispatch,
            [1] => Kind::Status,
            [2] => Kind::Result,
            _ => return Err(Error::InvalidFrame),
        };
        let nonce = take(&mut input)?;
        let issued_at_secs = u64::from_be_bytes(take(&mut input)?);
        let sequence = u64::from_be_bytes(take(&mut input)?);
        let sender = field(&mut input)?.parse()?;
        let recipient = field(&mut input)?.parse()?;
        let client_request_id = field(&mut input)?;
        if !valid_id(client_request_id) {
            return Err(Error::InvalidRequestId);
        }
        if input.len() > MAX_PAYLOAD_BYTES {
            return Err(Error::PayloadTooLarge);
        }
        if kind == Kind::Dispatch && sequence != 0 {
            return Err(Error::StreamOrder);
        }
        Ok(Self {
            sender,
            recipient,
            client_request_id: client_request_id.to_owned(),
            nonce,
            issued_at_secs,
            kind,
            sequence,
            payload: input.to_vec(),
        })
    }
}

fn take<const N: usize>(input: &mut &[u8]) -> Result<[u8; N], Error> {
    input
        .split_off(..N)
        .and_then(|b| b.try_into().ok())
        .ok_or(Error::InvalidFrame)
}

fn field<'a>(input: &mut &'a [u8]) -> Result<&'a str, Error> {
    let len = usize::from(u16::from_be_bytes(take(input)?));
    std::str::from_utf8(input.split_off(..len).ok_or(Error::InvalidFrame)?)
        .map_err(|_| Error::InvalidFrame)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Accepted {
    /// Only this outcome authorizes execution.
    NewTask(Envelope),
    /// Authenticated retry with a fresh nonce and identical task bytes.
    DuplicateTask,
    Handback(Envelope),
}

struct Record<T> {
    value: T,
    expires: u64,
}

/// A peer public key comes from trusted configuration, never from the frame.
pub struct Receiver {
    local: TailnetHost,
    peer: TailnetHost,
    peer_key: [u8; 32],
    last_now: u64,
    nonces: HashMap<[u8; 16], u64>,
    tasks: HashMap<String, Record<Vec<u8>>>,
    // None marks a terminal result.
    streams: HashMap<String, Record<Option<u64>>>,
}

impl Receiver {
    pub fn new(local: TailnetHost, peer: TailnetHost, peer_key: [u8; 32]) -> Result<Self, Error> {
        if local == peer {
            return Err(Error::WrongPeer);
        }
        Ok(Self {
            local,
            peer,
            peer_key,
            last_now: 0,
            nonces: HashMap::new(),
            tasks: HashMap::new(),
            streams: HashMap::new(),
        })
    }

    fn expire(&mut self, now: u64) -> Result<(), Error> {
        if now < self.last_now {
            return Err(Error::ClockSkew);
        }
        self.last_now = now;
        self.nonces.retain(|_, exp| *exp >= now);
        self.tasks.retain(|_, r| r.expires >= now);
        self.streams.retain(|_, r| r.expires >= now);
        Ok(())
    }

    /// Register a locally issued task before sending. Retrying registration preserves stream progress.
    pub fn expect_handbacks(&mut self, id: &str, now: u64) -> Result<(), Error> {
        if !valid_id(id) {
            return Err(Error::InvalidRequestId);
        }
        self.expire(now)?;
        if self.streams.contains_key(id) {
            return Ok(());
        }
        if self.streams.len() >= MAX_REQUESTS {
            return Err(Error::Capacity);
        }
        self.streams.insert(
            id.to_owned(),
            Record {
                value: Some(0),
                expires: now.saturating_add(REQUEST_RETENTION_SECS),
            },
        );
        Ok(())
    }

    /// Use local Unix time, in seconds. Failed authentication or sequencing never claims a nonce.
    /// Pass the remote IP from the accepted socket.
    pub fn receive(
        &mut self,
        remote_ip: IpAddr,
        frame: &[u8],
        now: u64,
    ) -> Result<Accepted, Error> {
        if !is_tailnet_ip(remote_ip) {
            return Err(Error::InvalidHost);
        }
        if self
            .peer
            .0
            .parse::<IpAddr>()
            .is_ok_and(|expected| expected != remote_ip)
        {
            return Err(Error::WrongPeer);
        }
        if frame.len() > MAX_FRAME_BYTES {
            return Err(Error::InvalidFrame);
        }
        let end = frame.len().checked_sub(64).ok_or(Error::InvalidFrame)?;
        let (bytes, signature) = frame.split_at(end);
        let msg = Envelope::parse(bytes)?;
        if msg.sender != self.peer || msg.recipient != self.local {
            return Err(Error::WrongPeer);
        }
        if msg.issued_at_secs.abs_diff(now) > MAX_SKEW_SECS {
            return Err(Error::ClockSkew);
        }
        if !verify_ed25519(&self.peer_key, bytes, signature) {
            return Err(Error::BadSignature);
        }
        self.expire(now)?;
        if self.nonces.contains_key(&msg.nonce) {
            return Err(Error::Replay);
        }
        if self.nonces.len() >= MAX_NONCES {
            return Err(Error::Capacity);
        }
        let nonce = msg.nonce;
        let nonce_expiry = msg.issued_at_secs.saturating_add(MAX_SKEW_SECS);
        let expires = now.saturating_add(REQUEST_RETENTION_SECS);
        let accepted = match msg.kind {
            Kind::Dispatch => {
                if let Some(prior) = self.tasks.get_mut(&msg.client_request_id) {
                    if prior.value != msg.payload {
                        return Err(Error::RequestConflict);
                    }
                    prior.expires = expires;
                    Accepted::DuplicateTask
                } else {
                    if self.tasks.len() >= MAX_REQUESTS {
                        return Err(Error::Capacity);
                    }
                    self.tasks.insert(
                        msg.client_request_id.clone(),
                        Record {
                            value: msg.payload.clone(),
                            expires,
                        },
                    );
                    Accepted::NewTask(msg)
                }
            }
            Kind::Status | Kind::Result => {
                let stream = self
                    .streams
                    .get_mut(&msg.client_request_id)
                    .ok_or(Error::UnknownRequest)?;
                if stream.value != Some(msg.sequence) {
                    return Err(Error::StreamOrder);
                }
                stream.value = match msg.kind {
                    Kind::Status => Some(msg.sequence.checked_add(1).ok_or(Error::StreamOrder)?),
                    _ => None,
                };
                stream.expires = expires;
                Accepted::Handback(msg)
            }
        };
        self.nonces.insert(nonce, nonce_expiry);
        Ok(accepted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    const REMOTE: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1));

    #[test]
    fn public_socket_cannot_deliver_a_valid_signed_task() {
        let msg = message(Kind::Dispatch, 0, 1);
        let frame = sign(&msg, 7);
        let mut rx = receiver();
        assert_eq!(
            rx.receive("8.8.8.8".parse().unwrap(), &frame, 500),
            Err(Error::InvalidHost)
        );
        let mut literal = msg;
        literal.sender = "100.64.0.3".parse().unwrap();
        rx.peer = literal.sender.clone();
        assert_eq!(
            rx.receive(REMOTE, &sign(&literal, 7), 500),
            Err(Error::WrongPeer)
        );
    }

    fn message(kind: Kind, sequence: u64, nonce: u8) -> Envelope {
        Envelope {
            sender: "a.tail.ts.net".parse().unwrap(),
            recipient: "100.64.0.2".parse().unwrap(),
            client_request_id: "req-1".into(),
            nonce: [nonce; 16],
            issued_at_secs: 500,
            kind,
            sequence,
            payload: b"task".to_vec(),
        }
    }

    fn sign(msg: &Envelope, seed: u8) -> Vec<u8> {
        let key = SigningKey::from_bytes(&[seed; 32]);
        msg.sign(|bytes| key.sign(bytes).to_bytes()).unwrap()
    }

    fn receiver() -> Receiver {
        let msg = message(Kind::Dispatch, 0, 1);
        Receiver::new(
            msg.recipient,
            msg.sender,
            SigningKey::from_bytes(&[7; 32]).verifying_key().to_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn hosts_and_resolved_addresses_are_tailnet_only() {
        for host in [
            "100.64.0.0",
            "100.127.255.255",
            "fd7a:115c:a1e0::1",
            "fd7a:115c:a1e0:ab12::34",
            "fd7a:115c:a1e0:ffff:ffff:ffff:ffff:ffff",
            "Node.Example.TS.NET",
        ] {
            assert!(host.parse::<TailnetHost>().is_ok(), "{host}");
        }
        for host in [
            "100.63.255.255",
            "100.128.0.0",
            "127.0.0.1",
            "10.0.0.1",
            "::ffff:100.64.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "fd7a:115c:a1df::1",
            "fd7a:115c:a1e1::1",
            "ts.net",
            ".ts.net",
            "bad..ts.net",
            "bad-.ts.net",
            "a.ts.net.evil.com",
            "evil.net/a.ts.net",
            "x@y.ts.net",
            "a.ts.net:443",
            "a.ts.net.",
            "x\0.ts.net",
            "é.ts.net",
        ] {
            assert_eq!(
                host.parse::<TailnetHost>(),
                Err(Error::InvalidHost),
                "{host}"
            );
        }
        let addr: SocketAddr = "100.64.0.1:443".parse().unwrap();
        assert_eq!(
            "100.64.0.1".parse::<TailnetHost>().unwrap().resolve(443),
            Ok(vec![addr])
        );
        let v6_addr: SocketAddr = "[fd7a:115c:a1e0::42]:8444".parse().unwrap();
        assert_eq!(
            "fd7a:115c:a1e0::42"
                .parse::<TailnetHost>()
                .unwrap()
                .resolve(8444),
            Ok(vec![v6_addr])
        );
        assert_eq!(
            checked_addresses([addr, v6_addr].into_iter()),
            Ok(vec![addr, v6_addr])
        );
        for other in ["8.8.8.8:443", "[::1]:443", "[fd7a:115c:a1e1::1]:443"] {
            assert_eq!(
                checked_addresses([addr, other.parse().unwrap()].into_iter()),
                Err(Error::InvalidHost)
            );
        }
        assert_eq!(
            checked_addresses(std::iter::empty()),
            Err(Error::Resolution)
        );
    }

    #[test]
    fn ipv6_ula_peer_can_deliver_and_enforce_literal_ip() {
        let sender_ip: IpAddr = "fd7a:115c:a1e0::10".parse().unwrap();
        let other_ula: IpAddr = "fd7a:115c:a1e0::11".parse().unwrap();
        let mut msg = message(Kind::Dispatch, 0, 9);
        msg.sender = "fd7a:115c:a1e0::10".parse().unwrap();
        msg.recipient = "fd7a:115c:a1e0::20".parse().unwrap();
        let key = SigningKey::from_bytes(&[7; 32]).verifying_key().to_bytes();
        let mut rx = Receiver::new(msg.recipient.clone(), msg.sender.clone(), key).unwrap();
        let frame = sign(&msg, 7);
        assert_eq!(
            rx.receive("fe80::1".parse().unwrap(), &frame, 500),
            Err(Error::InvalidHost)
        );
        assert_eq!(rx.receive(other_ula, &frame, 500), Err(Error::WrongPeer));
        assert_eq!(
            rx.receive(sender_ip, &frame, 500),
            Ok(Accepted::NewTask(msg))
        );
    }

    #[cfg(windows)]
    #[test]
    fn localapi_pipe_rejects_non_pipe_paths() {
        let req = b"GET /localapi/v0/status HTTP/1.0\r\n\r\n";
        let timeout = std::time::Duration::from_millis(50);
        for bad in [r"C:\Windows\System32\cmd.exe", r"\\server\share\pipe", "rel/path", "\\\\.\\pipe\\a\0b"] {
            let err = exchange_tailscale_localapi_pipe(bad, req, 1024, timeout).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{bad}");
        }
    }

    #[test]
    fn authenticates_payload_context_and_identity_before_claiming() {
        let msg = message(Kind::Dispatch, 0, 1);
        let good = sign(&msg, 7);
        let mut rx = receiver();
        assert_eq!(
            rx.receive(REMOTE, &sign(&msg, 8), 500),
            Err(Error::BadSignature)
        );
        for index in [
            DOMAIN.len(),
            DOMAIN.len() + 1,
            good.len() - 65,
            good.len() - 1,
        ] {
            let mut bad = good.clone();
            bad[index] ^= 1;
            assert_eq!(rx.receive(REMOTE, &bad, 500), Err(Error::BadSignature));
        }
        for wrong_sender in [false, true] {
            let mut wrong = msg.clone();
            let address = "other.ts.net".parse().unwrap();
            if wrong_sender {
                wrong.sender = address;
            } else {
                wrong.recipient = address;
            }
            assert_eq!(
                rx.receive(REMOTE, &sign(&wrong, 7), 500),
                Err(Error::WrongPeer)
            );
        }
        assert_eq!(rx.receive(REMOTE, &good, 500), Ok(Accepted::NewTask(msg)));
    }

    #[test]
    fn replay_and_skew_boundaries_survive_retries_and_clock_rollback() {
        let mut rx = receiver();
        let frame = sign(&message(Kind::Dispatch, 0, 1), 7);
        assert_eq!(rx.receive(REMOTE, &frame, 379), Err(Error::ClockSkew));
        assert!(matches!(
            rx.receive(REMOTE, &frame, 380),
            Ok(Accepted::NewTask(_))
        ));
        assert_eq!(rx.receive(REMOTE, &frame, 620), Err(Error::Replay));
        assert_eq!(rx.receive(REMOTE, &frame, 621), Err(Error::ClockSkew));
        rx.expect_handbacks("other", 621).unwrap();
        assert_eq!(rx.receive(REMOTE, &frame, 619), Err(Error::ClockSkew));
        let mut retry = message(Kind::Dispatch, 0, 2);
        retry.issued_at_secs = 621;
        assert_eq!(
            rx.receive(REMOTE, &sign(&retry, 7), 621),
            Ok(Accepted::DuplicateTask)
        );
        retry.nonce = [3; 16];
        retry.payload.push(0);
        assert_eq!(
            rx.receive(REMOTE, &sign(&retry, 7), 621),
            Err(Error::RequestConflict)
        );
    }

    #[test]
    fn stream_requires_known_request_and_contiguous_sequence_until_result() {
        let mut rx = receiver();
        let first = message(Kind::Status, 0, 1);
        let result = message(Kind::Result, 1, 2);
        assert_eq!(
            rx.receive(REMOTE, &sign(&first, 7), 500),
            Err(Error::UnknownRequest)
        );
        rx.expect_handbacks("req-1", 500).unwrap();
        assert_eq!(
            rx.receive(REMOTE, &sign(&result, 7), 500),
            Err(Error::StreamOrder)
        );
        assert_eq!(
            rx.receive(REMOTE, &sign(&first, 7), 500),
            Ok(Accepted::Handback(first))
        );
        rx.expect_handbacks("req-1", 501).unwrap();
        assert_eq!(
            rx.receive(REMOTE, &sign(&result, 7), 501),
            Ok(Accepted::Handback(result))
        );
        let extra = message(Kind::Status, 2, 3);
        assert_eq!(
            rx.receive(REMOTE, &sign(&extra, 7), 501),
            Err(Error::StreamOrder)
        );
    }

    #[test]
    fn bounds_apply_to_signer_and_untrusted_frames() {
        let mut msg = message(Kind::Dispatch, 0, 1);
        msg.payload.resize(MAX_PAYLOAD_BYTES, 0);
        let mut rx = receiver();
        let mut frame = sign(&msg, 7);
        assert_eq!(
            rx.receive(REMOTE, &frame, 500),
            Ok(Accepted::NewTask(msg.clone()))
        );
        frame.insert(frame.len() - 64, 0);
        assert_eq!(rx.receive(REMOTE, &frame, 500), Err(Error::PayloadTooLarge));
        msg.payload.push(0);
        assert_eq!(msg.sign(|_| panic!()), Err(Error::PayloadTooLarge));
        for bad in [
            vec![0; MAX_FRAME_BYTES + 1],
            vec![0; 63],
            [DOMAIN, &[0; 65]].concat(),
        ] {
            assert_eq!(rx.receive(REMOTE, &bad, 500), Err(Error::InvalidFrame));
        }
        msg.client_request_id = "request\n2".into();
        assert_eq!(msg.sign(|_| panic!()), Err(Error::InvalidRequestId));
    }

    #[test]
    fn saturation_preserves_live_records_and_expiration_reclaims_space() {
        let mut rx = receiver();
        for i in 0..MAX_REQUESTS {
            rx.expect_handbacks(&i.to_string(), 500).unwrap();
        }
        assert_eq!(rx.expect_handbacks("next", 500), Err(Error::Capacity));
        rx.expect_handbacks("0", 500).unwrap();
        rx.expect_handbacks("next", 501 + REQUEST_RETENTION_SECS)
            .unwrap();
        assert_eq!(rx.streams.len(), 1);
    }
}
