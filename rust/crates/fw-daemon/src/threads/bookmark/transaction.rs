use super::*;

pub(super) const MIRROR_WARNING: &str = "custom_bookmark_mirror_failed";

/// Retain exact previous bytes until the caller commits the profile or transcript.
pub(crate) struct BookmarkTransaction {
    pub verified: VerifiedBookmark,
    pub warning: Option<String>,
    prior: Option<(Vec<u8>, Vec<u8>)>,
    mirror: Option<PreparedCustomMirror>,
}

impl BookmarkInput {
    pub(in crate::threads) fn handoff(source: BookmarkSource, summary: &str, id: &str) -> Self {
        Self {
            message_id: Some(id.into()),
            ..Self::summary(source, summary)
        }
    }

    fn summary(source: BookmarkSource, summary: &str) -> Self {
        Self {
            source,
            summary: summary.into(),
            message_id: None,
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
    /// Inspect the exact outbound packet before publishing anything. Defer
    /// runtime receipts until submission so a refusal leaves the profile intact.
    pub(crate) fn stage_t3_snapshot<T>(
        &self,
        key: &ThreadKey,
        summary: &str,
        now: DateTime<Utc>,
        inspect: impl FnOnce(&str, &str) -> Option<T>,
    ) -> Result<Option<(BookmarkTransaction, T)>, StoreError> {
        let _lock = self.thread_lock()?;
        let mut input = BookmarkInput::summary(BookmarkSource::Manual, summary);
        input.generation = Some(
            self.thread_profile(key)?
                .runtime
                .generation
                .checked_add(1)
                .ok_or_else(|| StoreError::Corrupt("thread generation exhausted".into()))?,
        );
        let (bookmark, previous) = self.build_bookmark(key, input, now)?;
        let Some(packet) = inspect(
            &bookmark.summary,
            &render::render_restore_prompt(&bookmark, None),
        ) else {
            return Ok(None);
        };
        let tx = self.publish_bookmark(key, bookmark, previous, false, default_bookmark_writer)?;
        Ok(Some((tx, packet)))
    }

    /// A separate writer may have saved a newer bookmark during the MCP call.
    fn verify_t3_snapshot(
        &self,
        key: &ThreadKey,
        digest: &str,
    ) -> Result<ThreadBookmark, StoreError> {
        self.load_bookmark_locked(key)?
            .map(|v| v.bookmark)
            .filter(|b| b.content_sha256 == digest)
            .ok_or(StoreError::HistoryChanged)
    }

    pub(crate) fn rollback_t3_snapshot(
        &self,
        key: &ThreadKey,
        tx: BookmarkTransaction,
    ) -> Result<(), StoreError> {
        let _lock = self.thread_lock()?;
        self.verify_t3_snapshot(key, &tx.verified.bookmark.content_sha256)?;
        tx.rollback()
    }

    /// Neither a queued run nor a lost receipt proves that the new context started.
    pub(crate) fn retain_t3_submission(
        &self,
        key: &ThreadKey,
        digest: Option<&str>,
        queued: Option<String>,
        prior_bookmark_sha256: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let _lock = self.thread_lock()?;
        let staged = match digest {
            Some(sha) => match self.verify_t3_snapshot(key, sha) {
                Ok(_) => Some(sha),
                // A concurrent save already superseded this queued snapshot.
                Err(StoreError::HistoryChanged) if queued.is_some() => None,
                Err(err) => return Err(err),
            },
            None => None,
        };
        self.edit_profile_locked(key, now, |p| {
            if let Some(sha) = staged {
                p.runtime.last_bookmark = Some(now);
                p.runtime.last_bookmark_sha = Some(sha.to_owned());
                p.runtime.last_bookmark_warning = None;
            }
            p.pending_t3_context = queued.map(|run_id| crate::threads::profile::PendingT3Context {
                run_id,
                bookmark_sha256: digest.map(str::to_owned),
                prior_bookmark_sha256,
            });
            Ok(())
        })?;
        Ok(())
    }

    /// A manual save may have superseded either action since submission. Keep
    /// the run fenced until its projection settles, then retire just its receipt.
    pub(crate) fn reconcile_t3_submission(
        &self,
        key: &ThreadKey,
        run_id: &str,
        started: bool,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let _lock = self.thread_lock()?;
        let profile = self.thread_profile(key)?;
        let Some(pending) = profile.pending_t3_context.filter(|p| p.run_id == run_id) else {
            return Ok(());
        };
        if started
            && self.confirm_t3_clear_locked(
                key,
                pending.bookmark_sha256.as_deref(),
                pending.prior_bookmark_sha256.as_deref(),
                now,
            )?
        {
            return Ok(());
        }
        self.edit_profile_locked(key, now, |p| {
            p.pending_t3_context = None;
            Ok(())
        })?;
        Ok(())
    }

    pub(crate) fn confirm_t3_clear(
        &self,
        key: &ThreadKey,
        restore: Option<&str>,
        prior: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let _lock = self.thread_lock()?;
        self.confirm_t3_clear_locked(key, restore, prior, now)?
            .then_some(())
            .ok_or(StoreError::HistoryChanged)
    }

    /// False means the verified bookmark was superseded while T3 was starting.
    fn confirm_t3_clear_locked(
        &self,
        key: &ThreadKey,
        restore: Option<&str>,
        prior: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<bool, StoreError> {
        let current = self.load_bookmark_locked(key)?;
        if current.as_ref().map(|v| v.bookmark.content_sha256.as_str()) != restore.or(prior) {
            return Ok(false);
        }
        if let Some(v) = current.filter(|_| restore.is_some()) {
            self.record_clear_locked(key, now, &v.bookmark, true, None)?;
        } else {
            self.reset_bookmark_locked(key, now)?;
        }
        Ok(true)
    }

    /// No active transcript to move past. Verify the empty boundary and replace
    /// only an unconsumed bookmark, without inventing a first transcript turn.
    pub(crate) fn clear_pending_bookmark(
        &self,
        thread: &crate::threads::ThreadRecord,
        now: DateTime<Utc>,
    ) -> Result<bool, StoreError> {
        let key = ThreadKey::parse(&thread.id)?;
        let _lock = self.thread_lock()?;
        let current = self.load_thread(&thread.id, &self.thread_path(&thread.id)?)?;
        if current.created_at != thread.created_at
            || current.archived
            || !current.verified_history()?.0.is_empty()
            || self.has_busy_delegates(&current)
        {
            return Err(StoreError::HistoryChanged);
        }
        let (profile, bookmark) = self.load_bookmark_with_profile_locked(&key)?;
        if !bookmark_restore_state(&profile, bookmark.as_ref()).needs_restore {
            return Ok(false);
        }
        self.reset_bookmark_locked(&key, now)?;
        Ok(true)
    }

    fn reset_bookmark_locked(&self, key: &ThreadKey, now: DateTime<Utc>) -> Result<(), StoreError> {
        let marker = crate::threads::ThreadRecord::reset_marker();
        let input = BookmarkInput::summary(BookmarkSource::Manual, &marker);
        let tx = self.stage_clear_bookmark(key, 0, input, now, default_bookmark_writer)?;
        if let Err(err) =
            self.record_clear_locked(key, now, &tx.verified.bookmark, false, tx.warning.clone())
        {
            tx.rollback()?;
            return Err(err);
        }
        Ok(())
    }

    fn record_clear_locked(
        &self,
        key: &ThreadKey,
        now: DateTime<Utc>,
        bookmark: &ThreadBookmark,
        restored: bool,
        warning: Option<String>,
    ) -> Result<(), StoreError> {
        self.edit_profile_locked(key, now, |p| {
            p.pending_t3_context = None;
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
            p.runtime.last_bookmark_warning = warning;
            p.runtime.last_clear_blocked_reason = None;
            Ok(())
        })?;
        Ok(())
    }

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
        let optional = input.source == BookmarkSource::AutoClear || key.as_str().starts_with("t3:");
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
        if let Err(err) =
            store.record_clear_locked(key, now, &self.verified.bookmark, restored, self.warning)
        {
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
