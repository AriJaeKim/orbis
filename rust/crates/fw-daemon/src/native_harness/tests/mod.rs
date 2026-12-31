use super::*;
use super::error::{extract_http_error_summary, sanitize_error};
use super::http_wire::{
    HEADER_END, MAX_CHUNK_SIZE_LINE_BYTES, MAX_INFORMATIONAL_RESPONSES, find_subslice,
    parse_response_headers, read_http_response,
};
use super::response::parse_chat_completions_response;
use super::runner::{fingerprint, positional_patch};
use super::transport::{
    SocketTimeoutControl, connect_candidates_with_deadline, write_all_with_deadline,
};
use fw_core::secrets::REDACTED;
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

mod payload_and_usage;
mod prefix_cache;
mod redaction_and_errors;
mod target_and_origin_validation;
mod transport_and_framing;

/// Spawn a one-shot loopback mock TCP server that reads the incoming HTTP request
/// (headers + Content-Length body) and writes `raw_response` back.
pub(crate) fn spawn_one_shot_server(raw_response: Vec<u8>) -> (String, thread::JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
    let addr = listener.local_addr().expect("local_addr");
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

        let mut received = Vec::new();
        let mut buf = [0u8; 4096];
        let mut content_len: Option<usize> = None;
        let mut header_end: Option<usize> = None;

        loop {
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            received.extend_from_slice(&buf[..n]);
            if header_end.is_none()
                && let Some(pos) = find_subslice(&received, HEADER_END)
            {
                header_end = Some(pos + HEADER_END.len());
                let head_str = String::from_utf8_lossy(&received[..pos]);
                for line in head_str.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse::<usize>().ok();
                    }
                }
            }
            if let (Some(h_end), Some(c_len)) = (header_end, content_len)
                && received.len() >= h_end + c_len
            {
                break;
            }
        }

        let _ = stream.write_all(&raw_response);
        let _ = stream.flush();
        received
    });
    (format!("http://127.0.0.1:{}", addr.port()), handle)
}

pub(super) struct MemoryStream {
    cursor: io::Cursor<Vec<u8>>,
    pub(super) read_timeouts: Vec<Duration>,
    pub(super) write_timeouts: Vec<Duration>,
    pub(super) per_op_delay: Duration,
    pub(super) flush_delay: Duration,
    pub(super) max_chunk: usize,
    written: Vec<u8>,
}

impl MemoryStream {
    pub(super) fn new(data: Vec<u8>) -> Self {
        Self {
            cursor: io::Cursor::new(data),
            read_timeouts: Vec::new(),
            write_timeouts: Vec::new(),
            per_op_delay: Duration::ZERO,
            flush_delay: Duration::ZERO,
            max_chunk: usize::MAX,
            written: Vec::new(),
        }
    }
}

impl SocketTimeoutControl for MemoryStream {
    fn apply_write_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.write_timeouts.push(timeout);
        Ok(())
    }

    fn apply_read_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.read_timeouts.push(timeout);
        Ok(())
    }
}

impl Read for MemoryStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.per_op_delay.is_zero() {
            thread::sleep(self.per_op_delay);
        }
        let cap = buf.len().min(self.max_chunk);
        self.cursor.read(&mut buf[..cap])
    }
}

impl Write for MemoryStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.per_op_delay.is_zero() {
            thread::sleep(self.per_op_delay);
        }
        let take = buf.len().min(self.max_chunk);
        self.written.extend_from_slice(&buf[..take]);
        Ok(take)
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.flush_delay.is_zero() {
            thread::sleep(self.flush_delay);
        }
        Ok(())
    }
}

pub(super) struct SegmentedStream {
    segments: std::collections::VecDeque<Vec<u8>>,
}

impl SegmentedStream {
    pub(super) fn new(segments: Vec<Vec<u8>>) -> Self {
        Self {
            segments: segments.into(),
        }
    }
}

impl SocketTimeoutControl for SegmentedStream {
    fn apply_write_timeout(&mut self, _timeout: Duration) -> io::Result<()> {
        Ok(())
    }

    fn apply_read_timeout(&mut self, _timeout: Duration) -> io::Result<()> {
        Ok(())
    }
}

impl Read for SegmentedStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(mut front) = self.segments.pop_front() else {
            return Ok(0);
        };
        let take = front.len().min(buf.len());
        buf[..take].copy_from_slice(&front[..take]);
        if take < front.len() {
            self.segments.push_front(front.split_off(take));
        }
        Ok(take)
    }
}
