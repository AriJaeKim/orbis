#![forbid(unsafe_code)]

use super::{
    model::{MAX_THREAD_FILE_BYTES, StoreError, TAIL_SEEK_CHUNK_BYTES, ThreadMessage, ThreadRecord, ThreadTailPage},
    store::ThreadStore,
    validation::{parse_strict_record, validate_id},
};
use chrono::DateTime;
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
};

const MIN_TAIL_PAGE_MAX_BYTES: usize = 1;
const NEWLINE_BYTE_LEN: usize = 1;

enum TailScanOutcome {
    Page {
        has_more: bool,
        page_bytes: usize,
        bytes_scanned: u64,
    },
    NeedsFullRecovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TailLineControl {
    Continue,
    NeedsFullRecovery,
}

struct ReverseTailScanState<'a> {
    max_bytes: usize,
    max_rows: usize,
    before_id: Option<&'a str>,
    cursor_found: bool,
    collected: Vec<ThreadMessage>,
    page_bytes: usize,
    has_more: bool,
    stop_early: bool,
    seen_ids: HashSet<String>,
    total_valid_lines_seen: usize,
    newest_is_user: bool,
    oversized: bool,
    newest_created_at: Option<String>,
}

impl<'a> ReverseTailScanState<'a> {
    fn new(max_bytes: usize, max_rows: usize, before_id: Option<&'a str>) -> Self {
        Self {
            max_bytes,
            max_rows,
            before_id,
            cursor_found: before_id.is_none(),
            collected: Vec::new(),
            page_bytes: 0,
            has_more: false,
            stop_early: false,
            seen_ids: HashSet::new(),
            total_valid_lines_seen: 0,
            newest_is_user: false,
            oversized: false,
            newest_created_at: None,
        }
    }

    fn ingest_line(&mut self, raw_line: &[u8]) -> Result<TailLineControl, StoreError> {
        if raw_line.len() + NEWLINE_BYTE_LEN > MAX_THREAD_FILE_BYTES {
            return Err(StoreError::Corrupt(
                "message log line exceeds storage limit".into(),
            ));
        }
        let parsed =
            parse_strict_record::<ThreadMessage>(raw_line, MAX_THREAD_FILE_BYTES).and_then(
                |message| {
                    ThreadStore::validate_stored_message(&message)?;
                    Ok(message)
                },
            );
        let message = match parsed {
            Ok(message) => message,
            Err(err) => {
                if self.total_valid_lines_seen == 0 {
                    return Ok(TailLineControl::NeedsFullRecovery);
                }
                return Err(err);
            }
        };
        // Inspect the lookahead row even on a one-row page. A clear may have
        // appended both the snapshot and a user turn before publishing its audit.
        if message.is_handoff_snapshot()
            && (self.total_valid_lines_seen == 0
                || (self.total_valid_lines_seen == 1 && self.newest_is_user))
        {
            return Ok(TailLineControl::NeedsFullRecovery);
        }
        if self.oversized {
            self.stop_early = true;
            return Ok(TailLineControl::Continue);
        }
        if self.total_valid_lines_seen == 0 {
            self.newest_is_user = message.role == "user";
        }

        if !self.seen_ids.insert(message.id.clone()) {
            return Err(StoreError::Corrupt("duplicate message id in log".into()));
        }
        self.total_valid_lines_seen += 1;
        if self.newest_created_at.is_none() {
            self.newest_created_at = Some(message.created_at.clone());
        }

        if !self.cursor_found {
            if Some(message.id.as_str()) == self.before_id {
                self.cursor_found = true;
            }
            return Ok(TailLineControl::Continue);
        }

        let msg_bytes = serde_json::to_vec(&message)
            .map_err(io::Error::other)?
            .len();
        if self.collected.len() >= self.max_rows || self.page_bytes.saturating_add(msg_bytes) > self.max_bytes {
            if self.collected.is_empty() {
                // A too-large orphan user must not hide an otherwise valid page.
                self.oversized = true;
                self.stop_early = !(self.total_valid_lines_seen == 1 && self.newest_is_user);
                return Ok(TailLineControl::Continue);
            }
            self.has_more = true;
            self.stop_early = true;
            return Ok(TailLineControl::Continue);
        }

        self.page_bytes += msg_bytes;
        self.collected.push(message);
        Ok(TailLineControl::Continue)
    }
}

