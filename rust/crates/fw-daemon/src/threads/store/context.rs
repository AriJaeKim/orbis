use super::{ContextPolicy, SESSIONS_DIR, StoreError, ThreadStore, io, read};
use crate::storage;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    io::Write,
    path::{Component, Path, PathBuf},
};

const V3_UPGRADE_JOURNAL_FILE: &str = "context-policy-v3-upgrade.journal.json";
const V3_UPGRADE_JOURNAL_SCHEMA: u8 = 1;
const MAX_V3_UPGRADE_JOURNAL_BYTES: usize = 8 * 1024 * 1024;
pub(super) const MAX_V3_UPGRADE_PROFILES: usize = 10_000;
const ENVELOPE_FIELDS: [&str; 2] = ["schema_version", "context_policy"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MigratedProfileSnapshot {
    pub(crate) file_name: String,
    pub(crate) before_bytes: Vec<u8>,
    pub(crate) after_bytes: Vec<u8>,
}

pub(in crate::threads) struct PreparedProfileMigration {
    pub(in crate::threads) file_name: String,
    pub(in crate::threads) before_bytes: Vec<u8>,
    pub(in crate::threads) contents: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum V3JournalKind {
    Upgrade,
    Rollback,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct V3UpgradeProfileEntry {
    file_name: String,
    preimage_sha256: String,
    contents: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct V3UpgradeJournal {
    schema_version: u8,
    kind: V3JournalKind,
    policy_preimage_sha256: Option<String>,
    policy_json: Option<String>,
    profiles: Vec<V3UpgradeProfileEntry>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum V3UpgradeFailAt {
    BeforeJournal,
    AfterJournal,
    AfterFirstProfile,
    BeforePolicy,
    AfterRollbackPolicy,
}

#[cfg(test)]
thread_local! {
    pub(crate) static V3_UPGRADE_FAIL_AT: std::cell::Cell<Option<V3UpgradeFailAt>> =
        const { std::cell::Cell::new(None) };
    pub(crate) static V3_MAX_PROFILES_OVERRIDE: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

fn max_v3_upgrade_profiles() -> usize {
    #[cfg(test)]
    if let Some(limit) = V3_MAX_PROFILES_OVERRIDE.get() {
        return limit;
    }
    MAX_V3_UPGRADE_PROFILES
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[cfg(test)]
fn v3_failpoint(stage: V3UpgradeFailAt) -> Result<(), StoreError> {
    if V3_UPGRADE_FAIL_AT.get() == Some(stage) {
        Err(io::Error::other(format!("injected v3 upgrade failure at {stage:?}")).into())
    } else {
        Ok(())
    }
}

/// Detect when an unreadable `context-policy.json` came from a newer schema or
/// carries unknown fields that an older daemon must preserve verbatim.
pub(super) fn newer_context_policy_reason(bytes: &[u8]) -> Option<String> {
    let limits = fw_core::json::Limits {
        max_bytes: ThreadStore::MAX_CONTEXT_POLICY_BYTES,
        ..Default::default()
    };
    let value = fw_core::json::parse_strict(bytes, limits).ok()?;
    let obj = value.as_object()?;
    if let Some(env_ver) = obj.get("schema_version").and_then(serde_json::Value::as_u64) {
        if env_ver > u64::from(super::STORE_SCHEMA_VERSION) {
            return Some(format!(
                "context_policy envelope schema_version {env_ver} is newer than supported version {}",
                super::STORE_SCHEMA_VERSION
            ));
        }
        if env_ver == u64::from(super::STORE_SCHEMA_VERSION)
            && obj.keys().any(|k| !ENVELOPE_FIELDS.contains(&k.as_str()))
        {
            return Some("context_policy envelope contains unsupported newer fields".into());
        }
    }
    let inner = obj.get("context_policy")?.as_object()?;
    if let Some(pol_ver) = inner.get("schema_version").and_then(serde_json::Value::as_u64)
        && pol_ver > u64::from(crate::context_policy::POLICY_SCHEMA)
    {
        return Some(format!(
            "context_policy schema_version {pol_ver} is newer than supported version {}",
            crate::context_policy::POLICY_SCHEMA
        ));
    }
    None
}

pub(super) fn parse_stored_context_policy(
    bytes: &[u8],
) -> Result<super::StoredContextPolicy, StoreError> {
    let stored: super::StoredContextPolicy =
        match super::parse_strict_record(bytes, ThreadStore::MAX_CONTEXT_POLICY_BYTES) {
            Ok(stored) => stored,
            Err(err) => {
                return Err(newer_context_policy_reason(bytes).map_or(err, StoreError::Corrupt));
            }
        };
    if stored.schema_version != super::STORE_SCHEMA_VERSION {
        let reason = if stored.schema_version > super::STORE_SCHEMA_VERSION {
            format!(
                "context_policy schema_version {} is newer than supported version {}",
                stored.schema_version,
                super::STORE_SCHEMA_VERSION
            )
        } else {
            format!("unsupported context_policy schema_version {}", stored.schema_version)
        };
        return Err(StoreError::Corrupt(reason));
    }
    Ok(stored)
}

fn valid_profile_file_name(name: &str) -> bool {
    if !name.ends_with(".json") || name.contains('/') || name.contains('\\') {
        return false;
    }
    let mut parts = Path::new(name).components();
    matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None))
}

impl ThreadStore {
    pub(crate) fn v3_upgrade_journal_path(&self) -> PathBuf {
        self.state_dir().join(SESSIONS_DIR).join(V3_UPGRADE_JOURNAL_FILE)
    }

    pub(super) fn has_pending_v3_upgrade(&self) -> Result<bool, StoreError> {
        let path = self.v3_upgrade_journal_path();
        storage::regular_exists_no_follow(&path).map_err(Into::into)
    }

    /// Acquire `thread_lock()` and complete any pending v3 journal recovery under it.
    pub(in crate::threads) fn lock_and_recover(&self) -> Result<std::fs::File, StoreError> {
        let lock = self.thread_lock()?;
        self.recover_v3_upgrade_locked()?;
        Ok(lock)
    }

    pub(in crate::threads) fn context_policy_locked(&self) -> Result<ContextPolicy, StoreError> {
        self.saved_context_policy_locked().map(|(policy, _)| policy)
    }

    /// The effective global policy, and whether the saved one predates v3 or does not exist.
    /// Caller holds `thread_lock()` or has already recovered any pending v3 journal.
    pub(in crate::threads) fn saved_context_policy_locked(&self) -> Result<(ContextPolicy, bool), StoreError> {
        let local = self.local_context_policy_locked()?;
        let missing = local.is_none();
        let (mut policy, legacy) = local.unwrap_or_else(|| (ContextPolicy::default(), true));
        self.manage_context_flags(&mut policy, missing, false)?;
        Ok((policy, legacy))
    }

    pub(in crate::threads) fn local_context_policy_locked(&self) -> Result<Option<(ContextPolicy, bool)>, StoreError> {
        let bytes = self.context_policy_bytes()?;
        Self::parse_local_context_policy_bytes(bytes.as_deref())
    }

    pub(super) fn parse_local_context_policy_bytes(
        bytes: Option<&[u8]>,
    ) -> Result<Option<(ContextPolicy, bool)>, StoreError> {
        let Some(bytes) = bytes else {
            return Ok(None);
        };
        let stored = parse_stored_context_policy(bytes)?;
        let legacy = stored.context_policy.is_legacy_schema();
        let policy = if legacy {
            let (migrated, _) = stored.context_policy.migrate_legacy();
            migrated
        } else {
            stored.context_policy
        };
        policy.validate_persisted().map_err(|err| StoreError::Corrupt(err.into()))?;
        Ok(Some((policy, legacy)))
    }

    /// Complete an interrupted legacy->v3 upgrade before reading policy or profiles.
    /// Acquires `thread_lock()` only when a recovery journal is actually present.
    pub(in crate::threads) fn recover_v3_upgrade_if_pending(&self) -> Result<(), StoreError> {
        if !self.has_pending_v3_upgrade()? {
            return Ok(());
        }
        let _lock = self.thread_lock()?;
        self.recover_v3_upgrade_locked()
    }

    /// Complete an interrupted legacy->v3 upgrade or rollback while the caller holds `thread_lock()`.
    pub(in crate::threads) fn recover_v3_upgrade_locked(&self) -> Result<(), StoreError> {
        let path = self.v3_upgrade_journal_path();
        if !storage::regular_exists_no_follow(&path)? {
            return Ok(());
        }
        let bytes = read(&path, MAX_V3_UPGRADE_JOURNAL_BYTES).map_err(|err| {
            if err.kind() == io::ErrorKind::InvalidData {
                StoreError::Corrupt(err.to_string())
            } else {
                err.into()
            }
        })?;
        let journal: V3UpgradeJournal =
            super::parse_strict_record(&bytes, MAX_V3_UPGRADE_JOURNAL_BYTES)?;
        self.validate_v3_upgrade_journal(&journal, MAX_V3_UPGRADE_PROFILES)?;
        self.apply_v3_upgrade_journal_locked(&journal, false)
    }

    fn validate_v3_upgrade_journal(
        &self,
        journal: &V3UpgradeJournal,
        max_profiles: usize,
    ) -> Result<(), StoreError> {
        if journal.schema_version != V3_UPGRADE_JOURNAL_SCHEMA {
            return Err(StoreError::Corrupt(format!(
                "unsupported v3 upgrade journal schema_version {}",
                journal.schema_version
            )));
        }
        if journal.profiles.len() > max_profiles {
            return Err(StoreError::Corrupt("v3 upgrade journal exceeds profile limit".into()));
        }
        if let Some(hash) = journal.policy_preimage_sha256.as_deref()
            && !is_sha256_hex(hash)
        {
            return Err(StoreError::Corrupt("invalid v3 upgrade journal policy preimage hash".into()));
        }
        match journal.kind {
            V3JournalKind::Upgrade => {
                let policy_json = journal.policy_json.as_deref().ok_or_else(|| {
                    StoreError::Corrupt("v3 upgrade journal missing policy payload".into())
                })?;
                let stored: super::StoredContextPolicy = super::parse_strict_record(
                    policy_json.as_bytes(),
                    Self::MAX_CONTEXT_POLICY_BYTES,
                )?;
                if stored.schema_version != super::STORE_SCHEMA_VERSION
                    || stored.context_policy.schema_version != crate::context_policy::POLICY_SCHEMA
                {
                    return Err(StoreError::Corrupt("invalid v3 upgrade journal policy".into()));
                }
                stored
                    .context_policy
                    .validate_persisted()
                    .map_err(|err| StoreError::Corrupt(err.into()))?;
            }
            V3JournalKind::Rollback => {
                if journal.policy_preimage_sha256.is_none() && journal.policy_json.is_none() {
                    return Err(StoreError::Corrupt(
                        "v3 rollback journal missing both policy preimage and target".into(),
                    ));
                }
                if let Some(policy_json) = journal.policy_json.as_deref() {
                    let stored: super::StoredContextPolicy = super::parse_strict_record(
                        policy_json.as_bytes(),
                        Self::MAX_CONTEXT_POLICY_BYTES,
                    )?;
                    if stored.schema_version != super::STORE_SCHEMA_VERSION
                        || stored.context_policy.schema_version > crate::context_policy::POLICY_SCHEMA
                    {
                        return Err(StoreError::Corrupt("invalid v3 rollback journal policy".into()));
                    }
                }
            }
        }
        let mut seen = HashSet::with_capacity(journal.profiles.len());
        for entry in &journal.profiles {
            if !valid_profile_file_name(&entry.file_name)
                || !seen.insert(entry.file_name.as_str())
                || !is_sha256_hex(&entry.preimage_sha256)
            {
                return Err(StoreError::Corrupt("invalid v3 upgrade journal profile entry".into()));
            }
            let profile: crate::threads::profile::ThreadProfile = super::parse_strict_record(
                entry.contents.as_bytes(),
                crate::threads::profile::MAX_PROFILE_BYTES,
            )?;
            let expected = format!(
                "{}.json",
                crate::threads::ThreadKey::parse(&profile.thread_key)?.storage_key()
            );
            if expected != entry.file_name || profile.revision == 0 || profile.updated_at.is_none() {
                return Err(StoreError::Corrupt("mismatched v3 upgrade journal profile".into()));
            }
            profile
                .validate()
                .map_err(|err| StoreError::Corrupt(err.to_string()))?;
        }
        Ok(())
    }

    /// Pre-flight check: every file in the journal must still match either its
    /// recorded pre-image hash or its target hash before any file is written.
    fn verify_v3_upgrade_preimages_locked(
        &self,
        journal: &V3UpgradeJournal,
    ) -> Result<(bool, Vec<bool>), StoreError> {
        let policy_target_sha = journal.policy_json.as_deref().map(|s| sha256_hex(s.as_bytes()));
        let policy_cur_sha = self.context_policy_bytes()?.as_deref().map(sha256_hex);
        let write_policy = if policy_cur_sha == policy_target_sha {
            false
        } else if policy_cur_sha.as_deref() == journal.policy_preimage_sha256.as_deref() {
            true
        } else {
            return Err(StoreError::Corrupt(
                "v3 upgrade journal policy preimage mismatch".into(),
            ));
        };

        let profiles_dir = self.state_dir().join(SESSIONS_DIR).join("profiles");
        let mut write_profiles = Vec::with_capacity(journal.profiles.len());
        for entry in &journal.profiles {
            let path = profiles_dir.join(&entry.file_name);
            if !storage::regular_exists_no_follow(&path)? {
                return Err(StoreError::Corrupt(
                    "v3 upgrade journal profile missing".into(),
                ));
            }
            let cur_bytes = read(&path, crate::threads::profile::MAX_PROFILE_BYTES).map_err(|err| {
                if err.kind() == io::ErrorKind::InvalidData {
                    StoreError::Corrupt(err.to_string())
                } else {
                    err.into()
                }
            })?;
            let cur_sha = sha256_hex(&cur_bytes);
            let target_sha = sha256_hex(entry.contents.as_bytes());
            if cur_sha == target_sha {
                write_profiles.push(false);
            } else if cur_sha == entry.preimage_sha256 {
                write_profiles.push(true);
            } else {
                return Err(StoreError::Corrupt(
                    "v3 upgrade journal profile preimage mismatch".into(),
                ));
            }
        }
        Ok((write_policy, write_profiles))
    }

    fn apply_v3_upgrade_journal_locked(
        &self,
        journal: &V3UpgradeJournal,
        with_failpoints: bool,
    ) -> Result<(), StoreError> {
        let (write_policy, write_profiles) = self.verify_v3_upgrade_preimages_locked(journal)?;
        let profiles_dir = self.state_dir().join(SESSIONS_DIR).join("profiles");
        if journal.kind == V3JournalKind::Rollback {
            if write_policy {
                Self::rollback_file_locked(
                    &self.context_policy_path,
                    journal.policy_json.as_deref().map(str::as_bytes),
                )?;
            }
            #[cfg(test)]
            if with_failpoints {
                v3_failpoint(V3UpgradeFailAt::AfterRollbackPolicy)?;
            }
            if !journal.profiles.is_empty() {
                storage::ensure_dir_no_reparse(&profiles_dir)?;
            }
            for (idx, entry) in journal.profiles.iter().enumerate() {
                if write_profiles[idx] {
                    storage::atomic_private(
                        &profiles_dir.join(&entry.file_name),
                        entry.contents.as_bytes(),
                    )?;
                }
            }
            storage::remove_if_present(&self.v3_upgrade_journal_path())?;
            return Ok(());
        }
        if !journal.profiles.is_empty() {
            storage::ensure_dir_no_reparse(&profiles_dir)?;
        }
        for (idx, entry) in journal.profiles.iter().enumerate() {
            if write_profiles[idx] {
                storage::atomic_private(
                    &profiles_dir.join(&entry.file_name),
                    entry.contents.as_bytes(),
                )?;
            }
            #[cfg(test)]
            if with_failpoints && idx == 0 {
                v3_failpoint(V3UpgradeFailAt::AfterFirstProfile)?;
            }
            #[cfg(not(test))]
            let _ = (with_failpoints, idx);
        }
        #[cfg(test)]
        if with_failpoints {
            v3_failpoint(V3UpgradeFailAt::BeforePolicy)?;
        }
        if write_policy {
            let policy_json = journal.policy_json.as_deref().ok_or_else(|| {
                StoreError::Corrupt("v3 upgrade journal missing policy payload".into())
            })?;
            storage::atomic_with(&self.context_policy_path, None, |file| {
                file.write_all(policy_json.as_bytes())
            })?;
        }
        storage::remove_if_present(&self.v3_upgrade_journal_path())?;
        Ok(())
    }

    /// Atomically commit the first v3 global policy together with every legacy
    /// thread profile override migration via a write-ahead recovery journal.
    pub(super) fn commit_v3_upgrade_locked(
        &self,
        policy: &ContextPolicy,
        policy_before: Option<&[u8]>,
        policy_bytes: &[u8],
    ) -> Result<Vec<MigratedProfileSnapshot>, StoreError> {
        let max_profiles = max_v3_upgrade_profiles();
        let prepared = self.prepare_legacy_override_migrations(policy, max_profiles)?;
        if prepared.is_empty() {
            storage::atomic_with(&self.context_policy_path, None, |file| {
                file.write_all(policy_bytes)
            })?;
            return Ok(Vec::new());
        }
        let policy_json = std::str::from_utf8(policy_bytes)
            .map_err(|_| StoreError::Corrupt("context policy is not valid utf-8".into()))?
            .to_owned();
        let mut profiles = Vec::with_capacity(prepared.len());
        let mut snapshots = Vec::with_capacity(prepared.len());
        for item in prepared {
            profiles.push(V3UpgradeProfileEntry {
                file_name: item.file_name.clone(),
                preimage_sha256: sha256_hex(&item.before_bytes),
                contents: item.contents.clone(),
            });
            snapshots.push(MigratedProfileSnapshot {
                file_name: item.file_name,
                before_bytes: item.before_bytes,
                after_bytes: item.contents.into_bytes(),
            });
        }
        let journal = V3UpgradeJournal {
            schema_version: V3_UPGRADE_JOURNAL_SCHEMA,
            kind: V3JournalKind::Upgrade,
            policy_preimage_sha256: policy_before.map(sha256_hex),
            policy_json: Some(policy_json),
            profiles,
        };
        if journal.profiles.len() > max_profiles {
            return Err(StoreError::InvalidInput(
                "v3 upgrade journal exceeds profile limit".into(),
            ));
        }
        self.validate_v3_upgrade_journal(&journal, max_profiles)?;
        #[cfg(test)]
        v3_failpoint(V3UpgradeFailAt::BeforeJournal)?;
        let journal_bytes = serde_json::to_vec(&journal).map_err(io::Error::other)?;
        if journal_bytes.len() > MAX_V3_UPGRADE_JOURNAL_BYTES {
            return Err(StoreError::InvalidInput(
                "v3 upgrade journal exceeds maximum size".into(),
            ));
        }
        storage::atomic_private(&self.v3_upgrade_journal_path(), &journal_bytes)?;
        #[cfg(test)]
        v3_failpoint(V3UpgradeFailAt::AfterJournal)?;
        self.apply_v3_upgrade_journal_locked(&journal, true)?;
        Ok(snapshots)
    }

    // Persist local preferences, not temporary managed values. This also
    // preserves a pre-v2 opt-out that was encoded by omitting the flag.
    pub(super) fn encoded_context_policy(
        policy: &ContextPolicy,
        local: &ContextPolicy,
    ) -> Result<Vec<u8>, StoreError> {
        let mut context_policy = policy.clone();
        if policy.managed_auto_clear.is_some() {
            context_policy.auto_clear_enabled = local.auto_clear_enabled;
        }
        if policy.managed_auto_restore.is_some() {
            context_policy.auto_restore_enabled = local.auto_restore_enabled;
        }
        let envelope = super::StoredContextPolicy {
            schema_version: super::STORE_SCHEMA_VERSION,
            context_policy,
        };
        let bytes = serde_json::to_vec(&envelope).map_err(io::Error::other)?;
        if bytes.len() > Self::MAX_CONTEXT_POLICY_BYTES {
            return Err(StoreError::InvalidInput(
                "context policy exceeds maximum serialized size".into(),
            ));
        }
        Ok(bytes)
    }

    // The runtime observes the same managed lifecycle defaults and locks as
    // /v1/toggles, including before the first local policy has been saved.
    pub(super) fn manage_context_flags(
        &self,
        policy: &mut ContextPolicy,
        defaults: bool,
        writing: bool,
    ) -> Result<(), StoreError> {
        policy.managed_auto_clear = None;
        policy.managed_auto_restore = None;
        let Some(managed) =
            fw_core::managed_policy::read_managed_policy_file(&self.managed_policy_path)
                .map_err(|_| StoreError::Corrupt("managed policy unavailable".into()))?
        else {
            return Ok(());
        };
        for (key, flag, lock) in [
            ("toggles.auto_clear", &mut policy.auto_clear_enabled, &mut policy.managed_auto_clear),
            ("toggles.auto_restore", &mut policy.auto_restore_enabled, &mut policy.managed_auto_restore),
        ] {
            let Some(setting) = managed.settings.get(key).filter(|v| v.locked || defaults) else {
                continue;
            };
            let value = setting
                .value
                .as_bool()
                .ok_or_else(|| StoreError::Corrupt("invalid managed context setting".into()))?;
            if writing && *flag != value {
                return Err(StoreError::InvalidInput("managed_setting_locked".into()));
            }
            *flag = value;
            *lock = setting.locked.then_some(value);
        }
        Ok(())
    }

    pub(crate) fn context_policy_bytes(&self) -> Result<Option<Vec<u8>>, StoreError> {
        match read(&self.context_policy_path, Self::MAX_CONTEXT_POLICY_BYTES) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                Err(StoreError::Corrupt(err.to_string()))
            }
            Err(err) => Err(err.into()),
        }
    }

    /// Check whether the policy file and any profiles migrated with it still match
    /// the exact committed snapshot bytes.
    pub(crate) fn context_policy_matches_snapshot(
        &self,
        expected: Option<&[u8]>,
        migrated_profiles: &[MigratedProfileSnapshot],
    ) -> bool {
        if !self.context_policy_bytes().is_ok_and(|bytes| bytes.as_deref() == expected) {
            return false;
        }
        let profiles_dir = self.state_dir().join(SESSIONS_DIR).join("profiles");
        migrated_profiles.iter().all(|snap| {
            valid_profile_file_name(&snap.file_name)
                && read(&profiles_dir.join(&snap.file_name), crate::threads::profile::MAX_PROFILE_BYTES)
                    .is_ok_and(|bytes| bytes == snap.after_bytes)
        })
    }

    /// Atomically restore both the global policy and any thread profiles migrated
    /// during the same legacy->v3 commit, using a write-ahead rollback journal.
    pub(crate) fn restore_context_policy_with_profiles(
        &self,
        expected: Option<&[u8]>,
        previous: Option<&[u8]>,
        migrated_profiles: &[MigratedProfileSnapshot],
    ) -> Result<(), StoreError> {
        let _lock = self.lock_and_recover()?;
        if self.context_policy_bytes()?.as_deref() != expected {
            return Err(StoreError::HistoryChanged);
        }
        if migrated_profiles.is_empty() {
            return Self::rollback_file_locked(&self.context_policy_path, previous);
        }
        let profiles_dir = self.state_dir().join(SESSIONS_DIR).join("profiles");
        let mut entries = Vec::with_capacity(migrated_profiles.len());
        for snap in migrated_profiles {
            let path = profiles_dir.join(&snap.file_name);
            if !valid_profile_file_name(&snap.file_name)
                || !storage::regular_exists_no_follow(&path)?
            {
                return Err(StoreError::HistoryChanged);
            }
            let current = read(&path, crate::threads::profile::MAX_PROFILE_BYTES).map_err(|err| {
                if err.kind() == io::ErrorKind::InvalidData {
                    StoreError::HistoryChanged
                } else {
                    err.into()
                }
            })?;
            if current != snap.after_bytes {
                return Err(StoreError::HistoryChanged);
            }
            let contents = std::str::from_utf8(&snap.before_bytes)
                .map_err(|_| StoreError::Corrupt("profile snapshot is not valid utf-8".into()))?
                .to_owned();
            entries.push(V3UpgradeProfileEntry {
                file_name: snap.file_name.clone(),
                preimage_sha256: sha256_hex(&snap.after_bytes),
                contents,
            });
        }
        let policy_json = previous
            .map(|bytes| {
                std::str::from_utf8(bytes)
                    .map(str::to_owned)
                    .map_err(|_| StoreError::Corrupt("context policy snapshot is not valid utf-8".into()))
            })
            .transpose()?;
        let journal = V3UpgradeJournal {
            schema_version: V3_UPGRADE_JOURNAL_SCHEMA,
            kind: V3JournalKind::Rollback,
            policy_preimage_sha256: expected.map(sha256_hex),
            policy_json,
            profiles: entries,
        };
        self.validate_v3_upgrade_journal(&journal, MAX_V3_UPGRADE_PROFILES)?;
        let journal_bytes = serde_json::to_vec(&journal).map_err(io::Error::other)?;
        if journal_bytes.len() > MAX_V3_UPGRADE_JOURNAL_BYTES {
            return Err(StoreError::InvalidInput(
                "v3 rollback journal exceeds maximum size".into(),
            ));
        }
        storage::atomic_private(&self.v3_upgrade_journal_path(), &journal_bytes)?;
        self.apply_v3_upgrade_journal_locked(&journal, true)
    }
}
