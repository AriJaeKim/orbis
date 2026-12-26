#[derive(serde::Serialize)]
pub(crate) struct LogText {
    pub text: String,
    pub truncated: bool,
}

/// A position in one redacted capture. The wire format is private to the daemon.
#[derive(Clone, Copy)]
pub struct LogCursor {
    generation: u128,
    offset: u64,
}

impl LogCursor {
    pub(crate) fn parse(value: &str) -> Result<Self, &'static str> {
        let hex = value.strip_prefix("v1_").ok_or("invalid_cursor")?;
        if hex.len() != 48 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid_cursor");
        }
        let (generation, offset) = hex.split_at(32);
        Ok(Self {
            generation: u128::from_str_radix(generation, 16).map_err(|_| "invalid_cursor")?,
            offset: u64::from_str_radix(offset, 16).map_err(|_| "invalid_cursor")?,
        })
    }

    fn encode(self) -> String {
        format!("v1_{:032x}{:016x}", self.generation, self.offset)
    }
}

pub struct DelegateLogPage {
    pub(crate) logs: Option<LogText>,
    pub(crate) next_cursor: Option<String>,
    pub(crate) gap: bool,
    pub(crate) gap_reason: Option<&'static str>,
}

pub(crate) struct DelegateLogTail {
    text: String,
    generation: u128,
    retained_from: u64,
}

impl DelegateLogPage {
    pub(crate) fn into_tail(self) -> Option<(String, bool)> {
        self.logs.map(|logs| (logs.text, logs.truncated))
    }
}

impl DelegateLogTail {
    pub(crate) const MAX_BYTES: usize = crate::ports::stream::MAX_LOG_BYTES;

    pub(crate) fn new(generation: u128) -> Self {
        Self {
            text: String::new(),
            generation,
            retained_from: 0,
        }
    }

    fn tail_start(&self, max_bytes: usize) -> usize {
        let mut start = self.text.len().saturating_sub(max_bytes);
        while !self.text.is_char_boundary(start) {
            start += 1;
        }
        start
    }

    pub(crate) fn append_redacted(&mut self, text: &str) {
        self.text.push_str(text);
        let start = self.tail_start(Self::MAX_BYTES);
        self.text.drain(..start);
        self.retained_from += start as u64;
    }

    pub(crate) fn page(
        &self,
        cursor: Option<LogCursor>,
        max_bytes: usize,
    ) -> Result<DelegateLogPage, &'static str> {
        let mut end = self.text.len();
        let mut gap_reason = None;
        let start = match cursor {
            Some(cursor) if cursor.generation != self.generation => {
                gap_reason = Some("capture_replaced");
                self.tail_start(max_bytes)
            }
            Some(cursor) if cursor.offset < self.retained_from => {
                gap_reason = Some("retention_overflow");
                self.tail_start(max_bytes)
            }
            Some(cursor) => {
                let start = usize::try_from(cursor.offset - self.retained_from)
                    .map_err(|_| "invalid_cursor")?;
                let remaining = self.text.get(start..).ok_or("invalid_cursor")?;
                let chunk = crate::subprocess_runner::truncate_utf8_str(remaining, max_bytes);
                if chunk.is_empty() && !remaining.is_empty() {
                    return Err("invalid_max_bytes");
                }
                end = start + chunk.len();
                start
            }
            None => self.tail_start(max_bytes),
        };
        Ok(DelegateLogPage {
            logs: Some(LogText {
                text: self.text[start..end].to_owned(),
                truncated: self.retained_from != 0
                    || (cursor.is_none() && start != 0)
                    || gap_reason.is_some()
                    || end != self.text.len(),
            }),
            next_cursor: Some(
                LogCursor {
                    generation: self.generation,
                    offset: self.retained_from + end as u64,
                }
                .encode(),
            ),
            gap: gap_reason.is_some(),
            gap_reason,
        })
    }
}

#[cfg(test)]
mod log_cursor_tests {
    use super::*;

    fn cursor(page: &DelegateLogPage) -> LogCursor {
        LogCursor::parse(page.next_cursor.as_deref().unwrap()).unwrap()
    }

    #[test]
    fn initial_tail_and_ten_polls_return_exactly_74_kib() {
        let mut tail = DelegateLogTail::new(1);
        let initial = "a".repeat(64 * 1024);
        tail.append_redacted(&initial);
        let mut page = tail.page(None, DelegateLogTail::MAX_BYTES).unwrap();
        let mut returned = page.logs.as_ref().unwrap().text.clone();
        let mut expected = initial;
        for byte in b'b'..=b'k' {
            let chunk = char::from(byte).to_string().repeat(1024);
            tail.append_redacted(&chunk);
            page = tail
                .page(Some(cursor(&page)), DelegateLogTail::MAX_BYTES)
                .unwrap();
            assert!(!page.gap);
            assert_eq!(page.logs.as_ref().unwrap().text, chunk);
            returned.push_str(&page.logs.as_ref().unwrap().text);
            expected.push_str(&chunk);
        }
        assert_eq!(returned.len(), 74 * 1024);
        assert_eq!(returned, expected);
        let empty = tail
            .page(Some(cursor(&page)), DelegateLogTail::MAX_BYTES)
            .unwrap();
        assert_eq!(empty.logs.unwrap().text, "");
        assert_eq!(empty.next_cursor, page.next_cursor);
    }

    #[test]
    fn pages_and_retention_preserve_utf8_boundaries() {
        let mut tail = DelegateLogTail::new(1);
        let initial = tail.page(None, 5).unwrap();
        tail.append_redacted("café日本語");
        let first = tail.page(Some(cursor(&initial)), 4).unwrap();
        assert_eq!(first.logs.as_ref().unwrap().text, "caf");
        let second = tail.page(Some(cursor(&first)), 5).unwrap();
        assert_eq!(second.logs.as_ref().unwrap().text, "é日");
        let third = tail.page(Some(cursor(&second)), 6).unwrap();
        assert_eq!(third.logs.unwrap().text, "本語");
        assert!(
            tail.page(
                Some(LogCursor {
                    generation: 1,
                    offset: 4
                }),
                10
            )
            .is_err()
        );
        assert!(
            tail.page(
                Some(LogCursor {
                    generation: 1,
                    offset: 15
                }),
                10
            )
            .is_err()
        );

        let retained = "x".repeat(DelegateLogTail::MAX_BYTES - 2);
        tail.append_redacted(&retained);
        let gap = tail
            .page(Some(cursor(&initial)), DelegateLogTail::MAX_BYTES)
            .unwrap();
        assert!(gap.gap);
        assert_eq!(gap.gap_reason, Some("retention_overflow"));
        assert!(gap.logs.as_ref().unwrap().text == retained);
        assert!(
            tail.page(Some(cursor(&gap)), 5)
                .unwrap()
                .logs
                .unwrap()
                .text
                .is_empty()
        );
    }

    #[test]
    fn replaced_capture_returns_current_bounded_tail_and_resumes() {
        let mut old = DelegateLogTail::new(1);
        old.append_redacted("old log");
        let old = old.page(None, 64).unwrap();

        let mut replacement = DelegateLogTail::new(2);
        replacement.append_redacted("new log");
        let gap = replacement.page(Some(cursor(&old)), 3).unwrap();
        assert!(gap.gap);
        assert_eq!(gap.gap_reason, Some("capture_replaced"));
        assert_eq!(gap.logs.as_ref().unwrap().text, "log");
        replacement.append_redacted(" continued");
        let next = replacement.page(Some(cursor(&gap)), 64).unwrap();
        assert!(!next.gap);
        assert_eq!(next.logs.unwrap().text, " continued");
    }
}