impl ThreadStore {
    /// Fetch a bounded page of messages from the tail of a thread by seeking backward from EOF
    /// in [`TAIL_SEEK_CHUNK_BYTES`] chunks instead of parsing the entire JSONL log (`#48522`, `#48472`, `#48483`).
    ///
    /// When `before_id` is `None`, reads the newest page fitting within `max_bytes`.
    /// When `before_id` is `Some(cursor_id)`, returns the newest page of messages strictly older
    /// than `cursor_id`, failing with [`StoreError::NotFound`] if `cursor_id` is not present.
    pub fn get_thread_tail_page(
        &self,
        id: &str,
        max_bytes: usize,
        before_id: Option<&str>,
    ) -> Result<ThreadTailPage, StoreError> {
        self.get_thread_tail_limited(id, max_bytes, usize::MAX, before_id)
    }

    pub(crate) fn get_thread_tail_limited(
        &self,
        id: &str,
        max_bytes: usize,
        max_rows: usize,
        before_id: Option<&str>,
    ) -> Result<ThreadTailPage, StoreError> {
        let mut page = self.read_tail_page(id, max_bytes, max_rows, before_id)?;
        super::project_assignment::NativeLeads::default().apply(self, &mut page.thread)?;
        Ok(page)
    }

    /// Resolve the clear boundary before trimming when it predates this page.
    pub(crate) fn peer_history(&self, id: &str, max_bytes: usize, max_rows: usize)
        -> Result<ThreadTailPage, StoreError>
    {
        let mut page = self.read_tail_page(id, max_bytes, max_rows, None)?;
        if !page.thread.clear_events.is_empty() {
            if page.has_more && !page.thread.post_clear_messages().1 {
                let mut full = self.get_thread(id)?;
                full.messages = full.post_clear_messages().0.to_vec();
                return Self::slice_messages_tail_page(full, max_bytes, max_rows, None, 0);
            }
            page.thread.messages = page.thread.post_clear_messages().0.to_vec();
        }
        Ok(page)
    }

    fn read_tail_page(
        &self,
        id: &str,
        max_bytes: usize,
        max_rows: usize,
        before_id: Option<&str>,
    ) -> Result<ThreadTailPage, StoreError> {
        if max_bytes < MIN_TAIL_PAGE_MAX_BYTES {
            return Err(StoreError::InvalidInput(
                "max_bytes must be at least 1".into(),
            ));
        }
        if let Some(cursor_id) = before_id {
            validate_id(cursor_id)?;
        }
        let path = self.thread_path(id)?;
        let _guard = self.thread_lock()?;

        // Resolve interrupted writes before exposing any portion of the log.
        if crate::storage::regular_exists_no_follow(&self.pending_clear_events_path(id)?)?
            || crate::storage::regular_exists_no_follow(&self.projection_pending_path(id))?
        {
            let (thread, _) = self.load_thread_state(id, &path)?;
            let log_len = fs::metadata(self.messages_path(id))
                .map(|m| m.len())
                .unwrap_or(0);
            return Self::slice_messages_tail_page(thread, max_bytes, max_rows, before_id, log_len);
        }

        let (mut thread, message_count) = self.read_thread_record(id, &path)?;
        let Some(committed_count) = message_count else {
            // Legacy inline thread format: messages already loaded from metadata JSON.
            thread.clear_events = self.read_clear_events(id)?;
            return Self::slice_messages_tail_page(thread, max_bytes, max_rows, before_id, 0);
        };

        let (mut log, _) =
            self.open_message_log(&self.messages_path(id), OpenOptions::new().read(true))?;
        match self.read_message_log_tail_page(
            &mut log,
            &mut thread,
            committed_count,
            max_bytes,
            max_rows,
            before_id,
        )? {
            TailScanOutcome::Page {
                has_more,
                page_bytes,
                bytes_scanned,
            } => {
                thread.clear_events = self.read_clear_events(id)?;
                let oldest_message_id = thread.messages.first().map(|m| m.id.clone());
                Ok(ThreadTailPage {
                    thread,
                    has_more,
                    oldest_message_id,
                    page_bytes,
                    bytes_scanned,
                })
            }
            TailScanOutcome::NeedsFullRecovery => {
                let (full_thread, _) = self.load_thread_state(id, &path)?;
                let log_len = log.metadata().map(|m| m.len()).unwrap_or(0);
                Self::slice_messages_tail_page(full_thread, max_bytes, max_rows, before_id, log_len)
            }
        }
    }

