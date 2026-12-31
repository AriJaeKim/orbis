use super::*;
use crate::threads::profile::PendingT3Context;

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
        self.recover_v3_upgrade_locked()?;
        let (bookmark, previous) = self.build_t3_snapshot(key, summary, now)?;
        let Some(packet) = inspect(
            &bookmark.summary,
            &render::render_restore_prompt(&bookmark, None),
        ) else {
            return Ok(None);
        };
        let tx = self.publish_bookmark(key, bookmark, previous, false, default_bookmark_writer)?;
        Ok(Some((tx, packet)))
    }

    fn build_t3_snapshot(
        &self,
        key: &ThreadKey,
        summary: &str,
        now: DateTime<Utc>,
    ) -> Result<(ThreadBookmark, bool), StoreError> {
        let mut input = BookmarkInput::summary(BookmarkSource::Manual, summary);
        input.generation = Some(
            self.thread_profile(key)?
                .runtime
                .generation
                .checked_add(1)
                .ok_or_else(|| StoreError::Corrupt("thread generation exhausted".into()))?,
        );
        self.build_bookmark(key, input, now)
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

    /// Record a clean reset before sending it. A crash or lost receipt then leaves
    /// durable evidence that the prior bookmark may describe a cleared context.
    pub(crate) fn begin_t3_reset(
        &self,
        key: &ThreadKey,
        prior: Option<&str>,
        source: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<PendingT3Context>, StoreError> {
        let _lock = self.thread_lock()?;
        let mut previous = None;
        self.edit_profile_locked(key, now, |p| {
            previous = p.pending_t3_context.take();
            let (lost_after, reset_attempts) =
                PendingT3Context::next_reset(previous.as_ref(), source);
            p.pending_t3_context = Some(PendingT3Context {
                run_id: None,
                bookmark_sha256: None,
                deferred_summary: None,
                prior_bookmark_sha256: prior.map(str::to_owned),
                lost_after: Some(lost_after),
                reset_attempts,
                recorded_at: now,
            });
            Ok(())
        })?;
        Ok(previous)
    }

    /// T3 refused the turn, so only the state from before this attempt applies.
    pub(crate) fn cancel_t3_reset(
        &self,
        key: &ThreadKey,
        previous: Option<PendingT3Context>,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let _lock = self.thread_lock()?;
        self.edit_profile_locked(key, now, |p| {
            p.pending_t3_context = previous;
            Ok(())
        })?;
        Ok(())
    }

    /// Neither a queued run nor a lost receipt proves that the new context started.
    pub(crate) fn retain_t3_submission(
        &self,
        key: &ThreadKey,
        tx: Option<BookmarkTransaction>,
        queued_run: Option<&str>,
        source: &str,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let _lock = self.thread_lock()?;
        let digest = tx
            .as_ref()
            .map(|t| t.verified.bookmark.content_sha256.clone());
        let mut deferred_summary = None;
        let mut prior = None;
        let staged = match tx {
            Some(tx) => match self.verify_t3_snapshot(key, &tx.verified.bookmark.content_sha256) {
                Ok(bookmark) if queued_run.is_some() => {
                    // Keep the previous files active until this exact run starts.
                    tx.rollback()?;
                    prior = self
                        .load_bookmark_locked(key)?
                        .map(|v| v.bookmark.content_sha256);
                    deferred_summary = Some(bookmark.summary);
                    None
                }
                Ok(bookmark) => Some(bookmark.content_sha256),
                // A concurrent save already superseded this queued snapshot.
                Err(StoreError::HistoryChanged) if queued_run.is_some() => None,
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
            if let Some(sha) = digest {
                let previous = p
                    .pending_t3_context
                    .as_ref()
                    .filter(|_| p.may_have_reset(prior.as_deref()));
                let (lost_after, reset_attempts) = PendingT3Context::next_reset(previous, source);
                p.pending_t3_context = queued_run.map(|run| PendingT3Context {
                    run_id: Some(run.to_owned()),
                    bookmark_sha256: Some(sha),
                    deferred_summary,
                    prior_bookmark_sha256: prior,
                    lost_after: Some(lost_after),
                    reset_attempts,
                    recorded_at: now,
                });
            } else {
                // Attach the receipt to the exact boundary persisted before send.
                let pending = p
                    .pending_t3_context
                    .as_mut()
                    .filter(|p| {
                        p.run_id.is_none() && p.bookmark_sha256.is_none() && p.recorded_at == now
                    })
                    .ok_or(StoreError::HistoryChanged)?;
                pending.run_id = queued_run.map(str::to_owned);
            }
            Ok(())
        })?;
        Ok(())
    }

    /// A manual save may have superseded either action since submission. Settle
    /// only the inspected receipt. `started` identifies the run and its boundary.
    pub(crate) fn reconcile_t3_submission(
        &self,
        key: &ThreadKey,
        pending: &PendingT3Context,
        started: Option<(&str, DateTime<Utc>)>,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let _lock = self.thread_lock()?;
        self.recover_v3_upgrade_locked()?;
        if self.thread_profile(key)?.pending_t3_context.as_ref() != Some(pending) {
            return Ok(());
        }
        if let (Some(_), Some(summary)) = (started, &pending.deferred_summary) {
            let current = self.load_bookmark_locked(key)?;
            if current.as_ref().map(|v| &v.bookmark.content_sha256)
                == pending.prior_bookmark_sha256.as_ref()
            {
                let (bookmark, previous) =
                    self.build_t3_snapshot(key, summary, pending.recorded_at)?;
                if Some(&bookmark.content_sha256) != pending.bookmark_sha256.as_ref() {
                    return Err(StoreError::HistoryChanged);
                }
                let tx =
                    self.publish_bookmark(key, bookmark, previous, false, default_bookmark_writer)?;
                if let Err(err) =
                    self.record_clear_locked(key, now, &tx.verified.bookmark, true, None, None)
                {
                    tx.rollback()?;
                    return Err(err);
                }
                return Ok(());
            }
        } else if let Some(run) = started
            && self.confirm_t3_clear_locked(
                key,
                pending.bookmark_sha256.as_deref(),
                pending.prior_bookmark_sha256.as_deref(),
                run,
                now,
            )?
        {
            return Ok(());
        }
        self.edit_profile_locked(key, now, |p| {
            // Only a first-attempt cancellation settles the whole reset.
            p.pending_t3_context = (started.is_none()
                && pending.run_id.is_some()
                && pending.attempts() > 1)
                .then(|| PendingT3Context {
                    run_id: None,
                    deferred_summary: None,
                    bookmark_sha256: None,
                    reset_attempts: pending.attempts(),
                    ..pending.clone()
                });
            Ok(())
        })?;
        Ok(())
    }

    pub(crate) fn confirm_t3_clear(
        &self,
        key: &ThreadKey,
        restore: Option<&str>,
        prior: Option<&str>,
        run: &str,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let _lock = self.thread_lock()?;
        self.confirm_t3_clear_locked(key, restore, prior, (run, now), now)?
            .then_some(())
            .ok_or(StoreError::HistoryChanged)
    }

    /// False means the verified bookmark was superseded while T3 was starting.
    fn confirm_t3_clear_locked(
        &self,
        key: &ThreadKey,
        restore: Option<&str>,
        prior: Option<&str>,
        run: (&str, DateTime<Utc>),
        now: DateTime<Utc>,
    ) -> Result<bool, StoreError> {
        let current = self.load_bookmark_locked(key)?;
        if current.as_ref().map(|v| v.bookmark.content_sha256.as_str()) != restore.or(prior) {
            return Ok(false);
        }
        if let Some(v) = current.filter(|_| restore.is_some()) {
            self.record_clear_locked(key, now, &v.bookmark, true, None, None)?;
        } else {
            self.reset_bookmark_locked(key, now, Some(run))?;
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
        self.reset_bookmark_locked(&key, now, None)?;
        Ok(true)
    }

    fn reset_bookmark_locked(
        &self,
        key: &ThreadKey,
        now: DateTime<Utc>,
        t3_run: Option<(&str, DateTime<Utc>)>,
    ) -> Result<(), StoreError> {
        let marker = crate::threads::ThreadRecord::reset_marker();
        let input = BookmarkInput::summary(BookmarkSource::Manual, &marker);
        let saved_at = t3_run.map_or(now, |(_, boundary)| boundary);
        let tx = self.stage_clear_bookmark(key, 0, input, saved_at, default_bookmark_writer)?;
        let warning = tx.warning.clone();
        let run_id = t3_run.map(|(id, _)| id);
        if let Err(err) =
            self.record_clear_locked(key, now, &tx.verified.bookmark, false, warning, run_id)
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
        t3_run: Option<&str>,
    ) -> Result<(), StoreError> {
        self.edit_profile_locked(key, now, |p| {
            p.pending_t3_context = None;
            p.t3_reset_run = t3_run.map(str::to_owned);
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
        let bookmark = &self.verified.bookmark;
        if let Err(err) =
            store.record_clear_locked(key, now, bookmark, restored, self.warning, None)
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
