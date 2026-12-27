//! Persistent Queue & Bookmarks store behind `GET`/`PUT /v1/backlog/bookmarks`.
//!
//! The schema mirrors `BookmarkItemView` in `desktop/src/queueBookmarksModel.ts`.
//! `PUT` replaces the whole ordered list, so add, reorder, edit, delete and reset
//! are each one validated snapshot write through the shared atomic store helper.
#![forbid(unsafe_code)]

use crate::storage;
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Response, SCHEMA_VERSION, error, json_response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;
use std::{collections::HashSet, io::Write, path::Path, path::PathBuf, sync::Mutex};

pub const BOOKMARKS_FILE_NAME: &str = "backlog_bookmarks.json";
pub const BOOKMARKS_LOCK_FILE_NAME: &str = "backlog_bookmarks.json.lock";
pub const MAX_BOOKMARKS: usize = 500;
pub const MAX_ID_LEN: usize = 128;
pub const MAX_TITLE_LEN: usize = 320;
pub const MAX_URL_LEN: usize = 2048;
pub const MAX_TRACK_LEN: usize = 64;
pub const MAX_SUMMARY_LEN: usize = 2000;
pub const MAX_TAGS: usize = 16;
pub const MAX_TAG_LEN: usize = 48;
pub const MAX_BODY_BYTES: usize = 1 << 20;
const MAX_STORE_BYTES: usize = 2 << 20;
const MAX_JSON_DEPTH: usize = 8;
const STORE_VERSION: u32 = 1;
const LOCK_WAIT_MS: u64 = 2_000;
const LOCK_POLL_MS: u64 = 10;
const ALLOWED_URL_SCHEMES: [&str; 2] = ["https://", "http://"];
const ID_PUNCTUATION: [u8; 4] = *b"-_.:";
const MULTILINE_CONTROLS: [char; 2] = ['\n', '\t'];