    fn slice_messages_tail_page(
        mut thread: ThreadRecord,
        max_bytes: usize,
        max_rows: usize,
        before_id: Option<&str>,
        bytes_scanned: u64,
    ) -> Result<ThreadTailPage, StoreError> {
        let end = match before_id {
            Some(target_id) => thread
                .messages
                .iter()
                .position(|message| message.id == target_id)
                .ok_or_else(|| StoreError::NotFound(format!("message {target_id}")))?,
            None => thread.messages.len(),
        };
        let mut start = end;
        let mut page_bytes = 0usize;
        while start > 0 && end - start < max_rows {
            let message = &thread.messages[start - 1];
            let msg_bytes = serde_json::to_vec(message)
                .map_err(io::Error::other)?
                .len();
            if page_bytes.saturating_add(msg_bytes) > max_bytes {
                break;
            }
            page_bytes += msg_bytes;
            start -= 1;
        }
        if start == end && end > 0 {
            return Err(StoreError::InvalidInput(
                "thread message exceeds max_bytes page limit".into(),
            ));
        }
        let has_more = start > 0;
        thread.messages = thread.messages[start..end].to_vec();
        let oldest_message_id = thread.messages.first().map(|m| m.id.clone());
        Ok(ThreadTailPage {
            thread,
            has_more,
            oldest_message_id,
            page_bytes,
            bytes_scanned,
        })
    }

