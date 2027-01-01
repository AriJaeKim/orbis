//! Replies to terminal capability queries in headless PTY output.
//!
//! Clean-room implementation inspired by `NousResearch/hermes-agent` (MIT),
//! `terminal_backends/pty_query_responder.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

/// Maximum bytes buffered after the CSI or OSC introducer.
pub const MAX_PENDING_ESCAPE_BYTES: usize = 32;
const ESC: u8 = b'\x1b';
const BEL: u8 = b'\x07';
const CAN: u8 = b'\x18';
const SUB: u8 = b'\x1a';
const STRING_TERMINATOR: &[u8] = b"\x1b\\";
const BELL_TERMINATOR: &[u8] = b"\x07";
const CURSOR_POSITION_REPLY: &[u8] = b"\x1b[1;1R";
const DEVICE_STATUS_REPLY: &[u8] = b"\x1b[0n";
const PRIMARY_ATTRIBUTES_REPLY: &[u8] = b"\x1b[?1;2c";
const SECONDARY_ATTRIBUTES_REPLY: &[u8] = b"\x1b[>0;0;0c";
const FOREGROUND_REPLY: &[u8] = b"\x1b]10;rgb:e0e0/e0e0/e0e0";
const BACKGROUND_REPLY: &[u8] = b"\x1b]11;rgb:1010/1010/1010";

#[derive(Clone, Copy, Default)]
enum State {
    #[default]
    Ground,
    Escape,
    Csi,
    ControlString {
        osc: bool,
        after_escape: bool,
    },
}

/// Keep one responder per PTY and feed it chunks in order. Send returned bytes
/// to the PTY input and continue forwarding the original output as usual.
pub struct PtyQueryResponder {
    state: State,
    pending: [u8; MAX_PENDING_ESCAPE_BYTES],
    pending_bytes: usize,
    discarded: bool,
    /// Raw bytes of an unfinished sequence that [`Self::strip`] may still have to drop.
    held: Vec<u8>,
}

impl Default for PtyQueryResponder {
    fn default() -> Self {
        Self {
            state: State::Ground,
            pending: [0; MAX_PENDING_ESCAPE_BYTES],
            pending_bytes: 0,
            discarded: false,
            held: Vec::new(),
        }
    }
}

