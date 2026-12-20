//! Fail-closed dual `.json` + `.md` thread bookmarks with optional managed-section custom `.md` mirror.
//!
//! Canonical records live under `<daemon_state_dir>/sessions/bookmarks/<storage_key>.{json,md}`
//! keyed by [`ThreadKey`]. Every write is atomic, secret-redacted, and read-back verified
//! (non-empty, strict JSON schema, and SHA-256 digest match) before returning [`VerifiedBookmark`].
#![forbid(unsafe_code)]

mod render;
#[cfg(test)]
mod tests;

use super::{
    MAX_BOOKMARK_FILE_BYTES, StoreError, ThreadKey, ThreadStore,
    model::{BOOKMARKS_DIR, SESSIONS_DIR},
    profile::{ThreadProfile, effective_policy, validate_bookmark_path},
    validate_id,
    validation::parse_strict_record,
};
use crate::storage;
use chrono::{DateTime, Utc};
pub use fw_contract::thread_bookmark::{
    BOOKMARK_SCHEMA_VERSION, BookmarkPaths, BookmarkRestoreBundle, BookmarkRestoreState,
    BookmarkSource, MANAGED_SECTION_END, MANAGED_SECTION_START, ThreadBookmark,
    ThreadBookmarkRestoreRequest, ThreadBookmarkSaveRequest,
};
use std::{
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
};

pub const BOOKMARK_PREVIEW_MAX_BYTES: usize = 4 * 1024;

#[derive(Debug, Clone)]
pub struct BookmarkInput {
    pub source: BookmarkSource,
    pub summary: String,
    pub message_id: Option<String>,
    pub active_goals: Vec<String>,
    pub pending_tasks: Vec<String>,
    pub open_files: Vec<String>,
    pub key_decisions: Vec<String>,
    pub next_step: Option<String>,
    pub generation: Option<u64>,
}