    fn read_message_log_tail_page(
        &self,
        file: &mut File,
        thread: &mut ThreadRecord,
        committed_count: usize,
        max_bytes: usize,
        max_rows: usize,
        before_id: Option<&str>,
    ) -> Result<TailScanOutcome, StoreError> {
        let file_len = file.metadata()?.len();
        if file_len > self.max_thread_log_bytes {
            return Err(StoreError::Corrupt(
                "message log exceeds storage limit".into(),
            ));
        }
        if file_len == 0 {
            if committed_count > 0 {
                return Err(StoreError::Corrupt(
                    "message log is missing committed entries".into(),
                ));
            }
            if let Some(target_id) = before_id {
                return Err(StoreError::NotFound(format!("message {target_id}")));
            }
            return Ok(TailScanOutcome::Page {
                has_more: false,
                page_bytes: 0,
                bytes_scanned: 0,
            });
        }

        let mut scan = ReverseTailScanState::new(max_bytes, max_rows, before_id);
        let mut pos = file_len;
        let mut bytes_scanned = 0u64;
        let mut seen_trailing_newline = false;
        let mut discarded_trailing_bytes = 0usize;
        let mut pending_line_before_newline = false;
        let mut carry_chunks: Vec<Vec<u8>> = Vec::new();
        let mut carry_len = 0usize;
        let mut chunk_buf = vec![0u8; TAIL_SEEK_CHUNK_BYTES];

        while pos > 0 && !scan.stop_early {
            let chunk_len = pos.min(TAIL_SEEK_CHUNK_BYTES as u64) as usize;
            let chunk_start = pos - chunk_len as u64;
            file.seek(SeekFrom::Start(chunk_start))?;
            file.read_exact(&mut chunk_buf[..chunk_len])?;
            bytes_scanned += chunk_len as u64;
            pos = chunk_start;

            let chunk = &chunk_buf[..chunk_len];
            let mut end = chunk_len;

            for idx in (0..chunk_len).rev() {
                if chunk[idx] != b'\n' {
                    continue;
                }
                let segment = &chunk[idx + 1..end];
                if !seen_trailing_newline {
                    discarded_trailing_bytes =
                        discarded_trailing_bytes.saturating_add(segment.len());
                    if discarded_trailing_bytes > MAX_THREAD_FILE_BYTES {
                        return Err(StoreError::Corrupt(
                            "message log line exceeds storage limit".into(),
                        ));
                    }
                    seen_trailing_newline = true;
                    pending_line_before_newline = true;
                    end = idx;
                    continue;
                }

                let line_len = segment.len().saturating_add(carry_len);
                if line_len + NEWLINE_BYTE_LEN > MAX_THREAD_FILE_BYTES {
                    return Err(StoreError::Corrupt(
                        "message log line exceeds storage limit".into(),
                    ));
                }
                let assembled: Vec<u8>;
                let raw_line: &[u8] = if carry_chunks.is_empty() {
                    segment
                } else {
                    let mut buf = Vec::with_capacity(line_len);
                    buf.extend_from_slice(segment);
                    for part in carry_chunks.iter().rev() {
                        buf.extend_from_slice(part);
                    }
                    carry_chunks.clear();
                    carry_len = 0;
                    assembled = buf;
                    &assembled
                };
                pending_line_before_newline = true;
                end = idx;

                if scan.ingest_line(raw_line)? == TailLineControl::NeedsFullRecovery {
                    return Ok(TailScanOutcome::NeedsFullRecovery);
                }
                if scan.stop_early {
                    break;
                }
            }

            if scan.stop_early {
                break;
            }

            let prefix = &chunk[..end];
            if !seen_trailing_newline {
                discarded_trailing_bytes = discarded_trailing_bytes.saturating_add(prefix.len());
                if discarded_trailing_bytes > MAX_THREAD_FILE_BYTES {
                    return Err(StoreError::Corrupt(
                        "message log line exceeds storage limit".into(),
                    ));
                }
            } else if !prefix.is_empty() {
                carry_len = carry_len.saturating_add(prefix.len());
                if carry_len + NEWLINE_BYTE_LEN > MAX_THREAD_FILE_BYTES {
                    return Err(StoreError::Corrupt(
                        "message log line exceeds storage limit".into(),
                    ));
                }
                carry_chunks.push(prefix.to_vec());
            }
        }

        if !scan.stop_early && pending_line_before_newline {
            let mut first_line = Vec::with_capacity(carry_len);
            for part in carry_chunks.iter().rev() {
                first_line.extend_from_slice(part);
            }
            if scan.ingest_line(&first_line)? == TailLineControl::NeedsFullRecovery {
                return Ok(TailScanOutcome::NeedsFullRecovery);
            }
        }

        if scan.oversized {
            return Err(StoreError::InvalidInput(
                "thread message exceeds max_bytes page limit".into(),
            ));
        }
        if !scan.stop_early {
            if scan.total_valid_lines_seen < committed_count {
                return Err(StoreError::Corrupt(
                    "message log is missing committed entries".into(),
                ));
            }
            if !scan.cursor_found
                && let Some(target_id) = before_id
            {
                return Err(StoreError::NotFound(format!("message {target_id}")));
            }
        }

        scan.collected.reverse();
        thread.messages = scan.collected;
        if let Some(newest_ts) = scan.newest_created_at
            && let (Ok(newest_dt), Ok(meta_dt)) = (
                DateTime::parse_from_rfc3339(&newest_ts),
                DateTime::parse_from_rfc3339(&thread.updated_at),
            )
            && newest_dt > meta_dt
        {
            thread.updated_at = newest_ts;
        }

        Ok(TailScanOutcome::Page {
            has_more: scan.has_more,
            page_bytes: scan.page_bytes,
            bytes_scanned,
        })
    }
}
