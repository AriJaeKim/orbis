use super::*;

pub(super) const MIRROR_WARNING: &str = "custom_bookmark_mirror_failed";

/// Retain exact previous bytes until the caller commits the profile or transcript.
pub(in crate::threads) struct BookmarkTransaction {
    pub verified: VerifiedBookmark,
    pub warning: Option<String>,
    prior_json: Option<Vec<u8>>,
    prior_md: Option<Vec<u8>>,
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
    ) -> VerifiedBookmark {
        let bookmark = &self.verified.bookmark;
        if let Err(err) = store.edit_profile_locked(key, now, |p| {
            p.runtime.generation = bookmark.generation;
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
        let prior_json = previous
            .then(|| storage::read(&verified.json_path, MAX_JSON_BYTES))
            .transpose()?;
        let prior_md = previous
            .then(|| storage::read(&verified.markdown_path, MAX_BOOKMARK_FILE_BYTES))
            .transpose()?;
        Ok(Self {
            verified,
            warning,
            prior_json,
            prior_md,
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
        if let Some(mut mirror) = custom {
            if let Err(e) = mirror.publish(writer) {
                if let Err(restore) = mirror.rollback() {
                    eprintln!("warning: custom bookmark rollback failed: {restore}");
                    if !optional {
                        return Err(restore);
                    }
                }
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
        let restore = |path: &Path, bytes: Option<Vec<u8>>| match bytes {
            Some(bytes) => storage::atomic_private(path, &bytes),
            None => storage::remove_if_present(path),
        };
        // Attempt every restoration even if one filesystem is unavailable.
        let json = restore(&self.verified.json_path, self.prior_json);
        let md = restore(&self.verified.markdown_path, self.prior_md);
        let custom = self.mirror.map(|m| m.rollback()).transpose();
        json?;
        md?;
        custom?;
        Ok(())
    }
}
