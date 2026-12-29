//! Profile reads never create state. All edits share the existing sessions writer lock.
#![forbid(unsafe_code)]

use super::{StoreError, ThreadKey, ThreadStore, model::SESSIONS_DIR, parse_strict_record};
use crate::{context_policy::ContextPolicy, storage};
use chrono::{DateTime, Utc};
pub use fw_contract::thread_profile::{
    ThreadBindings, ThreadOverrides, ThreadProfilePatch, TokenSource,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io,
    path::{Component, Path, PathBuf},
};

const SCHEMA_VERSION: u32 = 1;
const MAX_PROFILE_BYTES: usize = 64 * 1024;
/// Rebuild the same eligible prefix without storing transcript content in the profile.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Projection {
    pub entries: usize,
    pub handoff_id: Option<String>,
    pub summarized: bool,
}

pub(crate) struct CompactSnapshotRequest {
    pub require_verified: bool,
    pub input: Option<super::bookmark::BookmarkInput>,
}

pub type ThreadRuntime = fw_contract::thread_profile::ThreadRuntime<DateTime<Utc>>;

/// A dropped run or lost receipt must not hold a thread forever.
const PENDING_T3_EXPIRY_SECS: i64 = 15 * 60;

/// A T3 submission whose start is not yet proven. Without `run_id`, no receipt
/// arrived for the clean reset sent after `lost_after`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingT3Context {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub bookmark_sha256: Option<String>,
    // A clean turn stages no snapshot. Bind it to the bookmark it may replace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_bookmark_sha256: Option<String>,
    /// Newest message before a clean reset with no receipt. A later queued
    /// retry keeps it, because the earlier turn may still have started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lost_after: Option<String>,
    #[serde(default)]
    pub recorded_at: DateTime<Utc>,
}

impl PendingT3Context {
    /// A clock that moved backwards also expires, so it cannot extend the hold.
    pub(crate) fn expired(&self, now: DateTime<Utc>) -> bool {
        !(0..PENDING_T3_EXPIRY_SECS)
            .contains(&now.signed_duration_since(self.recorded_at).num_seconds())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadProfile {
    pub schema_version: u32,
    pub revision: u64,
    pub thread_key: String,
    pub updated_at: Option<DateTime<Utc>>,
    pub overrides: ThreadOverrides,
    pub bindings: ThreadBindings,
    pub runtime: ThreadRuntime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pending_t3_context: Option<PendingT3Context>,
    /// Run that began the current clean T3 context. Later replies are exportable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) t3_reset_run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) projection: Option<Projection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    projection_user: Option<String>,
}

impl ThreadProfile {
    fn inherited(key: &ThreadKey) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            revision: 0,
            thread_key: key.as_str().into(),
            updated_at: None,
            overrides: ThreadOverrides::default(),
            bindings: ThreadBindings::default(),
            runtime: ThreadRuntime::default(),
            pending_t3_context: None,
            t3_reset_run: None,
            projection: None,
            projection_user: None,
        }
    }

    /// The context saved in this bookmark may already have been cleared.
    pub(crate) fn may_have_reset(&self, sha: Option<&str>) -> bool {
        self.pending_t3_context.as_ref().is_some_and(|p| {
            p.lost_after.is_some() && p.prior_bookmark_sha256.as_deref() == sha
        })
    }

    fn has_threshold_overrides(&self) -> bool {
        let o = &self.overrides;
        o.auto_compact_threshold_pct.is_some()
            || o.auto_clear_threshold_pct.is_some()
            || o.auto_compact_threshold_tokens.is_some()
            || o.auto_clear_threshold_tokens.is_some()
    }

    pub fn reset_overrides(&mut self) {
        self.overrides = ThreadOverrides::default();
    }

    fn validate(&self) -> Result<(), StoreError> {
        if let Some(id) = &self.bindings.project_id {
            super::validate_project_id(id)?;
        }
        for path in [&self.bindings.workspace_root, &self.bindings.worktree_path]
            .into_iter()
            .flatten()
        {
            validate_local_path(path).map_err(invalid)?;
        }
        if self
            .runtime
            .observed_context_pct
            .is_some_and(|pct| pct > 100)
        {
            return Err(invalid("invalid context percentage"));
        }
        Ok(())
    }