impl From<ThreadBookmarkSaveRequest> for BookmarkInput {
    fn from(req: ThreadBookmarkSaveRequest) -> Self {
        Self {
            source: req.source.unwrap_or(BookmarkSource::Manual),
            summary: req.summary,
            message_id: req.message_id,
            active_goals: req.active_goals,
            pending_tasks: req.pending_tasks,
            open_files: req.open_files,
            key_decisions: req.key_decisions,
            next_step: req.next_step,
            generation: req.generation,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedBookmark {
    pub bookmark: ThreadBookmark,
    pub json_path: PathBuf,
    pub markdown_path: PathBuf,
    pub custom_markdown_path: Option<PathBuf>,
    pub markdown_content: String,
    pub markdown_sha256: String,
    pub custom_markdown_sha256: Option<String>,
}

impl VerifiedBookmark {
    pub fn paths(&self) -> BookmarkPaths {
        BookmarkPaths {
            json_path: self.json_path.to_string_lossy().into_owned(),
            markdown_path: self.markdown_path.to_string_lossy().into_owned(),
            custom_markdown_path: self
                .custom_markdown_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
        }
    }

    pub fn markdown_preview(&self) -> String {
        render::markdown_preview(&self.markdown_content, BOOKMARK_PREVIEW_MAX_BYTES)
    }

    pub fn restore_bundle(
        &self,
        last_restore_sha: Option<String>,
        restored_at: Option<String>,
    ) -> BookmarkRestoreBundle {
        let paths = self.paths();
        let restore_prompt = render::render_restore_prompt(&self.bookmark, &paths);
        BookmarkRestoreBundle {
            schema_version: BOOKMARK_SCHEMA_VERSION,
            thread_key: self.bookmark.thread_key.clone(),
            generation: self.bookmark.generation,
            content_sha256: self.bookmark.content_sha256.clone(),
            markdown_sha256: self.markdown_sha256.clone(),
            bookmark: self.bookmark.clone(),
            paths,
            restore_prompt,
            last_restore_sha,
            restored_at,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BookmarkWriteTarget {
    CanonicalJson,
    CanonicalMarkdown,
    CustomMarkdown,
}

pub(super) fn default_bookmark_writer(
    target: BookmarkWriteTarget,
    path: &Path,
    bytes: &[u8],
) -> io::Result<()> {
    match target {
        BookmarkWriteTarget::CanonicalJson | BookmarkWriteTarget::CanonicalMarkdown => {
            storage::atomic_private(path, bytes)
        }
        BookmarkWriteTarget::CustomMarkdown => storage::atomic(path, bytes, None),
    }
}

pub fn bookmark_restore_state(
    profile: &ThreadProfile,
    latest: Option<&VerifiedBookmark>,
) -> BookmarkRestoreState {
    let runtime = &profile.runtime;
    let needs_restore = latest.is_some_and(|verified| {
        runtime.last_restore_sha.as_deref() != Some(verified.bookmark.content_sha256.as_str())
    });
    BookmarkRestoreState {
        generation: runtime.generation,
        last_bookmark_sha: runtime.last_bookmark_sha.clone(),
        last_restore_sha: runtime.last_restore_sha.clone(),
        restored_bookmark_sha: runtime.restored_bookmark_sha.clone(),
        last_bookmark: runtime.last_bookmark.map(|t| t.to_rfc3339()),
        last_clear: runtime.last_clear.map(|t| t.to_rfc3339()),
        last_restore: runtime.last_restore.map(|t| t.to_rfc3339()),
        last_clear_blocked_reason: runtime.last_clear_blocked_reason.clone(),
        needs_restore,
    }
}

struct PreparedCustomMirror {
    path: PathBuf,
    bytes: Vec<u8>,
    sha256: String,
    managed_block: String,
}

impl ThreadStore {
    pub(super) fn bookmarks_dir(&self) -> PathBuf {
        self.state_dir().join(SESSIONS_DIR).join(BOOKMARKS_DIR)
    }

    pub fn bookmark_json_path(&self, key: &ThreadKey) -> PathBuf {
        self.bookmarks_dir()
            .join(format!("{}.json", key.storage_key()))
    }

    pub fn bookmark_md_path(&self, key: &ThreadKey) -> PathBuf {
        self.bookmarks_dir()
            .join(format!("{}.md", key.storage_key()))
    }

    fn prepare_custom_mirror(
        &self,
        raw_path: &str,
        bookmark: &ThreadBookmark,
    ) -> Result<PreparedCustomMirror, StoreError> {
        validate_bookmark_path(raw_path).map_err(|msg| StoreError::InvalidInput(msg.into()))?;
        let path = PathBuf::from(raw_path);
        storage::verify_local_path(&path, false)
            .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        if path.starts_with(self.state_dir().join(SESSIONS_DIR)) {
            return Err(StoreError::InvalidInput(
                "custom bookmark mirror cannot target daemon sessions storage".into(),
            ));
        }
        let parent = path
            .parent()
            .ok_or_else(|| StoreError::InvalidInput("missing custom bookmark parent".into()))?;
        let parent_meta = fs::symlink_metadata(parent)?;
        if storage::is_reparse_or_symlink(&parent_meta) || !parent_meta.is_dir() {
            return Err(StoreError::InvalidInput(
                "custom bookmark parent must be a real directory".into(),
            ));
        }
        let existing = if storage::regular_exists_no_follow(&path)? {
            let (file, _) = storage::regular(&path, OpenOptions::new().read(true))?;
            storage::reject_hard_links(&file)?;
            let bytes = storage::read_bounded(file, MAX_BOOKMARK_FILE_BYTES)?;
            String::from_utf8(bytes)
                .map_err(|_| StoreError::Corrupt("custom bookmark markdown is not UTF-8".into()))?
        } else {
            String::new()
        };
        let managed_block = render::render_managed_section(bookmark);
        let spliced = render::splice_managed_section(&existing, &managed_block)?;
        if spliced.len() > MAX_BOOKMARK_FILE_BYTES {
            return Err(StoreError::InvalidInput(
                "custom bookmark markdown exceeds 64 KiB limit".into(),
            ));
        }
        let bytes = spliced.into_bytes();
        let sha256 = render::sha256_hex(&bytes);
        Ok(PreparedCustomMirror {
            path,
            bytes,
            sha256,
            managed_block,
        })
    }

    /// Save and read-back verify a dual `.json` + `.md` bookmark (and optional custom `.md` mirror).
    /// Updates `ThreadProfile` runtime bookmark metadata upon verification.
    pub fn save_bookmark(
        &self,
        key: &ThreadKey,
        input: BookmarkInput,
        now: DateTime<Utc>,
    ) -> Result<VerifiedBookmark, StoreError> {
        let _lock = self.thread_lock()?;
        self.save_bookmark_locked(key, input, now, true)
    }

    pub(super) fn save_bookmark_locked(
        &self,
        key: &ThreadKey,
        input: BookmarkInput,
        now: DateTime<Utc>,
        update_profile: bool,
    ) -> Result<VerifiedBookmark, StoreError> {
        self.save_bookmark_locked_with_writer(
            key,
            input,
            now,
            update_profile,
            default_bookmark_writer,
        )
    }

    pub(super) fn save_bookmark_locked_with_writer<W>(
        &self,
        key: &ThreadKey,
        input: BookmarkInput,
        now: DateTime<Utc>,
        update_profile: bool,
        mut write_target: W,
    ) -> Result<VerifiedBookmark, StoreError>
    where
        W: FnMut(BookmarkWriteTarget, &Path, &[u8]) -> io::Result<()>,
    {
        if let Some(mid) = &input.message_id {
            validate_id(mid)?;
        }
        let profile = self.thread_profile(key)?;
        let resolved = effective_policy(&self.context_policy()?, Some(&profile));
        let previous = self.load_bookmark_locked(key)?;
        let prev_revision = previous.as_ref().map_or(0, |v| v.bookmark.revision);
        let prev_generation = previous.as_ref().map_or(0, |v| v.bookmark.generation);
        let revision = prev_revision
            .checked_add(1)
            .ok_or_else(|| StoreError::Corrupt("bookmark revision exhausted".into()))?;
        let generation = input
            .generation
            .unwrap_or_else(|| profile.runtime.generation.max(prev_generation));

        let summary = render::sanitize_summary(&input.summary)?;
        let next_step = render::sanitize_next_step(input.next_step.as_deref())?;
        let active_goals = render::sanitize_items(&input.active_goals, "active_goals")?;
        let pending_tasks = render::sanitize_items(&input.pending_tasks, "pending_tasks")?;
        let open_files = render::sanitize_items(&input.open_files, "open_files")?;
        let key_decisions = render::sanitize_items(&input.key_decisions, "key_decisions")?;

        let mut bookmark = ThreadBookmark {
            schema_version: BOOKMARK_SCHEMA_VERSION,
            thread_key: key.as_str().to_owned(),
            generation,
            revision,
            saved_at: now.to_rfc3339(),
            source: input.source,
            message_id: input.message_id,
            summary,
            active_goals,
            pending_tasks,
            open_files,
            key_decisions,
            next_step,
            content_sha256: String::new(),
        };
        bookmark.content_sha256 = render::compute_content_sha256(&bookmark)?;

        let json_bytes = serde_json::to_vec_pretty(&bookmark).map_err(io::Error::other)?;
        if json_bytes.len() > MAX_BOOKMARK_FILE_BYTES {
            return Err(StoreError::InvalidInput(
                "bookmark JSON exceeds 64 KiB limit".into(),
            ));
        }
        let markdown_content = render::render_canonical_markdown(&bookmark);
        if markdown_content.len() > MAX_BOOKMARK_FILE_BYTES {
            return Err(StoreError::InvalidInput(
                "bookmark Markdown exceeds 64 KiB limit".into(),
            ));
        }
        let markdown_sha256 = render::sha256_hex(markdown_content.as_bytes());

        // Validate and stage custom mirror BEFORE touching canonical files so invalid paths fail early.
        let custom = match resolved.effective_policy.custom_bookmark_md_path.as_deref() {
            Some(raw_path) => Some(self.prepare_custom_mirror(raw_path, &bookmark)?),
            None => None,
        };

        let bookmarks_dir = self.bookmarks_dir();
        storage::ensure_dir_no_reparse(&bookmarks_dir)?;
        let json_path = self.bookmark_json_path(key);
        let md_path = self.bookmark_md_path(key);
        let prev_json_bytes = if previous.is_some() {
            Some(storage::read(&json_path, MAX_BOOKMARK_FILE_BYTES)?)
        } else {
            None
        };
        let prev_md_bytes = if previous.is_some() {
            Some(storage::read(&md_path, MAX_BOOKMARK_FILE_BYTES)?)
        } else {
            None
        };

        let rollback_canonical = || {
            match &prev_json_bytes {
                Some(bytes) => {
                    let _ = storage::atomic_private(&json_path, bytes);
                }
                None => {
                    let _ = storage::remove_if_present(&json_path);
                }
            }
            match &prev_md_bytes {
                Some(bytes) => {
                    let _ = storage::atomic_private(&md_path, bytes);
                }
                None => {
                    let _ = storage::remove_if_present(&md_path);
                }
            }
        };

        let verify_result: Result<(ThreadBookmark, Option<PathBuf>, Option<String>), StoreError> =
            (|| {
                write_target(BookmarkWriteTarget::CanonicalJson, &json_path, &json_bytes)?;
                write_target(
                    BookmarkWriteTarget::CanonicalMarkdown,
                    &md_path,
                    markdown_content.as_bytes(),
                )?;
                if let Some(mirror) = &custom {
                    write_target(
                        BookmarkWriteTarget::CustomMarkdown,
                        &mirror.path,
                        &mirror.bytes,
                    )?;
                }

                // Fail-closed read-back verification of every persisted artifact.
                let read_json = storage::read(&json_path, MAX_BOOKMARK_FILE_BYTES)?;
                if read_json.is_empty() || read_json != json_bytes {
                    return Err(StoreError::Corrupt(
                        "bookmark JSON read-back mismatch".into(),
                    ));
                }
                let parsed: ThreadBookmark =
                    parse_strict_record(&read_json, MAX_BOOKMARK_FILE_BYTES)?;
                verify_bookmark_envelope(key, &parsed)?;
                if parsed != bookmark {
                    return Err(StoreError::Corrupt(
                        "bookmark JSON read-back content mismatch".into(),
                    ));
                }

                let read_md = storage::read(&md_path, MAX_BOOKMARK_FILE_BYTES)?;
                if read_md.is_empty()
                    || std::str::from_utf8(&read_md).is_err()
                    || render::sha256_hex(&read_md) != markdown_sha256
                    || read_md != markdown_content.as_bytes()
                {
                    return Err(StoreError::Corrupt(
                        "bookmark Markdown read-back mismatch".into(),
                    ));
                }

                let (custom_markdown_path, custom_markdown_sha256) = if let Some(mirror) = custom {
                    let read_custom = storage::read(&mirror.path, MAX_BOOKMARK_FILE_BYTES)?;
                    let read_text = std::str::from_utf8(&read_custom).map_err(|_| {
                        StoreError::Corrupt(
                            "custom bookmark Markdown read-back invalid UTF-8".into(),
                        )
                    })?;
                    if read_custom.is_empty()
                        || render::sha256_hex(&read_custom) != mirror.sha256
                        || read_custom != mirror.bytes
                        || !read_text.contains(&mirror.managed_block)
                    {
                        return Err(StoreError::Corrupt(
                            "custom bookmark Markdown read-back mismatch".into(),
                        ));
                    }
                    (Some(mirror.path), Some(mirror.sha256))
                } else {
                    (None, None)
                };

                Ok((parsed, custom_markdown_path, custom_markdown_sha256))
            })();

        let (parsed, custom_markdown_path, custom_markdown_sha256) = match verify_result {
            Ok(verified) => verified,
            Err(err) => {
                rollback_canonical();
                return Err(err);
            }
        };

        if update_profile {
            let sha = parsed.content_sha256.clone();
            self.edit_profile_locked(key, now, |p| {
                p.runtime.last_bookmark = Some(now);
                p.runtime.last_bookmark_sha = Some(sha);
                Ok(())
            })?;
        }

        Ok(VerifiedBookmark {
            bookmark: parsed,
            json_path,
            markdown_path: md_path,
            custom_markdown_path,
            markdown_content,
            markdown_sha256,
            custom_markdown_sha256,
        })
    }

    /// Load and verify the persisted dual bookmark for `key`, or `Ok(None)` if absent.
    pub fn load_bookmark(&self, key: &ThreadKey) -> Result<Option<VerifiedBookmark>, StoreError> {
        let _lock = self.thread_lock()?;
        self.load_bookmark_locked(key)
    }

    pub(super) fn load_bookmark_locked(
        &self,
        key: &ThreadKey,
    ) -> Result<Option<VerifiedBookmark>, StoreError> {
        let json_path = self.bookmark_json_path(key);
        let md_path = self.bookmark_md_path(key);
        storage::verify_parent_no_reparse(&json_path)?;
        let json_exists = storage::regular_exists_no_follow(&json_path)?;
        let md_exists = storage::regular_exists_no_follow(&md_path)?;
        match (json_exists, md_exists) {
            (false, false) => return Ok(None),
            (true, false) | (false, true) => {
                return Err(StoreError::Corrupt(
                    "incomplete dual bookmark files on disk".into(),
                ));
            }
            (true, true) => {}
        }

        let json_bytes = storage::read(&json_path, MAX_BOOKMARK_FILE_BYTES)?;
        if json_bytes.is_empty() {
            return Err(StoreError::Corrupt("bookmark JSON is empty".into()));
        }
        let bookmark: ThreadBookmark = parse_strict_record(&json_bytes, MAX_BOOKMARK_FILE_BYTES)?;
        verify_bookmark_envelope(key, &bookmark)?;

        let md_bytes = storage::read(&md_path, MAX_BOOKMARK_FILE_BYTES)?;
        if md_bytes.is_empty() {
            return Err(StoreError::Corrupt("bookmark Markdown is empty".into()));
        }
        let markdown_content = String::from_utf8(md_bytes)
            .map_err(|_| StoreError::Corrupt("bookmark Markdown is not UTF-8".into()))?;
        let expected_md = render::render_canonical_markdown(&bookmark);
        if markdown_content != expected_md {
            return Err(StoreError::Corrupt(
                "bookmark Markdown mirror does not match canonical JSON".into(),
            ));
        }
        let markdown_sha256 = render::sha256_hex(markdown_content.as_bytes());
        let profile = self.thread_profile(key)?;
        let custom_markdown_path = effective_policy(&self.context_policy()?, Some(&profile))
            .effective_policy
            .custom_bookmark_md_path
            .map(PathBuf::from);
        Ok(Some(VerifiedBookmark {
            bookmark,
            json_path,
            markdown_path: md_path,
            custom_markdown_path,
            markdown_content,
            markdown_sha256,
            custom_markdown_sha256: None,
        }))
    }

    /// Load and verify the latest bookmark, record `last_restore_sha` in `ThreadProfile` runtime,
    /// and return the verified [`BookmarkRestoreBundle`].
    pub fn restore_bookmark(
        &self,
        key: &ThreadKey,
        expected_sha256: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<BookmarkRestoreBundle, StoreError> {
        let _lock = self.thread_lock()?;
        let verified = self
            .load_bookmark_locked(key)?
            .ok_or_else(|| StoreError::NotFound(key.as_str().to_owned()))?;
        if let Some(expected) = expected_sha256
            && expected != verified.bookmark.content_sha256
        {
            return Err(StoreError::HistoryChanged);
        }
        let sha = verified.bookmark.content_sha256.clone();
        self.edit_profile_locked(key, now, |p| {
            p.runtime.last_restore = Some(now);
            p.runtime.last_restore_sha = Some(sha.clone());
            p.runtime.restored_bookmark_sha = Some(sha.clone());
            Ok(())
        })?;
        Ok(verified.restore_bundle(Some(sha), Some(now.to_rfc3339())))
    }
}

fn verify_bookmark_envelope(key: &ThreadKey, bookmark: &ThreadBookmark) -> Result<(), StoreError> {
    if bookmark.schema_version != BOOKMARK_SCHEMA_VERSION
        || bookmark.thread_key != key.as_str()
        || bookmark.revision == 0
        || bookmark.summary.trim().is_empty()
    {
        return Err(StoreError::Corrupt(
            "invalid thread bookmark envelope".into(),
        ));
    }
    let expected = render::compute_content_sha256(bookmark)?;
    if bookmark.content_sha256 != expected {
        return Err(StoreError::Corrupt(
            "thread bookmark content_sha256 digest mismatch".into(),
        ));
    }
    Ok(())
}
