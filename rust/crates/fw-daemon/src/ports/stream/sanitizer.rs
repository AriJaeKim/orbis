pub(crate) fn is_valid_pem_key_label(label: &str) -> bool {
    label
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ')
}

pub(crate) fn last_pem_begin_end(text: &str) -> Option<usize> {
    const BEGIN: &str = "-----BEGIN ";
    const TAIL: &str = "PRIVATE KEY-----";
    let mut search_from = 0;
    let mut last_end = None;
    while let Some(rel) = text[search_from..].find(BEGIN) {
        let after_begin = search_from + rel + BEGIN.len();
        if let Some(tail_rel) = text[after_begin..].find(TAIL) {
            let label = &text[after_begin..after_begin + tail_rel];
            if is_valid_pem_key_label(label) {
                last_end = Some(after_begin + tail_rel + TAIL.len());
            }
        }
        search_from = after_begin;
    }
    last_end
}

pub(crate) fn has_pem_end_marker(text: &str) -> bool {
    const END: &str = "-----END ";
    const TAIL: &str = "PRIVATE KEY-----";
    let mut search_from = 0;
    while let Some(rel) = text[search_from..].find(END) {
        let after_end = search_from + rel + END.len();
        if let Some(tail_rel) = text[after_end..].find(TAIL) {
            let label = &text[after_end..after_end + tail_rel];
            if is_valid_pem_key_label(label) {
                return true;
            }
        }
        search_from = after_end;
    }
    false
}

// Registered values and emitted lines must reach exact matching in the same form.
fn clean_stream_text(text: &str) -> String {
    let mut clean = fw_core::output_compactor::strip_ansi(text);
    clean.retain(|ch| ch == '\n' || ch == '\t' || !ch.is_control());
    clean
}

#[derive(Default)]
pub(crate) struct LineSanitizer {
    pub(crate) line: Vec<u8>,
    ansi: AnsiFrame,
    private_key: bool,
    overflow: bool,
    pending: String,
    exact: fw_core::redact::ExactValueStreamScrubber,
}

impl LineSanitizer {
    pub(crate) fn with_exact_secrets(secrets: Vec<String>) -> Self {
        Self {
            exact: fw_core::redact::ExactValueStreamScrubber::new(
                secrets.iter().map(|secret| clean_stream_text(secret)),
            ),
            ..Self::default()
        }
    }

    pub(crate) fn is_exact_empty(&self) -> bool {
        self.exact.is_empty()
    }

    pub(crate) fn push_bytes(&mut self, bytes: &[u8], output: &mut String) {
        for &byte in bytes {
            self.line.push(byte);
            if self.ansi.ends_line(byte) {
                self.finish_line(output, false);
            }
        }
    }

    pub(crate) fn push_log_bytes(&mut self, bytes: &[u8], output: &mut String) {
        for &byte in bytes {
            if self.line.len() < MAX_LOG_BYTES {
                self.line.push(byte);
            } else {
                self.overflow = true;
            }
            if self.ansi.ends_line(byte) {
                self.finish_line(output, true);
            }
        }
    }

    pub(crate) fn finish_pending(&mut self, output: &mut String) {
        if !self.line.is_empty() || self.overflow {
            self.finish_line(output, false);
        }
        let tail = self.exact.finish();
        self.redact_lines(&tail, true, output);
    }

    fn omit_line(&mut self, output: &mut String) {
        self.line.clear();
        self.pending.clear();
        self.overflow = false;
        self.exact.discard_pending();
        // An omitted line could have started a multiline credential.
        self.private_key = true;
        output.push_str("<redacted>\n");
    }

    fn finish_line(&mut self, output: &mut String, bounded: bool) {
        if self.overflow {
            self.omit_line(output);
            return;
        }
        let decoded = String::from_utf8_lossy(&self.line);
        let mut clean = clean_stream_text(&decoded);
        self.line.clear();

        // Detect PEM framing before an exact match could hide a marker.
        if let Some(after_begin) = last_pem_begin_end(&clean) {
            self.private_key = !has_pem_end_marker(&clean[after_begin..]);
            clean.clear();
            clean.push_str(fw_core::secrets::REDACTED);
            clean.push('\n');
        } else if self.private_key {
            if has_pem_end_marker(&clean) {
                self.private_key = false;
            }
            return;
        }
        let scrubbed = self.exact.feed(&clean);
        self.redact_lines(&scrubbed, false, output);
        if bounded && self.pending.len() > MAX_LOG_BYTES {
            self.omit_line(output);
        }
    }

    // Exact matching can hold a newline or release several lines together. Reassemble
    // whole lines so field and CLI rules never operate on fragments of a credential.
    fn redact_lines(&mut self, text: &str, eof: bool, output: &mut String) {
        let prior_len = self.pending.len();
        self.pending.push_str(text);
        let end = if eof {
            self.pending.len()
        } else {
            text.rfind('\n').map_or(0, |at| prior_len + at + 1)
        };
        for line in self.pending[..end].split_inclusive('\n') {
            let body = line.strip_suffix('\n').unwrap_or(line);
            let redacted = redact_stream_line(body);
            output.push_str(&redacted);
            if line.ends_with('\n') && !redacted.ends_with('\n') {
                output.push('\n');
            }
        }
        self.pending.drain(..end);
    }
}

pub(crate) fn sanitize_stream_text_with_eof_and_secrets(
    text: &str,
    flush_partial_tail: bool,
    exact_secrets: &[String],
) -> String {
    let mut sanitizer = LineSanitizer::with_exact_secrets(exact_secrets.to_vec());
    let mut out = String::new();
    sanitizer.push_bytes(text.as_bytes(), &mut out);
    if flush_partial_tail {
        sanitizer.finish_pending(&mut out);
    }
    out
}

pub(crate) fn sanitize_stream_text_with_eof(text: &str, flush_partial_tail: bool) -> String {
    sanitize_stream_text_with_eof_and_secrets(text, flush_partial_tail, &[])
}

pub(crate) fn sanitize_stream_text(text: &str) -> String {
    sanitize_stream_text_with_eof(text, true)
}