    pub fn worktree_missing(&self) -> bool {
        self.bindings.worktree_path.as_deref().is_some_and(|raw| {
            validate_local_path(raw).is_err()
                || storage::verify_dir_no_reparse(Path::new(raw)).is_err()
                || !Path::new(raw).is_dir()
        })
    }
}

fn invalid(message: &str) -> StoreError {
    StoreError::InvalidInput(message.into())
}

#[derive(Debug, Serialize)]
pub struct EffectivePolicy {
    pub effective_policy: ContextPolicy,
    pub overridden_fields: Vec<&'static str>,
}

pub fn effective_policy(
    global: &ContextPolicy,
    profile: Option<&ThreadProfile>,
) -> EffectivePolicy {
    let mut effective_policy = global.clone();
    let mut overridden_fields = Vec::new();
    if let Some(profile) = profile {
        macro_rules! apply {
            ($($field:ident),+) => {
                $(if let Some(value) = &profile.overrides.$field {
                    effective_policy.$field = value.clone().into();
                    overridden_fields.push(stringify!($field));
                })+
            };
        }
        apply!(
            auto_compact_enabled,
            auto_compact_threshold_pct,
            auto_compact_threshold_tokens,
            compact_rearm_pct,
            auto_clear_enabled,
            auto_clear_trigger,
            auto_clear_threshold_pct,
            auto_clear_threshold_tokens,
            auto_bookmark_enabled,
            auto_restore_enabled,
            custom_bookmark_md_path
        );
        // Saved overrides survive temporary locks, but cannot change the
        // effective value or appear as active overrides while locked.
        if let Some(value) = global.managed_auto_clear {
            effective_policy.auto_clear_enabled = value;
            overridden_fields.retain(|name| *name != "auto_clear_enabled");
        }
        if let Some(value) = global.managed_auto_restore {
            effective_policy.auto_restore_enabled = value;
            overridden_fields.retain(|name| *name != "auto_restore_enabled");
        }
        // A narrower thread override may invalidate inherited watermarks. Never
        // repair conflicting values explicitly supplied by the thread itself.
        let o = &profile.overrides;
        let p = &mut effective_policy;
        if let Some(pct) = o.auto_compact_threshold_pct {
            if o.compact_rearm_pct.is_none() {
                p.compact_rearm_pct = p.compact_rearm_pct.map(|n| n.min(pct.saturating_sub(1)));
            }
            if o.auto_clear_threshold_pct.is_none() {
                p.auto_clear_threshold_pct = p.auto_clear_threshold_pct.filter(|&n| n < pct);
            }
        }
        if let Some(tokens) = o.auto_compact_threshold_tokens
            && o.auto_clear_threshold_tokens.is_none()
        {
            p.auto_clear_threshold_tokens = p.auto_clear_threshold_tokens.filter(|&n| {
                n.saturating_add(crate::context_policy::MIN_CLEAR_COMPACT_HEADROOM_TOKENS) <= tokens
            });
        }
    }
    EffectivePolicy {
        effective_policy,
        overridden_fields,
    }
}

