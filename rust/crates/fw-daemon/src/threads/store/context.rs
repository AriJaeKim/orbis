use super::{ContextPolicy, StoreError, ThreadStore, io, read};

impl ThreadStore {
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
