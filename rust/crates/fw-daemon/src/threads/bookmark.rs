//! Fail-closed dual `.json` + `.md` thread bookmarks with optional managed-section custom `.md` mirror.
//!
//! Canonical records live under `<daemon_state_dir>/sessions/bookmarks/<storage_key>.{json,md}`
//! keyed by [`ThreadKey`]. Every write is atomic, secret-redacted, and read-back verified
//! (non-empty, strict JSON schema, and SHA-256 digest match) before returning [`VerifiedBookmark`].
#![forbid(unsafe_code)]

mod mirror;
mod transaction;
use mirror::PreparedCustomMirror;
pub(crate) use render::escape_markers;
pub(crate) use transaction::BookmarkTransaction;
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
    fs, io,
    path::{Path, PathBuf},
};

// JSON control escapes can occupy six bytes for each input byte.
pub(crate) const MAX_JSON_BYTES: usize = 6 * MAX_BOOKMARK_FILE_BYTES;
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
            source: req.source.map_or(BookmarkSource::Manual, Into::into),
            summary: req.summary,
            message_id: req.message_id,
            active_goals: req.active_goals,
            pending_tasks: req.pending_tasks,
            open_files: req.open_files,
            key_decisions: req.key_decisions,
            next_step: req.next_step,
            generation: None, // Only the clear transaction can advance a generation.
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
    pub(crate) fn is_summary_only(&self) -> bool {
        self.bookmark.active_goals.is_empty()
            && self.bookmark.pending_tasks.is_empty()
            && self.bookmark.open_files.is_empty()
            && self.bookmark.key_decisions.is_empty()
            && self.bookmark.next_step.is_none()
    }

    pub(crate) fn is_context_reset(&self) -> bool {
        self.is_summary_only() && super::auto_clear::is_reset(&self.bookmark.summary)
    }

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

    // Automatic prompts travel to workers. Keep local storage paths in
    // the explicit restore API, outside the worker's task and risk text.
    pub(crate) fn prompt_context(&self) -> String {
        render::render_restore_prompt(&self.bookmark, None)
    }

    pub fn restore_bundle(
        &self,
        last_restore_sha: Option<String>,
        restored_at: Option<String>,
    ) -> BookmarkRestoreBundle {
        let paths = self.paths();
        let restore_prompt = render::render_restore_prompt(&self.bookmark, Some(&paths));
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
        BookmarkWriteTarget::CustomMarkdown => storage::atomic_private_local(path, bytes),
    }
}