impl PtyQueryResponder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns every reply in stream order. A chunk with no reply makes no heap
    /// allocation, including when a query is waiting for a later chunk.
    pub fn scan(&mut self, mut chunk: &[u8]) -> Vec<u8> {
        let mut replies = Vec::new();
        if matches!(self.state, State::Ground) {
            let Some(first) = chunk.iter().position(|byte| *byte == ESC) else {
                return replies;
            };
            chunk = &chunk[first..];
        }
        for &byte in chunk {
            self.step(byte, &mut replies);
        }
        replies
    }

    /// Like [`Self::scan`], but also copies `chunk` to `output` without the queries it answers.
    /// Every other byte is kept in order. The start of a possible query is held back until a
    /// later chunk settles it, so call [`Self::finish`] at the end of the stream. Use either
    /// this or `scan` on one responder, not both.
    pub fn strip(&mut self, mut chunk: &[u8], output: &mut Vec<u8>) -> Vec<u8> {
        let mut replies = Vec::new();
        while !chunk.is_empty() {
            if matches!(self.state, State::Ground) {
                let plain = chunk.iter().position(|byte| *byte == ESC).unwrap_or(chunk.len());
                output.extend_from_slice(&chunk[..plain]);
                chunk = &chunk[plain..];
            }
            let Some((&byte, rest)) = chunk.split_first() else {
                break;
            };
            chunk = rest;
            if byte == ESC && !matches!(self.state, State::ControlString { .. }) {
                // A new sequence abandons the unfinished one.
                output.append(&mut self.held);
            }
            self.held.push(byte);
            let answered = replies.len();
            self.step(byte, &mut replies);
            if replies.len() > answered {
                self.held.clear();
            } else if !self.may_become_query() {
                output.append(&mut self.held);
            }
        }
        replies
    }

    /// Releases an unfinished sequence held by [`Self::strip`] when the stream ends.
    pub fn finish(&mut self, output: &mut Vec<u8>) {
        output.append(&mut self.held);
        self.state = State::Ground;
    }

    fn may_become_query(&self) -> bool {
        match self.state {
            State::Ground => false,
            State::Escape => true,
            State::Csi => !self.discarded,
            State::ControlString { osc, .. } => osc && !self.discarded,
        }
    }

    fn step(&mut self, byte: u8, replies: &mut Vec<u8>) {
        match self.state {
            State::Ground if byte == ESC => self.state = State::Escape,
            State::Ground => {}
            State::Escape => {
                self.pending_bytes = 0;
                self.discarded = false;
                self.state = match byte {
                    b'[' => State::Csi,
                    b']' => State::ControlString {
                        osc: true,
                        after_escape: false,
                    },
                    // DCS, SOS, PM and APC can contain arbitrary query-looking bytes.
                    b'P' | b'X' | b'^' | b'_' => State::ControlString {
                        osc: false,
                        after_escape: false,
                    },
                    ESC => State::Escape,
                    _ => State::Ground,
                };
            }
            State::Csi => match byte {
                ESC => self.state = State::Escape,
                b'@'..=b'~' => {
                    self.push(byte);
                    if let Some(reply) = self.csi_reply() {
                        replies.extend_from_slice(reply);
                    }
                    self.state = State::Ground;
                }
                b' '..=b'?' => self.push(byte),
                _ => self.state = State::Ground,
            },
            State::ControlString { osc, after_escape } => match byte {
                CAN | SUB => self.state = State::Ground,
                b'\\' if after_escape => {
                    self.finish_string(osc, STRING_TERMINATOR, replies);
                }
                BEL if osc => {
                    self.discarded |= after_escape;
                    self.finish_string(osc, BELL_TERMINATOR, replies);
                }
                ESC => {
                    self.discarded |= after_escape;
                    self.state = State::ControlString {
                        osc,
                        after_escape: true,
                    };
                }
                _ => {
                    self.discarded |= after_escape;
                    if osc {
                        self.push(byte);
                    }
                    self.state = State::ControlString {
                        osc,
                        after_escape: false,
                    };
                }
            },
        }
    }

    fn push(&mut self, byte: u8) {
        if self.discarded {
            return;
        }
        if let Some(slot) = self.pending.get_mut(self.pending_bytes) {
            *slot = byte;
            self.pending_bytes += 1;
        } else {
            // Keep scanning to the sequence boundary without growing the buffer.
            self.discarded = true;
        }
    }

    fn csi_reply(&self) -> Option<&'static [u8]> {
        if self.discarded {
            return None;
        }
        match &self.pending[..self.pending_bytes] {
            b"6n" => Some(CURSOR_POSITION_REPLY),
            b"5n" => Some(DEVICE_STATUS_REPLY),
            b"c" | b"0c" => Some(PRIMARY_ATTRIBUTES_REPLY),
            b">c" | b">0c" => Some(SECONDARY_ATTRIBUTES_REPLY),
            _ => None,
        }
    }

    fn finish_string(&mut self, osc: bool, terminator: &[u8], replies: &mut Vec<u8>) {
        self.state = State::Ground;
        if !osc || self.discarded {
            return;
        }
        let reply = match &self.pending[..self.pending_bytes] {
            b"10;?" => FOREGROUND_REPLY,
            b"11;?" => BACKGROUND_REPLY,
            _ => return,
        };
        replies.extend_from_slice(reply);
        replies.extend_from_slice(terminator);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUERIES: &[(&[u8], &[u8])] = &[
        (b"\x1b[6n", b"\x1b[1;1R"),
        (b"\x1b[5n", b"\x1b[0n"),
        (b"\x1b[c", b"\x1b[?1;2c"),
        (b"\x1b[0c", b"\x1b[?1;2c"),
        (b"\x1b[>c", b"\x1b[>0;0;0c"),
        (b"\x1b[>0c", b"\x1b[>0;0;0c"),
        (b"\x1b]10;?\x07", b"\x1b]10;rgb:e0e0/e0e0/e0e0\x07"),
        (b"\x1b]10;?\x1b\\", b"\x1b]10;rgb:e0e0/e0e0/e0e0\x1b\\"),
        (b"\x1b]11;?\x07", b"\x1b]11;rgb:1010/1010/1010\x07"),
        (b"\x1b]11;?\x1b\\", b"\x1b]11;rgb:1010/1010/1010\x1b\\"),
    ];

    #[test]
    fn responds_to_each_query() {
        let mut responder = PtyQueryResponder::new();
        for &(query, reply) in QUERIES {
            assert_eq!(responder.scan(query), reply);
        }
    }

    #[test]
    fn recognizes_queries_at_every_chunk_boundary() {
        const SINGLE_BYTE_CHUNK_BYTES: usize = 1;
        for &(query, reply) in QUERIES {
            for split in 0..query.len() {
                let mut responder = PtyQueryResponder::new();
                let (first, rest) = query.split_at(split);
                assert_eq!(responder.scan(first).capacity(), 0);
                assert_eq!(responder.scan(b"").capacity(), 0);
                assert_eq!(responder.scan(rest), reply);
            }
            let mut responder = PtyQueryResponder::new();
            let actual: Vec<u8> = query
                .chunks(SINGLE_BYTE_CHUNK_BYTES)
                .flat_map(|byte| responder.scan(byte))
                .collect();
            assert_eq!(actual, reply);
        }
    }

    #[test]
    fn preserves_reply_order_across_plain_text_and_rendering_sequences() {
        let mut responder = PtyQueryResponder::new();
        assert_eq!(responder.scan(b"plain \xe2\x98\x83 text").capacity(), 0);
        assert_eq!(
            responder.scan(b"start\x1b[31m\x1b[c red\x1b[0m\x1b[5n done\x1b[6"),
            b"\x1b[?1;2c\x1b[0n"
        );
        assert_eq!(responder.scan(b"n trailing"), CURSOR_POSITION_REPLY);
    }

    #[test]
    fn ignores_malformed_sequences_and_resumes_after_cancellation() {
        let mut responder = PtyQueryResponder::new();
        for bytes in [
            b"\x1b[?6n".as_slice(),
            b"\x1b[6\x18n",
            b"\x1b]10;?\x1bX\x07",
            b"\x1b]11;?\x1an",
            b"\x1b]12;?\x07",
            b"\x1b[1;1R",
        ] {
            assert_eq!(responder.scan(bytes).capacity(), 0);
        }
        assert_eq!(responder.scan(b"\x1b[12;\x1b[6n"), CURSOR_POSITION_REPLY);
    }

    #[test]
    fn overlong_sequences_hold_at_most_the_buffer_and_recover_at_the_boundary() {
        let mut responder = PtyQueryResponder::new();
        for (start, end) in [(b"\x1b[", b'n'), (b"\x1b]", BEL)] {
            assert!(responder.scan(start).is_empty());
            let oversized = [b'0'; MAX_PENDING_ESCAPE_BYTES * 2];
            assert_eq!(responder.scan(&oversized).capacity(), 0);
            assert_eq!(responder.pending_bytes, MAX_PENDING_ESCAPE_BYTES);
            assert!(responder.discarded);
            assert!(responder.scan(&[end]).is_empty());
            assert_eq!(responder.scan(b"\x1b[5n"), DEVICE_STATUS_REPLY);
        }
    }

    #[test]
    fn strip_drops_only_answered_queries_at_every_chunk_boundary() {
        let long_title = [b"\x1b]0;".as_slice(), &[b't'; MAX_PENDING_ESCAPE_BYTES * 2], b"\x07"].concat();
        let kept: &[&[u8]] = &[
            b"plain \xe2\x98\x83 text\r\n",
            b"\x1b[31mred\x1b[0m",
            b"\x1b[?6n\x1b[1;1R\x1b[6\x18n",
            b"\x1b]0;title\x07\x1b]10;?\x1bX\x07\x1b]12;?\x1b\\",
            b"\x1bPpayload \x1b[6n\x1b\\",
            b"\x1b\x1b7\x1b[12;",
            &long_title,
        ];
        let (mut input, mut expected, mut answers) = (Vec::new(), Vec::new(), Vec::new());
        for (n, &(query, reply)) in QUERIES.iter().enumerate() {
            for part in [kept[n % kept.len()], query] {
                input.extend_from_slice(part);
            }
            expected.extend_from_slice(kept[n % kept.len()]);
            answers.extend_from_slice(reply);
        }
        // The stream ends inside a sequence that never became a query.
        input.extend_from_slice(b"end\x1b]11;");
        expected.extend_from_slice(b"end\x1b]11;");
        for size in 1..=input.len() {
            let mut responder = PtyQueryResponder::new();
            let (mut output, mut replies) = (Vec::new(), Vec::new());
            for chunk in input.chunks(size) {
                replies.extend(responder.strip(chunk, &mut output));
                assert!(responder.held.len() <= MAX_PENDING_ESCAPE_BYTES + 4);
            }
            responder.finish(&mut output);
            assert_eq!(output, expected, "chunks of {size}");
            assert_eq!(replies, answers, "chunks of {size}");
        }
    }

    #[test]
    fn does_not_reply_to_query_like_bytes_inside_control_strings() {
        let mut responder = PtyQueryResponder::new();
        for bytes in [
            b"\x1b]title \x1b[6n\x07".as_slice(),
            b"\x1bPpayload \x1b[6n\x1b\\",
        ] {
            assert_eq!(responder.scan(bytes).capacity(), 0);
        }
        assert_eq!(responder.scan(b"\x1b[6n"), CURSOR_POSITION_REPLY);
    }
}
