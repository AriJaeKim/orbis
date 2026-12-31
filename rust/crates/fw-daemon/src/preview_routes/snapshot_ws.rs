//! Minimal pure-Rust RFC 6455 loopback WebSocket client for headless CDP snapshots.
//!
//! Zero external crates: implements FIPS 180-4 SHA-1 + Base64 for the
//! `Sec-WebSocket-Accept` handshake, masked client frames, fragmented server
//! text frames, Ping/Pong, Close handling, bounded message caps, and
//! frame-boundary-safe idle timeouts.
#![forbid(unsafe_code)]

use crate::preview_routes::snapshot::SnapshotError;
use serde_json::Value;
use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_WS_HANDSHAKE_BYTES: usize = 16 * 1024;
/// Upper bound for one assembled CDP WebSocket message (8 MiB covers JSON-escaped 2 MiB HTML).
const MAX_CDP_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// Pure-Rust FIPS 180-4 SHA-1 (used strictly for RFC 6455 `Sec-WebSocket-Accept`).
pub(crate) fn sha1(input: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(input.len() + 72);
    msg.extend_from_slice(input);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for block in msg.as_chunks::<64>().0 {
        for (i, &chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(chunk);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc_u32),
                _ => (b ^ c ^ d, 0xca62_c1d6_u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Compute the expected RFC 6455 `Sec-WebSocket-Accept` value for `client_key`.
pub(crate) fn ws_accept_key(client_key: &str) -> String {
    let mut combined = String::with_capacity(client_key.len() + WS_GUID.len());
    combined.push_str(client_key);
    combined.push_str(WS_GUID);
    base64_encode(&sha1(combined.as_bytes()))
}

pub(crate) fn remaining_or_timeout(deadline: Instant) -> Result<Duration, SnapshotError> {
    let now = Instant::now();
    if now >= deadline {
        Err(SnapshotError::Timeout)
    } else {
        Ok(deadline.saturating_duration_since(now))
    }
}

fn map_io_err(err: &io::Error) -> SnapshotError {
    match err.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => SnapshotError::Timeout,
        _ => SnapshotError::CaptureFailed,
    }
}

fn write_all_deadline(
    stream: &mut TcpStream,
    mut data: &[u8],
    deadline: Instant,
) -> Result<(), SnapshotError> {
    while !data.is_empty() {
        let rem = remaining_or_timeout(deadline)?;
        let _ = stream.set_write_timeout(Some(rem));
        match stream.write(data) {
            Ok(0) => return Err(SnapshotError::CaptureFailed),
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(map_io_err(&e)),
        }
    }
    Ok(())
}

pub(crate) struct CdpSocket {
    stream: TcpStream,
    pending: Vec<u8>,
    pending_pos: usize,
}

impl CdpSocket {
    pub(crate) fn connect(
        cdp_port: u16,
        ws_path: &str,
        deadline: Instant,
    ) -> Result<Self, SnapshotError> {
        let addr = SocketAddr::from(([127, 0, 0, 1], cdp_port));
        let rem = remaining_or_timeout(deadline)?;
        let mut stream = TcpStream::connect_timeout(&addr, rem).map_err(|e| map_io_err(&e))?;
        let mut key_bytes = [0u8; 16];
        getrandom::fill(&mut key_bytes).map_err(|_| SnapshotError::CaptureFailed)?;
        let client_key = base64_encode(&key_bytes);
        let expected_accept = ws_accept_key(&client_key);

        let upgrade = format!(
            "GET {ws_path} HTTP/1.1\r\n\
             Host: 127.0.0.1:{cdp_port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {client_key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        write_all_deadline(&mut stream, upgrade.as_bytes(), deadline)?;

        let mut head = Vec::with_capacity(1024);
        let mut buf = [0u8; 2048];
        let head_end = loop {
            let rem = remaining_or_timeout(deadline)?;
            let _ = stream.set_read_timeout(Some(rem));
            match stream.read(&mut buf) {
                Ok(0) => return Err(SnapshotError::CaptureFailed),
                Ok(n) => {
                    head.extend_from_slice(&buf[..n]);
                    if let Some(pos) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                    if head.len() > MAX_WS_HANDSHAKE_BYTES {
                        return Err(SnapshotError::CaptureFailed);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(map_io_err(&e)),
            }
        };

        let mut headers = [httparse::EMPTY_HEADER; 32];
        let mut resp = httparse::Response::new(&mut headers);
        if !matches!(resp.parse(&head[..head_end]), Ok(httparse::Status::Complete(_)))
            || resp.code != Some(101)
        {
            return Err(SnapshotError::CaptureFailed);
        }
        let mut upgrade_ok = false;
        let mut conn_ok = false;
        let mut accept_ok = false;
        for h in resp.headers {
            let val = std::str::from_utf8(h.value).unwrap_or("").trim();
            if h.name.eq_ignore_ascii_case("upgrade") && val.eq_ignore_ascii_case("websocket") {
                upgrade_ok = true;
            } else if h.name.eq_ignore_ascii_case("connection")
                && val.to_ascii_lowercase().contains("upgrade")
            {
                conn_ok = true;
            } else if h.name.eq_ignore_ascii_case("sec-websocket-accept")
                && val == expected_accept
            {
                accept_ok = true;
            }
        }
        if !(upgrade_ok && conn_ok && accept_ok) {
            return Err(SnapshotError::CaptureFailed);
        }

        Ok(Self {
            stream,
            pending: head[head_end..].to_vec(),
            pending_pos: 0,
        })
    }

    pub(crate) fn send_frame(
        &mut self,
        opcode: u8,
        payload: &[u8],
        deadline: Instant,
    ) -> Result<(), SnapshotError> {
        let mut mask = [0u8; 4];
        getrandom::fill(&mut mask).map_err(|_| SnapshotError::CaptureFailed)?;
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | (opcode & 0x0f));
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | (len as u8));
        } else if len <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i & 3]);
        }
        write_all_deadline(&mut self.stream, &frame, deadline)
    }

    pub(crate) fn send_json(&mut self, msg: &Value, deadline: Instant) -> Result<(), SnapshotError> {
        self.send_frame(0x1, msg.to_string().as_bytes(), deadline)
    }

    fn read_exact_deadline(
        &mut self,
        dst: &mut [u8],
        first_byte_deadline: Instant,
        overall_deadline: Instant,
        allow_idle_timeout: bool,
    ) -> Result<bool, SnapshotError> {
        if allow_idle_timeout && Instant::now() >= first_byte_deadline {
            return Ok(false);
        }
        let mut filled = 0usize;
        while filled < dst.len() {
            if self.pending_pos < self.pending.len() {
                let avail = self.pending.len() - self.pending_pos;
                let take = (dst.len() - filled).min(avail);
                dst[filled..filled + take]
                    .copy_from_slice(&self.pending[self.pending_pos..self.pending_pos + take]);
                self.pending_pos += take;
                filled += take;
                if self.pending_pos == self.pending.len() {
                    self.pending.clear();
                    self.pending_pos = 0;
                }
                continue;
            }
            let active_deadline = if filled == 0 && allow_idle_timeout {
                first_byte_deadline
            } else {
                overall_deadline
            };
            let now = Instant::now();
            if now >= active_deadline {
                return if filled == 0 && allow_idle_timeout {
                    Ok(false)
                } else {
                    Err(SnapshotError::Timeout)
                };
            }
            let rem = active_deadline.saturating_duration_since(now);
            let _ = self.stream.set_read_timeout(Some(rem));
            let mut tmp = [0u8; 8192];
            match self.stream.read(&mut tmp) {
                Ok(0) => return Err(SnapshotError::CaptureFailed),
                Ok(n) => {
                    self.pending.extend_from_slice(&tmp[..n]);
                    self.pending_pos = 0;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e)
                    if filled == 0
                        && allow_idle_timeout
                        && matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) =>
                {
                    return Ok(false);
                }
                Err(e) => return Err(map_io_err(&e)),
            }
        }
        Ok(true)
    }

    /// Receive one text message. When `allow_idle_timeout` is true, returns `Ok(None)` cleanly
    /// if `wait_deadline` expires before the first byte of a frame arrives.
    pub(crate) fn recv_text(
        &mut self,
        wait_deadline: Instant,
        overall_deadline: Instant,
        allow_idle_timeout: bool,
    ) -> Result<Option<String>, SnapshotError> {
        let mut assembled = Vec::new();
        let mut expecting_continuation = false;
        loop {
            let mut hdr = [0u8; 2];
            let got = self.read_exact_deadline(
                &mut hdr,
                wait_deadline,
                overall_deadline,
                allow_idle_timeout && !expecting_continuation,
            )?;
            if !got {
                return Ok(None);
            }
            let fin = (hdr[0] & 0x80) != 0;
            let opcode = hdr[0] & 0x0f;
            let masked = (hdr[1] & 0x80) != 0;
            let len7 = (hdr[1] & 0x7f) as u64;
            let payload_len: usize = if len7 < 126 {
                len7 as usize
            } else if len7 == 126 {
                let mut ext = [0u8; 2];
                self.read_exact_deadline(&mut ext, overall_deadline, overall_deadline, false)?;
                u16::from_be_bytes(ext) as usize
            } else {
                let mut ext = [0u8; 8];
                self.read_exact_deadline(&mut ext, overall_deadline, overall_deadline, false)?;
                usize::try_from(u64::from_be_bytes(ext)).map_err(|_| SnapshotError::CaptureFailed)?
            };

            if payload_len > MAX_CDP_MESSAGE_BYTES
                || assembled.len().saturating_add(payload_len) > MAX_CDP_MESSAGE_BYTES
            {
                return Err(SnapshotError::CaptureFailed);
            }
            let mut mask = [0u8; 4];
            if masked {
                self.read_exact_deadline(&mut mask, overall_deadline, overall_deadline, false)?;
            }
            let mut payload = vec![0u8; payload_len];
            if payload_len > 0 {
                self.read_exact_deadline(&mut payload, overall_deadline, overall_deadline, false)?;
                if masked {
                    for (i, b) in payload.iter_mut().enumerate() {
                        *b ^= mask[i & 3];
                    }
                }
            }

            match opcode {
                0x8 => return Err(SnapshotError::CaptureFailed),
                0x9 => {
                    let pong_payload = &payload[..payload.len().min(125)];
                    let _ = self.send_frame(0xA, pong_payload, overall_deadline);
                }
                0xA => {}
                0x1 => {
                    if expecting_continuation {
                        return Err(SnapshotError::CaptureFailed);
                    }
                    assembled.extend_from_slice(&payload);
                    if fin {
                        let text = String::from_utf8(assembled)
                            .map_err(|_| SnapshotError::CaptureFailed)?;
                        return Ok(Some(text));
                    }
                    expecting_continuation = true;
                }
                0x0 => {
                    if !expecting_continuation {
                        return Err(SnapshotError::CaptureFailed);
                    }
                    assembled.extend_from_slice(&payload);
                    if fin {
                        let text = String::from_utf8(assembled)
                            .map_err(|_| SnapshotError::CaptureFailed)?;
                        return Ok(Some(text));
                    }
                }
                _ => return Err(SnapshotError::CaptureFailed),
            }
        }
    }
}