pub fn bookmark_restore_state(
    profile: &ThreadProfile,
    latest: Option<&VerifiedBookmark>,
) -> BookmarkRestoreState {
    let runtime = &profile.runtime;
    let needs_restore = latest.is_some_and(|verified| {
        verified.bookmark.source != BookmarkSource::AutoCompact
            && !verified.is_context_reset()
            && runtime.last_restore_sha.as_deref()
                != Some(verified.bookmark.content_sha256.as_str())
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

    pub(super) fn remove_native_bookmarks(&self, id: &str) -> Result<(), StoreError> {
        let key = ThreadKey::parse(id)?;
        storage::remove_if_present(&self.bookmark_md_path(&key))?;
        storage::remove_if_present(&self.bookmark_json_path(&key))?;
        let profile = self.thread_profile(&key)?;
        let mut runtime = profile.runtime.clone();
        runtime.generation = 0;
        runtime.prior_compactions = 0;
        runtime.hysteresis_armed = true;
        runtime.last_compact = None;
        runtime.last_compact_snapshot = None;
        runtime.last_compact_snapshot_sha = None;
        runtime.last_bookmark = None;
        runtime.last_bookmark_sha = None;
        runtime.last_bookmark_warning = None;
        runtime.last_clear = None;
        runtime.last_clear_blocked_reason = None;
        runtime.last_restore = None;
        runtime.last_restore_sha = None;
        runtime.restored_bookmark_sha = None;
        if runtime != profile.runtime {
            self.edit_profile_locked(&key, Utc::now(), |p| {
                p.runtime = runtime;
                Ok(())
            })?;
        }
        Ok(())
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
        self.recover_v3_upgrade_locked()?;
        self.save_manual_locked(key, input, now, default_bookmark_writer)
    }

    fn save_manual_locked(
        &self,
        key: &ThreadKey,
        input: BookmarkInput,
        now: DateTime<Utc>,
        writer: impl FnMut(BookmarkWriteTarget, &Path, &[u8]) -> io::Result<()>,
    ) -> Result<VerifiedBookmark, StoreError> {
        let tx = self.stage_bookmark(key, input, now, false, writer)?;
        if let Err(err) = self.edit_profile_locked(key, now, |p| {
            p.runtime.last_bookmark = Some(now);
            p.runtime.last_bookmark_sha = Some(tx.verified.bookmark.content_sha256.clone());
            p.runtime.last_bookmark_warning = None;
            Ok(())
        }) {
            tx.rollback()?;
            return Err(err);
        }
        Ok(tx.verified)
    }

    pub(super) fn stage_bookmark(
        &self,
        key: &ThreadKey,
        input: BookmarkInput,
        now: DateTime<Utc>,
        optional_mirror: bool,
        writer: impl FnMut(BookmarkWriteTarget, &Path, &[u8]) -> io::Result<()>,
    ) -> Result<BookmarkTransaction, StoreError> {
        let (bookmark, previous) = self.build_bookmark(key, input, now)?;
        self.publish_bookmark(key, bookmark, previous, optional_mirror, writer)
    }

    fn build_bookmark(
        &self, key: &ThreadKey, input: BookmarkInput, now: DateTime<Utc>,
    ) -> Result<(ThreadBookmark, bool), StoreError> {
        if let Some(mid) = &input.message_id {
            validate_id(mid)?;
        }
        let profile = self.thread_profile(key)?;
        let previous = self.load_bookmark_locked(key)?;
        let prev_revision = previous.as_ref().map_or(0, |v| v.bookmark.revision);
        let prev_generation = previous.as_ref().map_or(0, |v| v.bookmark.generation);
        let revision = prev_revision
            .checked_add(1)
            .ok_or_else(|| StoreError::Corrupt("bookmark revision exhausted".into()))?;
        let generation = match input.generation {
            // Retained clear_events are capped. A verified bookmark can be
            // newer than both the audit count and a failed runtime update.
            Some(next) if next <= prev_generation => prev_generation
                .checked_add(1)
                .ok_or_else(|| StoreError::Corrupt("thread generation exhausted".into()))?,
            Some(next) => next,
            None => profile.runtime.generation.max(prev_generation),
        };

        let summary = match input.source {
            BookmarkSource::AutoClear => render::sanitize_summary(&escape_markers(&input.summary))?,
            BookmarkSource::AutoCompact => render::sanitize_auto_compact_summary(&input.summary)?,
            _ => render::sanitize_summary(&input.summary)?,
        };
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

        Ok((bookmark, previous.is_some()))
    }

    fn publish_bookmark(
        &self, key: &ThreadKey, bookmark: ThreadBookmark, previous: bool, optional_mirror: bool,
        mut writer: impl FnMut(BookmarkWriteTarget, &Path, &[u8]) -> io::Result<()>,
    ) -> Result<BookmarkTransaction, StoreError> {
        let resolved = effective_policy(&self.context_policy()?, Some(&self.thread_profile(key)?));
        let json_bytes = serde_json::to_vec_pretty(&bookmark).map_err(io::Error::other)?;
        if json_bytes.len() > MAX_JSON_BYTES {
            return Err(StoreError::InvalidInput(
                "bookmark JSON exceeds storage limit".into(),
            ));
        }
        let markdown_content = render::render_canonical_markdown(&bookmark);
        if markdown_content.len() > MAX_BOOKMARK_FILE_BYTES {
            return Err(StoreError::InvalidInput(
                "bookmark Markdown exceeds 64 KiB limit".into(),
            ));
        }
        let markdown_sha256 = render::sha256_hex(markdown_content.as_bytes());

        let custom = resolved
            .effective_policy
            .custom_bookmark_md_path
            .as_deref()
            .map(|raw| self.prepare_custom_mirror(raw, &bookmark))
            .transpose();
        let (custom, warning) = match custom {
            Ok(custom) => (custom, None),
            Err(_) if optional_mirror => (None, Some(transaction::MIRROR_WARNING.into())),
            Err(e) => return Err(e),
        };
        storage::ensure_dir_no_reparse(&self.bookmarks_dir())?;
        let verified = VerifiedBookmark {
            bookmark,
            json_path: self.bookmark_json_path(key),
            markdown_path: self.bookmark_md_path(key),
            custom_markdown_path: None,
            custom_markdown_sha256: None,
            markdown_content,
            markdown_sha256,
        };
        let mut tx = BookmarkTransaction::new(verified, previous, warning)?;
        #[cfg(test)]
        if self.fail_bookmark_write {
            return Err(io::Error::other("injected bookmark write failure").into());
        }
        if let Err(err) = tx.publish(&json_bytes, &mut writer, custom, optional_mirror) {
            tx.rollback()?;
            return Err(err);
        }
        Ok(tx)
    }

    pub(crate) fn load_bookmark_with_profile(
        &self,
        key: &ThreadKey,
    ) -> Result<(ThreadProfile, Option<VerifiedBookmark>), StoreError> {
        let _lock = self.thread_lock()?;
        self.recover_v3_upgrade_locked()?;
        self.load_bookmark_with_profile_locked(key)
    }

    pub(super) fn load_bookmark_with_profile_locked(
        &self, key: &ThreadKey,
    ) -> Result<(ThreadProfile, Option<VerifiedBookmark>), StoreError> {
        Ok((self.thread_profile(key)?, self.load_bookmark_locked(key)?))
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
        if !storage::regular_exists_no_follow(&json_path)? {
            if storage::regular_exists_no_follow(&md_path)? {
                return Err(StoreError::Corrupt(
                    "missing canonical bookmark JSON".into(),
                ));
            }
            return Ok(None);
        }
        let json_bytes = storage::read(&json_path, MAX_JSON_BYTES).map_err(|e| match e.kind() {
            io::ErrorKind::InvalidData => StoreError::Corrupt(e.to_string()),
            _ => e.into(),
        })?;
        let bookmark: ThreadBookmark = parse_strict_record(&json_bytes, MAX_JSON_BYTES)?;
        verify_bookmark_envelope(key, &bookmark)?;
        let markdown_content = render::render_canonical_markdown(&bookmark);
        if markdown_content.len() > MAX_BOOKMARK_FILE_BYTES {
            return Err(StoreError::Corrupt("oversized bookmark Markdown".into()));
        }
        // The JSON rename commits the bookmark. Repair only the deterministic projection.
        let matches = storage::regular_exists_no_follow(&md_path)?
            && match storage::read(&md_path, MAX_BOOKMARK_FILE_BYTES) {
                Ok(bytes) => bytes == markdown_content.as_bytes(),
                Err(e) if e.kind() == io::ErrorKind::InvalidData => false,
                Err(e) => return Err(e.into()),
            };
        if !matches {
            storage::atomic_private(&md_path, markdown_content.as_bytes())?;
            if storage::read(&md_path, MAX_BOOKMARK_FILE_BYTES)? != markdown_content.as_bytes() {
                return Err(StoreError::Corrupt(
                    "bookmark Markdown repair failed".into(),
                ));
            }
        }
        let markdown_sha256 = render::sha256_hex(markdown_content.as_bytes());
        let profile = self.thread_profile(key)?;
        let custom = effective_policy(&self.context_policy()?, Some(&profile))
            .effective_policy
            .custom_bookmark_md_path
            .and_then(|raw| self.prepare_custom_mirror(&raw, &bookmark).ok())
            .filter(|m| m.prior.as_ref() == Some(&m.bytes));
        let custom_markdown_path = custom.as_ref().map(|m| m.path.clone());
        Ok(Some(VerifiedBookmark {
            bookmark,
            json_path,
            markdown_path: md_path,
            custom_markdown_path,
            markdown_content,
            markdown_sha256,
            custom_markdown_sha256: custom.map(|m| render::sha256_hex(&m.bytes)),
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
    super::validation::validate_timestamp(&bookmark.saved_at)?;
    if let Some(id) = &bookmark.message_id {
        validate_id(id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
    }
    let expected = render::compute_content_sha256(bookmark)?;
    if bookmark.content_sha256 != expected {
        return Err(StoreError::Corrupt(
            "thread bookmark content_sha256 digest mismatch".into(),
        ));
    }
    Ok(())
}