/// Orders writers inside this process; the sidecar lock orders processes.
static WRITE: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Build,
    Bookmark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Bookmark {
    pub id: String,
    pub title: String,
    pub url: String,
    pub track: String,
    pub verdict: Verdict,
    #[serde(default)]
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_at_epoch_s: Option<u64>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutBody {
    bookmarks: Vec<Bookmark>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoreFile {
    version: u32,
    bookmarks: Vec<Bookmark>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookmarkError {
    Invalid(&'static str),
    TooLarge,
    Corrupt,
    Busy,
    Unavailable,
}

impl BookmarkError {
    pub fn response(self) -> Response {
        match self {
            Self::Invalid(code) => error(400, code),
            Self::TooLarge => error(413, "payload_too_large"),
            Self::Corrupt => error(500, "bookmarks_store_corrupt"),
            Self::Busy => error(503, "bookmarks_store_busy"),
            Self::Unavailable => error(500, "bookmarks_store_unavailable"),
        }
    }
}

fn limits(max_bytes: usize) -> Limits {
    let max_depth = MAX_JSON_DEPTH;
    Limits {
        max_bytes,
        max_depth,
    }
}

/// Required fields are single-line and non-blank; optional free text (the
/// summary) may also hold newlines and tabs.
fn check(value: &str, max: usize, required: bool, code: &'static str) -> Result<(), BookmarkError> {
    let bad_char = |c: char| c.is_control() && (required || !MULTILINE_CONTROLS.contains(&c));
    let blank = required && value.trim().is_empty();
    if blank || value.len() > max || value.chars().any(bad_char) {
        return Err(BookmarkError::Invalid(code));
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || ID_PUNCTUATION.contains(&b);
    !id.is_empty() && id.len() <= MAX_ID_LEN && id.bytes().all(allowed)
}

fn valid_url(url: &str) -> bool {
    if url.len() > MAX_URL_LEN || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some(rest) = ALLOWED_URL_SCHEMES.iter().find_map(|scheme| {
        url.get(..scheme.len())
            .filter(|p| p.eq_ignore_ascii_case(scheme))
            .map(|_| &url[scheme.len()..])
    }) else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let (host, port, is_ipv6) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return false;
        };
        if ipv6.is_empty()
            || !ipv6
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        {
            return false;
        }
        let port = match tail {
            "" => None,
            t => match t.strip_prefix(':') {
                Some(p) => Some(p),
                None => return false,
            },
        };
        (ipv6, port, true)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        (h, Some(p), false)
    } else {
        (authority, None, false)
    };
    if !is_ipv6
        && (host.is_empty()
            || host.starts_with('.')
            || host.ends_with('.')
            || host.contains("..")
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.'))
    {
        return false;
    }
    match port {
        None => true,
        Some(p) => {
            !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u16>().is_ok_and(|n| n > 0)
        }
    }
}

fn require_object_envelope(value: &serde_json::Value) -> bool {
    value.is_object()
        && value
            .get("bookmarks")
            .and_then(|v| v.as_array())
            .is_some_and(|items| items.iter().all(|item| item.is_object()))
}

fn validate_bookmark(bookmark: &Bookmark) -> Result<(), BookmarkError> {
    if !valid_id(&bookmark.id) {
        return Err(BookmarkError::Invalid("invalid_bookmark_id"));
    }
    check(
        &bookmark.title,
        MAX_TITLE_LEN,
        true,
        "invalid_bookmark_title",
    )?;
    if !valid_url(&bookmark.url) {
        return Err(BookmarkError::Invalid("invalid_bookmark_url"));
    }
    check(
        &bookmark.track,
        MAX_TRACK_LEN,
        true,
        "invalid_bookmark_track",
    )?;
    check(
        &bookmark.summary,
        MAX_SUMMARY_LEN,
        false,
        "invalid_bookmark_summary",
    )?;
    if bookmark.tags.len() > MAX_TAGS {
        return Err(BookmarkError::Invalid("too_many_bookmark_tags"));
    }
    let mut seen = HashSet::with_capacity(bookmark.tags.len());
    for tag in &bookmark.tags {
        check(tag, MAX_TAG_LEN, true, "invalid_bookmark_tag")?;
        if !seen.insert(tag.as_str()) {
            return Err(BookmarkError::Invalid("duplicate_bookmark_tag"));
        }
    }
    Ok(())
}

/// Validates a full ordered list: bounded count, valid entries, unique ids.
pub fn validate_bookmarks(bookmarks: &[Bookmark]) -> Result<(), BookmarkError> {
    if bookmarks.len() > MAX_BOOKMARKS {
        return Err(BookmarkError::Invalid("too_many_bookmarks"));
    }
    let mut ids = HashSet::with_capacity(bookmarks.len());
    for bookmark in bookmarks {
        validate_bookmark(bookmark)?;
        if !ids.insert(bookmark.id.as_str()) {
            return Err(BookmarkError::Invalid("duplicate_bookmark_id"));
        }
    }
    Ok(())
}

/// Strictly parses a `PUT` body of the form `{"bookmarks":[...]}`.
pub fn parse_put_body(body: &[u8]) -> Result<Vec<Bookmark>, BookmarkError> {
    if body.is_empty() {
        return Err(BookmarkError::Invalid("empty_body"));
    }
    if body.len() > MAX_BODY_BYTES {
        return Err(BookmarkError::TooLarge);
    }
    let value = parse_strict(body, limits(MAX_BODY_BYTES))
        .map_err(|_| BookmarkError::Invalid("invalid_json"))?;
    if !require_object_envelope(&value) {
        return Err(BookmarkError::Invalid("invalid_request"));
    }
    let parsed: PutBody =
        serde_json::from_value(value).map_err(|_| BookmarkError::Invalid("invalid_request"))?;
    validate_bookmarks(&parsed.bookmarks)?;
    Ok(parsed.bookmarks)
}

/// Bookmark list persisted as one JSON document in the daemon state directory.
#[derive(Debug, Clone)]
pub struct BookmarkStore {
    dir: PathBuf,
}

impl BookmarkStore {
    pub(crate) fn visit_metadata(
        &self,
        mut visit: impl FnMut(&str, Verdict),
    ) -> Result<(), BookmarkError> {
        for bookmark in self.load()? {
            visit(&bookmark.id, bookmark.verdict);
        }
        Ok(())
    }

    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self) -> PathBuf {
        self.dir.join(BOOKMARKS_FILE_NAME)
    }

    /// Returns the stored list, or an empty list when nothing was saved yet.
    /// A stored file that fails validation is reported, never silently reset.
    pub fn load(&self) -> Result<Vec<Bookmark>, BookmarkError> {
        let path = self.path();
        match storage::regular_exists_no_follow(&path) {
            Ok(true) => {}
            Ok(false) => return Ok(Vec::new()),
            Err(_) => return Err(BookmarkError::Unavailable),
        }
        let bytes =
            storage::read(&path, MAX_STORE_BYTES).map_err(|_| BookmarkError::Unavailable)?;
        let value =
            parse_strict(&bytes, limits(MAX_STORE_BYTES)).map_err(|_| BookmarkError::Corrupt)?;
        if !require_object_envelope(&value) {
            return Err(BookmarkError::Corrupt);
        }
        let file: StoreFile = serde_json::from_value(value).map_err(|_| BookmarkError::Corrupt)?;
        if file.version != STORE_VERSION || validate_bookmarks(&file.bookmarks).is_err() {
            return Err(BookmarkError::Corrupt);
        }
        Ok(file.bookmarks)
    }

    /// Validates and atomically replaces the stored list.
    pub fn save(&self, bookmarks: &[Bookmark]) -> Result<(), BookmarkError> {
        validate_bookmarks(bookmarks)?;
        let file = json!({ "version": STORE_VERSION, "bookmarks": bookmarks });
        let bytes = serde_json::to_vec(&file).map_err(|_| BookmarkError::Unavailable)?;
        if bytes.len() > MAX_STORE_BYTES {
            return Err(BookmarkError::TooLarge);
        }
        let _guard = WRITE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        storage::ensure_dir_no_reparse(&self.dir).map_err(|_| BookmarkError::Unavailable)?;
        let wait = Duration::from_millis(LOCK_WAIT_MS);
        let poll = Duration::from_millis(LOCK_POLL_MS);
        let lock_path = self.dir.join(BOOKMARKS_LOCK_FILE_NAME);
        let _disk = fw_core::storage::lock_sidecar(&lock_path, wait, poll)
            .map_err(|_| BookmarkError::Busy)?;
        storage::atomic_with(&self.path(), None, |file| file.write_all(&bytes))
            .map_err(|_| BookmarkError::Unavailable)
    }
}

fn list_response(bookmarks: &[Bookmark]) -> Response {
    let count = bookmarks.len();
    json_response(
        200,
        &json!({ "schema_version": SCHEMA_VERSION, "ok": true, "count": count,
                 "max_bookmarks": MAX_BOOKMARKS, "bookmarks": bookmarks }),
    )
}

/// `GET`/`HEAD /v1/backlog/bookmarks`: the stored ordered list.
pub fn respond_bookmarks_get(dir: &Path) -> Response {
    match BookmarkStore::new(dir).load() {
        Ok(bookmarks) => list_response(&bookmarks),
        Err(err) => err.response(),
    }
}

/// `PUT /v1/backlog/bookmarks`: replace the ordered list and echo it back.
pub fn respond_bookmarks_put(dir: &Path, body: &[u8]) -> Response {
    let bookmarks = match parse_put_body(body) {
        Ok(bookmarks) => bookmarks,
        Err(err) => return err.response(),
    };
    match BookmarkStore::new(dir).save(&bookmarks) {
        Ok(()) => list_response(&bookmarks),
        Err(err) => err.response(),
    }
}

#[cfg(test)]
#[path = "backlog_bookmarks_tests.rs"]
mod tests;
