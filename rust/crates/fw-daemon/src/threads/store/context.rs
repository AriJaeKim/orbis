use super::{ContextPolicy, SESSIONS_DIR, StoreError, ThreadStore, io, read};
use crate::storage;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
};

const V3_UPGRADE_JOURNAL_FILE: &str = "context-policy-v3-upgrade.journal.json";
const V3_UPGRADE_JOURNAL_SCHEMA: u8 = 1;
const MAX_V3_UPGRADE_JOURNAL_BYTES: usize = 8 * 1024 * 1024;
const MAX_V3_UPGRADE_PROFILES: usize = 10_000;
const ENVELOPE_FIELDS: [&str; 2] = ["schema_version", "context_policy"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct V3UpgradeProfileEntry {
    file_name: String,
    contents: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct V3UpgradeJournal {
    schema_version: u8,
    policy_json: String,
    profiles: Vec<V3UpgradeProfileEntry>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum V3UpgradeFailAt {
    BeforeJournal,
    AfterJournal,
    AfterFirstProfile,
    BeforePolicy,
}

#[cfg(test)]
thread_local! {
    pub(crate) static V3_UPGRADE_FAIL_AT: std::cell::Cell<Option<V3UpgradeFailAt>> =
        const { std::cell::Cell::new(None) };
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

    /// Complete an interrupted legacy->v3 upgrade before reading policy or profiles.
    /// Acquires `thread_lock()` only when a recovery journal is actually present.
    pub(in crate::threads) fn recover_v3_upgrade_if_pending(&self) -> Result<(), StoreError> {
        if !self.has_pending_v3_upgrade()? {
            return Ok(());
        }
        let _lock = self.thread_lock()?;
        self.recover_v3_upgrade_locked()
    }

    /// Complete an interrupted legacy->v3 upgrade while the caller holds `thread_lock()`.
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
        self.validate_v3_upgrade_journal(&journal)?;
        self.apply_v3_upgrade_journal_locked(&journal, false)
    }

    fn validate_v3_upgrade_journal(&self, journal: &V3UpgradeJournal) -> Result<(), StoreError> {
        if journal.schema_version != V3_UPGRADE_JOURNAL_SCHEMA {
            return Err(StoreError::Corrupt(format!(
                "unsupported v3 upgrade journal schema_version {}",
                journal.schema_version
            )));
        }
        if journal.profiles.len() > MAX_V3_UPGRADE_PROFILES {
            return Err(StoreError::Corrupt("v3 upgrade journal exceeds profile limit".into()));
        }
        let stored: super::StoredContextPolicy = super::parse_strict_record(
            journal.policy_json.as_bytes(),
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
        let mut seen = HashSet::with_capacity(journal.profiles.len());
        for entry in &journal.profiles {
            if !valid_profile_file_name(&entry.file_name) || !seen.insert(entry.file_name.as_str()) {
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

    fn apply_v3_upgrade_journal_locked(
        &self,
        journal: &V3UpgradeJournal,
        with_failpoints: bool,
    ) -> Result<(), StoreError> {
        let profiles_dir = self.state_dir().join(SESSIONS_DIR).join("profiles");
        if !journal.profiles.is_empty() {
            storage::ensure_dir_no_reparse(&profiles_dir)?;
        }
        for (idx, entry) in journal.profiles.iter().enumerate() {
            storage::atomic_private(&profiles_dir.join(&entry.file_name), entry.contents.as_bytes())?;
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
        storage::atomic(&self.context_policy_path, journal.policy_json.as_bytes(), None)?;
        storage::remove_if_present(&self.v3_upgrade_journal_path())?;
        Ok(())
    }

    /// Atomically commit the first v3 global policy together with every legacy
    /// thread profile override migration via a write-ahead recovery journal.
    pub(super) fn commit_v3_upgrade_locked(
        &self,
        policy: &ContextPolicy,
        policy_bytes: &[u8],
    ) -> Result<(), StoreError> {
        let prepared = self.prepare_legacy_override_migrations(policy)?;
        if prepared.is_empty() {
            storage::atomic(&self.context_policy_path, policy_bytes, None)?;
            return Ok(());
        }
        let policy_json = std::str::from_utf8(policy_bytes)
            .map_err(|_| StoreError::Corrupt("context policy is not valid utf-8".into()))?
            .to_owned();
        let profiles = prepared
            .into_iter()
            .map(|(file_name, contents)| V3UpgradeProfileEntry { file_name, contents })
            .collect();
        let journal = V3UpgradeJournal {
            schema_version: V3_UPGRADE_JOURNAL_SCHEMA,
            policy_json,
            profiles,
        };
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
        self.apply_v3_upgrade_journal_locked(&journal, true)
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

    /// Restore a transaction snapshot verbatim. Do not migrate it, validate it
    /// against a changed provider config, or undo a later independent write.
    pub(crate) fn restore_context_policy(
        &self,
        expected: Option<&[u8]>,
        previous: Option<&[u8]>,
    ) -> Result<(), StoreError> {
        let _lock = self.thread_lock()?;
        if self.context_policy_bytes()?.as_deref() != expected {
            return Err(StoreError::HistoryChanged);
        }
        Self::rollback_file_locked(&self.context_policy_path, previous)
    }
}