// Lowercase ASCII SHA-256 digests of blocked private path components so runtime
// blocking is preserved without keeping plaintext folder names in OSS source.
const BLOCKED_COMPONENT_SHA256: [[u8; 32]; 4] = [
    [
        0xbe, 0x06, 0x06, 0xd0, 0x50, 0x71, 0x8e, 0x22, 0xda, 0x60, 0x0d, 0x5e, 0xbd, 0x66,
        0x7f, 0x76, 0x3d, 0xfa, 0xda, 0x02, 0xdb, 0x28, 0x7c, 0xd2, 0x63, 0xea, 0x2c, 0x87,
        0xee, 0x94, 0xfd, 0x89,
    ],
    [
        0x17, 0xd2, 0x20, 0x7f, 0x77, 0xce, 0x8b, 0x88, 0x24, 0xce, 0xff, 0xe5, 0x68, 0xe3,
        0x49, 0x48, 0xd6, 0xfc, 0xc0, 0xf0, 0x8d, 0xcc, 0x73, 0xa7, 0x9b, 0x29, 0xa4, 0x08,
        0x28, 0xad, 0xbf, 0xdd,
    ],
    [
        0xf0, 0xe4, 0xc2, 0xf7, 0x6c, 0x58, 0x91, 0x6e, 0xc2, 0x58, 0xf2, 0x46, 0x85, 0x1b,
        0xea, 0x09, 0x1d, 0x14, 0xd4, 0x24, 0x7a, 0x2f, 0xc3, 0xe1, 0x86, 0x94, 0x46, 0x1b,
        0x18, 0x16, 0xe1, 0x3b,
    ],
    [
        0xd9, 0x29, 0x8a, 0x10, 0xd1, 0xb0, 0x73, 0x58, 0x37, 0xdc, 0x4b, 0xd8, 0x5d, 0xac,
        0x64, 0x1b, 0x0f, 0x3c, 0xef, 0x27, 0xa4, 0x7e, 0x5d, 0x53, 0xa5, 0x4f, 0x2f, 0x3f,
        0x5b, 0x2f, 0xcf, 0xfa,
    ],
];

fn component_sha256_ascii_lower(name: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64];
    let bytes = name.as_bytes();
    let mut offset = 0;
    while offset < bytes.len() {
        let chunk_len = (bytes.len() - offset).min(buf.len());
        for i in 0..chunk_len {
            buf[i] = bytes[offset + i].to_ascii_lowercase();
        }
        hasher.update(&buf[..chunk_len]);
        offset += chunk_len;
    }
    hasher.finalize().into()
}

fn is_blocked_component_in(name: &str, blocked_digests: &[[u8; 32]]) -> bool {
    blocked_digests.contains(&component_sha256_ascii_lower(name))
}

fn is_blocked_path_component(name: &str) -> bool {
    is_blocked_component_in(name, &BLOCKED_COMPONENT_SHA256)
}

// Check the full spelling before any filesystem probe. Reject device namespaces,
// alternate streams, DOS short-name aliases and ambiguous trailing separators.
pub(super) fn validate_local_path(raw: &str) -> Result<(), &'static str> {
    let path = Path::new(raw);
    let error = "unsafe local path";
    if !path.is_absolute()
        || raw.chars().any(char::is_control)
        || raw.starts_with("//")
        || raw.contains('\\') && !cfg!(windows)
    {
        return Err(error);
    }
    for component in path.components() {
        match component {
            Component::RootDir => (),
            Component::Prefix(p) if matches!(p.kind(), std::path::Prefix::Disk(_)) => (),
            Component::Normal(part) => {
                let name = part.to_str().ok_or(error)?;
                let base = name.split('.').next().unwrap_or_default().trim_end();
                if name.ends_with([' ', '.'])
                    || name.contains([':', '~'])
                    || is_blocked_path_component(name)
                    || super::model::WINDOWS_RESERVED_NAMES
                        .iter()
                        .any(|reserved| base.eq_ignore_ascii_case(reserved))
                {
                    return Err(error);
                }
            }
            _ => return Err(error),
        }
    }
    Ok(())
}

pub(crate) fn validate_bookmark_path_syntax(raw: &str) -> Result<(), &'static str> {
    validate_local_path(raw)?;
    let path = Path::new(raw);
    let error = "expected a safe absolute .md file";
    if !raw.ends_with(".md")
        || path.extension().is_none()
        || path.file_name().is_some_and(|name| {
            ["AGENTS.md", "CLAUDE.md", "GEMINI.md"]
                .iter()
                .any(|blocked| name.eq_ignore_ascii_case(blocked))
        })
    {
        return Err(error);
    }
    Ok(())
}

pub fn validate_bookmark_path(raw: &str) -> Result<(), &'static str> {
    validate_bookmark_path_syntax(raw)?;
    let path = Path::new(raw);
    let error = "expected a safe absolute .md file";
    storage::verify_parent_no_reparse(path).map_err(|_| error)?;
    storage::regular_exists_no_follow(path).map_err(|_| error)?;
    Ok(())
}

impl ThreadStore {
    pub(crate) fn thread_context_policy(&self, id: &str) -> Result<ContextPolicy, StoreError> {
        let profile = self.thread_profile(&ThreadKey::parse(id)?)?;
        Ok(effective_policy(&self.context_policy()?, Some(&profile)).effective_policy)
    }

