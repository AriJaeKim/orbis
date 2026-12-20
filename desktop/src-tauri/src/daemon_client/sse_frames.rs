use super::{DaemonClientError, DaemonErrorCode, SseFrame};

fn parse_sse_block(block: &str) -> Option<SseFrame> {
    let mut id: Option<String> = None;
    let mut event: Option<String> = None;
    let mut data_lines: Vec<&str> = Vec::new();
    for line in block.split('\n') {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "id" if !value.contains('\0') => id = Some(value.to_owned()),
            "event" => event = Some(value.to_owned()),
            "data" => data_lines.push(value),
            _ => {}
        }
    }
    if !data_lines.is_empty() || event.is_some() || id.is_some() {
        Some(SseFrame { id, event, data: data_lines.join("\n") })
    } else {
        None
    }
}

/// Find the earliest raw-byte SSE frame boundary (`\r\n\r\n`, `\n\n`, or mixed line endings),
/// returning `(frame_end, delimiter_len)`. ASCII CR/LF bytes never occur inside multi-byte UTF-8 sequences.
fn find_sse_frame_end(buf: &[u8]) -> Option<(usize, usize)> {
    for (i, &b) in buf.iter().enumerate() {
        if b == b'\n' {
            if buf.get(i + 1) == Some(&b'\n') {
                return Some((i, 2));
            }
            if buf.get(i + 1..i + 3) == Some(b"\r\n") {
                return Some((i, 3));
            }
        } else if b == b'\r' {
            if buf.get(i + 1..i + 4) == Some(b"\n\r\n") {
                return Some((i, 4));
            }
            if buf.get(i + 1..i + 3) == Some(b"\n\n") {
                return Some((i, 3));
            }
            if buf.get(i + 1) == Some(&b'\r') {
                return Some((i, 2));
            }
        }
    }
    None
}

/// Incrementally decode SSE body bytes without treating a chunk boundary as malformed UTF-8.
/// The pending buffer can only contain the incomplete suffix of one UTF-8 scalar (at most 3 bytes).
#[derive(Default)]
pub(super) struct SseUtf8Decoder {
    pub(super) pending: Vec<u8>,
}

impl SseUtf8Decoder {
    pub(super) fn push(&mut self, bytes: &[u8]) -> String {
        let mut input = std::mem::take(&mut self.pending);
        input.extend_from_slice(bytes);
        let mut output = String::new();
        let mut offset = 0;
        while offset < input.len() {
            match std::str::from_utf8(&input[offset..]) {
                Ok(valid) => {
                    output.push_str(valid);
                    break;
                }
                Err(error) => {
                    let valid_end = offset + error.valid_up_to();
                    output.push_str(std::str::from_utf8(&input[offset..valid_end]).expect("validated UTF-8 prefix"));
                    offset = valid_end;
                    match error.error_len() {
                        Some(invalid_len) => {
                            output.push('\u{fffd}');
                            offset += invalid_len;
                        }
                        None => {
                            self.pending.extend_from_slice(&input[offset..]);
                            debug_assert!(self.pending.len() <= 3);
                            break;
                        }
                    }
                }
            }
        }
        output
    }

    pub(super) fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            String::new()
        } else {
            self.pending.clear();
            "\u{fffd}".to_owned()
        }
    }
}

/// Drain and UTF-8 decode all complete SSE frames from `byte_buf`.
/// Returns `Ok(true)` when `max_events` is reached. `byte_buf` contains only valid UTF-8.
pub(super) fn drain_complete_sse_frames(
    byte_buf: &mut Vec<u8>,
    frames: &mut Vec<SseFrame>,
    latest_id: &mut Option<String>,
    max_events: usize,
) -> Result<bool, DaemonClientError> {
    while let Some((frame_end, delim_len)) = find_sse_frame_end(byte_buf) {
        let frame_str = std::str::from_utf8(&byte_buf[..frame_end])
            .map_err(|_| DaemonClientError::new(DaemonErrorCode::MalformedResponse))?;
        let parsed = if frame_str.contains('\r') {
            let normalized = frame_str.replace("\r\n", "\n").replace('\r', "\n");
            parse_sse_block(&normalized)
        } else {
            parse_sse_block(frame_str)
        };
        byte_buf.drain(..frame_end + delim_len);
        if let Some(frame) = parsed {
            if let Some(id) = frame.id.as_ref().filter(|s| !s.is_empty()) {
                *latest_id = Some(id.clone());
            }
            frames.push(frame);
            if frames.len() >= max_events {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Parse complete SSE frames (`\n\n` delimited) from a buffer, returning `(frames, remaining_tail)`.
pub fn parse_sse_frames(raw: &str) -> (Vec<SseFrame>, String) {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut frames = Vec::new();
    let mut rest = normalized.as_str();
    while let Some(pos) = rest.find("\n\n") {
        let block = &rest[..pos];
        rest = &rest[pos + 2..];
        if let Some(frame) = parse_sse_block(block) {
            frames.push(frame);
        }
    }
    (frames, rest.to_owned())
}
