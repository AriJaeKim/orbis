use super::*;

pub(super) const MIRROR_WARNING: &str = "custom_bookmark_mirror_failed";

/// Retain exact previous bytes until the caller commits the profile or transcript.
pub(in crate::threads) struct BookmarkTransaction {
    pub verified: VerifiedBookmark,
    pub warning: Option<String>,
    prior: Option<(Vec<u8>, Vec<u8>)>,
    mirror: Option<PreparedCustomMirror>,
}

impl BookmarkInput {
    pub(in crate::threads) fn handoff(source: BookmarkSource, summary: &str, id: &str) -> Self {
        Self {
            source,
            summary: summary.into(),
            message_id: Some(id.into()),
            active_goals: vec![],
            pending_tasks: vec![],
            open_files: vec![],
            key_decisions: vec![],
            next_step: None,
            generation: None,
        }
    }
}

impl ThreadStore {
    fn clear_blocked(&self, key: &ThreadKey, now: DateTime<Utc>, reason: &str) {
        if let Err(err) = self.edit_profile_locked(key, now, |p| {
            p.runtime.last_clear_blocked_reason = Some(reason.into());
            Ok(())
        }) {
            eprintln!("warning: cannot record blocked clear: {err}");
        }
    }

    pub(in crate::threads) fn stage_clear_bookmark(
        &self,
        key: &ThreadKey,
        count: usize,
        mut input: BookmarkInput,
        now: DateTime<Utc>,
        writer: impl FnMut(BookmarkWriteTarget, &Path, &[u8]) -> io::Result<()>,
    ) -> Result<BookmarkTransaction, StoreError> {
        let profile = self.thread_profile(key)?;
        profile
            .revision
            .checked_add(1)
            .ok_or_else(|| StoreError::Corrupt("profile revision exhausted".into()))?;
        input.generation = Some(
            profile
                .runtime
                .generation
                .max(count as u64)
                .checked_add(1)
                .ok_or_else(|| StoreError::Corrupt("thread generation exhausted".into()))?,
        );
        let optional = input.source == BookmarkSource::AutoClear;
        self.stage_bookmark(key, input, now, optional, writer)
            .inspect_err(|_| {
                self.clear_blocked(key, now, "bookmark_verification_failed");
            })
    }
}

impl BookmarkTransaction {
    pub fn abort(
        self,
        store: &ThreadStore,
        key: &ThreadKey,
        now: DateTime<Utc>,
        err: StoreError,
    ) -> StoreError {
        let result = self.rollback();
        store.clear_blocked(key, now, "clear_commit_failed");
        result.err().unwrap_or(err)
    }

    /// The transcript is already committed. Never reject a prompt for a stale runtime cache.
    pub fn finish(
        self,
        store: &ThreadStore,
        key: &ThreadKey,
        now: DateTime<Utc>,
        restored: bool,
    ) -> VerifiedBookmark {
        let bookmark = &self.verified.bookmark;
        if let Err(err) = store.edit_profile_locked(key, now, |p| {
            p.runtime.generation = bookmark.generation;
            p.runtime.hysteresis_armed = true;
            p.runtime.prior_compactions = 0;
            if restored {
                p.runtime.last_restore = Some(now);
                p.runtime.last_restore_sha = Some(bookmark.content_sha256.clone());
                p.runtime.restored_bookmark_sha = Some(bookmark.content_sha256.clone());
            }
            p.runtime.last_clear = Some(now);
            p.runtime.last_bookmark = Some(now);
            p.runtime.last_bookmark_sha = Some(bookmark.content_sha256.clone());
            p.runtime.last_bookmark_warning = self.warning;
            p.runtime.last_clear_blocked_reason = None;
            Ok(())
        }) {
            eprintln!("warning: committed clear with stale thread profile: {err}");
        }
        self.verified
    }

    pub(super) fn new(
        verified: VerifiedBookmark,
        previous: bool,
        warning: Option<String>,
    ) -> Result<Self, StoreError> {
        let prior = if previous {
            Some((
                storage::read(&verified.json_path, MAX_JSON_BYTES)?,
                storage::read(&verified.markdown_path, MAX_BOOKMARK_FILE_BYTES)?,
            ))
        } else {
            None
        };
        Ok(Self {
            verified,
            warning,
            prior,
            mirror: None,
        })
    }

    pub(super) fn publish(
        &mut self,
        json: &[u8],
        writer: &mut impl FnMut(BookmarkWriteTarget, &Path, &[u8]) -> io::Result<()>,
        custom: Option<PreparedCustomMirror>,
        optional: bool,
    ) -> Result<(), StoreError> {
        let v = &mut self.verified;
        let md = v.markdown_content.as_bytes();
        writer(BookmarkWriteTarget::CanonicalJson, &v.json_path, json)?;
        writer(BookmarkWriteTarget::CanonicalMarkdown, &v.markdown_path, md)?;
        let read_json = storage::read(&v.json_path, MAX_JSON_BYTES)?;
        if read_json != json || storage::read(&v.markdown_path, MAX_BOOKMARK_FILE_BYTES)? != md {
            return Err(StoreError::Corrupt("bookmark read-back mismatch".into()));
        }
        let parsed: ThreadBookmark = parse_strict_record(&read_json, MAX_JSON_BYTES)?;
        verify_bookmark_envelope(&ThreadKey::parse(&v.bookmark.thread_key)?, &parsed)?;
        if let Some(mirror) = custom {
            if let Err(e) = mirror.publish(writer) {
                if !optional {
                    return Err(e);
                }
                self.warning = Some(MIRROR_WARNING.into());
            } else {
                v.custom_markdown_path = Some(mirror.path.clone());
                v.custom_markdown_sha256 = Some(render::sha256_hex(&mirror.bytes));
                self.mirror = Some(mirror);
            }
        }
        Ok(())
    }

    pub fn rollback(self) -> Result<(), StoreError> {
        let custom = self.mirror.map(|m| m.rollback()).transpose();
        if let Some((json, md)) = self.prior {
            let restore_json = storage::atomic_private(&self.verified.json_path, &json);
            let restore_md = storage::atomic_private(&self.verified.markdown_path, &md);
            restore_json?;
            restore_md?;
        } else {
            // Keep repairable JSON until a first publication's Markdown is gone.
            storage::remove_if_present(&self.verified.markdown_path)?;
            storage::remove_if_present(&self.verified.json_path)?;
        }
        custom?;
        Ok(())
    }
}