    fn profile_path(&self, key: &ThreadKey) -> PathBuf {
        self.state_dir()
            .join(SESSIONS_DIR)
            .join("profiles")
            .join(format!("{}.json", key.storage_key()))
    }

    /// Revision zero is a virtual profile. Never treat a corrupt record as absent.
    pub fn thread_profile(&self, key: &ThreadKey) -> Result<ThreadProfile, StoreError> {
        let path = self.profile_path(key);
        storage::verify_parent_no_reparse(&path)?;
        if !storage::regular_exists_no_follow(&path)? {
            return Ok(ThreadProfile::inherited(key));
        }
        let mut profile = Self::read_saved_profile(&path)?;
        if profile.thread_key != key.as_str() {
            return Err(StoreError::Corrupt("invalid thread profile envelope".into()));
        }
        if profile.has_threshold_overrides() {
            let (global, legacy) = self
                .saved_context_policy()
                .unwrap_or_else(|_| (ContextPolicy::default(), true));
            if legacy {
                crate::context_policy::migrate_legacy_overrides(&mut profile.overrides, &global);
            }
        }
        Ok(profile)
    }

    fn read_saved_profile(path: &Path) -> Result<ThreadProfile, StoreError> {
        let bytes = storage::read(path, MAX_PROFILE_BYTES)?;
        let profile: ThreadProfile = parse_strict_record(&bytes, MAX_PROFILE_BYTES)?;
        if profile.schema_version != SCHEMA_VERSION
            || profile.revision == 0
            || profile.updated_at.is_none()
        {
            return Err(StoreError::Corrupt(
                "invalid thread profile envelope".into(),
            ));
        }
        profile
            .validate()
            .map_err(|e| StoreError::Corrupt(e.to_string()))?;
        Ok(profile)
    }

    /// Upgrade every saved thread override against the first v3 global policy. Call with the
    /// thread lock held. Unreadable profiles are left as they are and keep failing closed.
    pub(super) fn persist_legacy_override_migrations(
        &self,
        global: &ContextPolicy,
    ) -> Result<(), StoreError> {
        let dir = self.state_dir().join(SESSIONS_DIR).join("profiles");
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err.into()),
        };
        storage::verify_dir_no_reparse(&dir)?;
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Ok(mut profile) = Self::read_saved_profile(&path) else {
                continue;
            };
            if !ThreadKey::parse(&profile.thread_key)
                .is_ok_and(|key| self.profile_path(&key) == path)
                || !crate::context_policy::migrate_legacy_overrides(&mut profile.overrides, global)
            {
                continue;
            }
            // Keep `updated_at`: it dates the observed token count, which has not changed.
            profile.revision = profile
                .revision
                .checked_add(1)
                .ok_or_else(|| StoreError::Corrupt("profile revision exhausted".into()))?;
            let bytes = serde_json::to_vec(&profile).map_err(io::Error::other)?;
            if bytes.len() > MAX_PROFILE_BYTES {
                return Err(invalid("profile too large"));
            }
            storage::atomic_private(&path, &bytes)?;
        }
        Ok(())
    }

    fn edit_profile(
        &self,
        key: &ThreadKey,
        now: DateTime<Utc>,
        edit: impl FnOnce(&mut ThreadProfile) -> Result<(), StoreError>,
    ) -> Result<ThreadProfile, StoreError> {
        let _guard = self.thread_lock()?;
        self.edit_profile_locked(key, now, edit)
    }

    pub(super) fn edit_profile_locked(
        &self,
        key: &ThreadKey,
        now: DateTime<Utc>,
        edit: impl FnOnce(&mut ThreadProfile) -> Result<(), StoreError>,
    ) -> Result<ThreadProfile, StoreError> {
        let mut profile = self.thread_profile(key)?;
        edit(&mut profile)?;
        if profile.runtime.hysteresis_armed {
            profile.projection = None;
        }
        profile.validate()?;
        profile.revision = profile
            .revision
            .checked_add(1)
            .ok_or_else(|| StoreError::Corrupt("profile revision exhausted".into()))?;
        profile.updated_at = Some(now);
        let bytes = serde_json::to_vec(&profile).map_err(io::Error::other)?;
        if bytes.len() > MAX_PROFILE_BYTES {
            return Err(invalid("profile too large"));
        }
        let path = self.profile_path(key);
        storage::ensure_dir_no_reparse(path.parent().expect("profile directory"))?;
        #[cfg(test)]
        if self.fail_profile_write {
            return Err(io::Error::other("injected profile write failure").into());
        }
        storage::atomic_private(&path, &bytes)?;
        Ok(profile)
    }

    pub fn patch_thread_profile(
        &self,
        key: &ThreadKey,
        patch: ThreadProfilePatch,
        now: DateTime<Utc>,
    ) -> Result<ThreadProfile, StoreError> {
        if patch.overrides.is_none() && patch.bindings.is_none() {
            return Err(invalid("empty profile patch"));
        }
        self.edit_profile(key, now, |profile| {
            let global = self.context_policy()?;
            match patch.overrides {
                Some(Some(fields)) => {
                    for (requested, locked) in [
                        (fields.auto_clear_enabled, global.managed_auto_clear),
                        (fields.auto_restore_enabled, global.managed_auto_restore),
                    ] {
                        if let (Some(Some(value)), Some(required)) = (requested, locked)
                            && value != required
                        {
                            return Err(invalid("managed_setting_locked"));
                        }
                    }
                    if let Some(Some(path)) = &fields.custom_bookmark_md_path {
                        validate_bookmark_path(path).map_err(invalid)?;
                    }
                    profile.overrides.apply(fields);
                }
                Some(None) => profile.reset_overrides(),
                None => (),
            }
            match patch.bindings {
                Some(Some(fields)) => profile.bindings.apply(fields),
                Some(None) => profile.bindings = ThreadBindings::default(),
                None => (),
            }
            effective_policy(&global, Some(profile))
                .effective_policy
                .validate_persisted()
                .map_err(invalid)
        })
    }

    /// Commit a projection only against the same policy, generation and transcript.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_projection(
        &self,
        id: &str,
        revision: u64,
        global: &ContextPolicy,
        tail: Option<&str>,
        compact: Option<Projection>,
        restore_sha: Option<String>,
        defer_restore: bool,
        rearm: bool,
        user_turn: Option<super::ThreadMessage>,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        self.commit_projection_with_alert(
            id,
            revision,
            global,
            tail,
            compact,
            restore_sha,
            defer_restore,
            rearm,
            user_turn,
            None,
            None,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_projection_with_alert(
        &self,
        id: &str,
        revision: u64,
        global: &ContextPolicy,
        tail: Option<&str>,
        compact: Option<Projection>,
        restore_sha: Option<String>,
        defer_restore: bool,
        rearm: bool,
        user_turn: Option<super::ThreadMessage>,
        mut snapshot_alert: Option<String>,
        compact_snapshot: Option<CompactSnapshotRequest>,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let key = ThreadKey::parse(id)?;
        let _guard = self.thread_lock()?;
        let profile = self.thread_profile(&key)?;
        let thread = self.load_thread(id, &self.thread_path(id)?)?;
        if profile.revision != revision
            || self.context_policy()? != *global
            || thread.archived
            || thread.messages.last().map(|m| m.id.as_str()) != tail
        {
            return Err(StoreError::HistoryChanged);
        }
        if let Some(sha) = &restore_sha {
            let current = self
                .load_bookmark_locked(&key)?
                .map(|v| v.bookmark.content_sha256);
            if current.as_deref() != Some(sha.as_str())
                || profile.runtime.last_restore_sha.as_deref() == Some(sha.as_str())
            {
                return Err(StoreError::HistoryChanged);
            }
        }
        let commit_sha = restore_sha.filter(|_| !defer_restore);
        // A native restore-only preflight validates the snapshot and pending
        // digest without advancing the profile revision before transport succeeds.
        if user_turn.is_none()
            && compact.is_none()
            && snapshot_alert.is_none()
            && !rearm
            && commit_sha.is_none()
        {
            return Ok(());
        }
        let mut staged_bookmark = None;
        let mut reused_snapshot: Option<(DateTime<Utc>, String)> = None;
        if compact.is_some()
            && let Some(req) = compact_snapshot
            && req.require_verified
        {
            reused_snapshot = profile.runtime.last_bookmark.and_then(|bm_at| {
                let sha = profile.runtime.last_bookmark_sha.as_deref()?;
                let age = now.signed_duration_since(bm_at).num_seconds();
                if !(0..=fw_core::context_precedence::SNAPSHOT_AND_RECEIPT_WINDOW_SECS)
                    .contains(&age)
                {
                    return None;
                }
                let on_disk = self.load_bookmark_locked(&key).ok().flatten()?;
                (on_disk.bookmark.content_sha256 == sha && !on_disk.is_context_reset())
                    .then(|| (bm_at, sha.to_owned()))
            });
            if reused_snapshot.is_none() {
                // Preserve a real handoff even outside the reuse window. A clean
                // boundary contains no context and cannot serve as a snapshot.
                reused_snapshot = self
                    .load_bookmark_locked(&key)
                    .ok()
                    .flatten()
                    .filter(|v| {
                        v.bookmark.source != super::bookmark::BookmarkSource::AutoCompact
                            && !v.is_context_reset()
                    })
                    .map(|v| (now, v.bookmark.content_sha256));
            }
            if reused_snapshot.is_none() {
                match req.input {
                    Some(bm_input) => match self.stage_bookmark(
                        &key,
                        bm_input,
                        now,
                        true,
                        super::bookmark::default_bookmark_writer,
                    ) {
                        Ok(tx) => staged_bookmark = Some(tx),
                        Err(err) => {
                            eprintln!(
                                "warning: compacting thread {id} at backstop after snapshot verification failed ({err}); falling back with snapshot_failed_backstop_alert"
                            );
                            snapshot_alert = Some("snapshot_failed_backstop_alert".to_owned());
                        }
                    },
                    None => {
                        eprintln!(
                            "warning: compacting thread {id} at backstop without snapshot source; falling back with snapshot_failed_backstop_alert"
                        );
                        snapshot_alert = Some("snapshot_failed_backstop_alert".to_owned());
                    }
                }
            }
        }
        let staged_receipt = staged_bookmark
            .as_ref()
            .map(|tx| (tx.verified.bookmark.content_sha256.clone(), tx.warning.clone()));
        let user_id = user_turn.as_ref().map(|user| user.id.clone());
        let publish = || {
            self.edit_profile_locked(&key, now, |p| {
                if let Some(user_id) = user_id {
                    p.projection_user = Some(user_id);
                }
                if let Some(sha) = commit_sha {
                    p.runtime.last_restore_sha = Some(sha.clone());
                    p.runtime.restored_bookmark_sha = Some(sha);
                    p.runtime.last_restore = Some(now);
                }
                if compact.is_some() || rearm {
                    p.runtime.hysteresis_armed = compact.is_none();
                }
                if let Some(projection) = compact {
                    p.projection = Some(projection);
                    p.runtime.last_compact = Some(now);
                    p.runtime.prior_compactions = p.runtime.prior_compactions.saturating_add(1);
                    if let Some((sha, warning)) = staged_receipt {
                        p.runtime.last_bookmark = Some(now);
                        p.runtime.last_bookmark_sha = Some(sha.clone());
                        p.runtime.last_compact_snapshot = Some(now);
                        p.runtime.last_compact_snapshot_sha = Some(sha);
                        p.runtime.last_bookmark_warning = warning;
                    } else if let Some((bm_at, bm_sha)) = reused_snapshot {
                        p.runtime.last_compact_snapshot = Some(bm_at);
                        p.runtime.last_compact_snapshot_sha = Some(bm_sha);
                        if snapshot_alert.is_none() {
                            p.runtime.last_bookmark_warning = None;
                        }
                    } else {
                        p.runtime.last_compact_snapshot = None;
                        p.runtime.last_compact_snapshot_sha = None;
                    }
                }
                if let Some(alert) = snapshot_alert {
                    p.runtime.last_bookmark_warning = Some(alert);
                }
                Ok(())
            })
            .map(|_| ())
        };
        let outcome = if let Some(user) = user_turn {
            self.append_with_profile_locked(id, user, None, Some(publish))
                .map(|_| ())
        } else {
            publish()
        };
        if let Err(err) = outcome {
            if let Some(tx) = staged_bookmark {
                let _ = tx.rollback();
            }
            return Err(err);
        }
        Ok(())
    }

    pub(super) fn projection_committed(&self, id: &str, user: &str) -> Result<bool, StoreError> {
        let profile = self.thread_profile(&ThreadKey::parse(id)?)?;
        Ok(profile.projection_user.as_deref() == Some(user))
    }

    /// A complete line beyond the metadata count normally survives a crash. A
    /// paired user line needs its profile receipt too. Never truncate older rows.
    pub(super) fn rollback_orphan_projection(
        &self,
        thread: &mut super::ThreadRecord,
        last_start: u64,
    ) -> Result<bool, StoreError> {
        let Some(user) = thread.messages.last().filter(|m| m.role == "user") else {
            return Ok(false);
        };
        let pending = self.projection_pending_path(&thread.id);
        if !storage::regular_exists_no_follow(&pending)?
            || storage::read(&pending, super::model::MAX_ID_LEN)? != user.id.as_bytes()
        {
            return Ok(false);
        }
        let orphan = !self.projection_committed(&thread.id, &user.id)?;
        if orphan {
            let (log, _) = self.open_message_log(
                &self.messages_path(&thread.id),
                std::fs::OpenOptions::new().write(true),
            )?;
            log.set_len(last_start)?;
            log.sync_all()?;
            thread.messages.pop();
            if let Some(last) = thread.messages.last() {
                thread.updated_at.clone_from(&last.created_at);
            }
        }
        storage::remove_if_present(&pending)?;
        Ok(orphan)
    }

    pub(super) fn projection_pending_path(&self, id: &str) -> PathBuf {
        self.threads_dir.join(format!("{id}.projection-pending"))
    }

    /// A crash can leave an already applied receipt in the takeover outbox.
    /// Avoid advancing the revision or restore time on replay.
    pub(crate) fn reconcile_takeover(
        &self,
        id: &str,
        receipt: Option<(&str, u64)>,
        excluded: bool,
    ) -> Result<(), StoreError> {
        let key = ThreadKey::parse(&format!("t3:{id}"))?;
        let _guard = self.thread_lock()?;
        let current = self.thread_profile(&key)?;
        let missing = receipt.filter(|(sha, _)| {
            current.runtime.restored_bookmark_sha.as_deref() != Some(*sha)
        });
        if missing.is_none() && (!excluded || current.bindings.ml_claude_excluded == Some(true)) {
            return Ok(());
        }
        let now = Utc::now();
        self.edit_profile_locked(&key, now, |profile| {
            if excluded {
                profile.bindings.ml_claude_excluded = Some(true);
            }
            if let Some((sha, generation)) = missing {
                let runtime = &mut profile.runtime;
                runtime.generation = generation;
                runtime.last_restore = Some(now);
                runtime.last_restore_sha = Some(sha.to_owned());
                runtime.restored_bookmark_sha = Some(sha.to_owned());
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Only the daemon can edit lifecycle receipts. Read-modify-write under the
    /// same lock as PATCH so a concurrent settings change cannot be lost.
    pub fn update_thread_runtime(
        &self,
        key: &ThreadKey,
        now: DateTime<Utc>,
        edit: impl FnOnce(&mut ThreadRuntime),
    ) -> Result<ThreadProfile, StoreError> {
        self.edit_profile(key, now, |profile| {
            // Global defaults can drift after PATCH. Receipts never change settings.
            edit(&mut profile.runtime);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[test]
fn blocked_path_component_digest_matches_case_insensitively() {
    let synthetic_digest: [u8; 32] = Sha256::digest(b"synth-blocked-folder").into();
    assert!(is_blocked_component_in("synth-blocked-folder", &[synthetic_digest]));
    assert!(is_blocked_component_in("SYNTH-BLOCKED-FOLDER", &[synthetic_digest]));
    assert!(!is_blocked_component_in("safe-folder", &[synthetic_digest]));
    assert!(!is_blocked_path_component("workspace"));
}
