//! The permission ceiling saved beside each thread.

use super::{
    model::{STORE_SCHEMA_VERSION, StoreError, StoredPermissionCeiling},
    store::ThreadStore,
    validation::parse_strict_record,
};
use crate::runner::PermissionModeExt;
use crate::storage::{atomic, read};
use std::{fs::File, io};

impl ThreadStore {
    /// Read the server-owned permission ceiling for an existing parent thread.
    /// Missing or malformed state is an error so delegation fails closed.
    pub fn permission_ceiling(&self, id: &str) -> Result<String, StoreError> {
        self.locked_permission_ceiling(id).map(|(_, mode)| mode)
    }

    /// The limit this thread puts on a headless provider CLI, which cannot show an
    /// approval prompt. The `supervised` every thread starts with is not a user's
    /// choice, so it gives `unset`. Missing or malformed state is an error.
    pub(crate) fn headless_permission_limit(
        &self,
        id: &str,
        unset: crate::runner::PermissionMode,
    ) -> Result<crate::runner::PermissionMode, StoreError> {
        use crate::runner::PermissionMode;
        let (_, stored) = self.locked_ceiling_record(id)?;
        let mode = PermissionMode::parse(&stored.permission_ceiling)
            .map_err(|error| StoreError::Corrupt(error.to_string()))?;
        Ok(
            if mode == PermissionMode::Supervised && !stored.user_selected {
                unset
            } else {
                mode
            },
        )
    }

    /// Atomically persist the server-owned permission ceiling for an existing thread.
    pub fn set_permission_ceiling(
        &self,
        id: &str,
        mode: crate::runner::PermissionMode,
    ) -> Result<(), StoreError> {
        let path = self.thread_path(id)?;
        let _guard = self.thread_lock()?;
        self.load_thread(id, &path)?;
        self.write_permission_ceiling_locked(id, mode)
    }

    pub(crate) fn locked_permission_ceiling(&self, id: &str) -> Result<(File, String), StoreError> {
        self.locked_ceiling_record(id)
            .map(|(guard, stored)| (guard, stored.permission_ceiling))
    }

    fn locked_ceiling_record(
        &self,
        id: &str,
    ) -> Result<(File, StoredPermissionCeiling), StoreError> {
        let guard = self.thread_lock()?;
        self.load_thread(id, &self.thread_path(id)?)?;
        Ok((guard, self.read_ceiling_record_locked(id)?))
    }

    fn read_ceiling_record_locked(&self, id: &str) -> Result<StoredPermissionCeiling, StoreError> {
        let path = self.permission_ceiling_path(id)?;
        let bytes = read(&path, 64 * 1024).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => {
                StoreError::Corrupt("parent permission ceiling is missing".into())
            }
            io::ErrorKind::InvalidData => StoreError::Corrupt(error.to_string()),
            _ => StoreError::Io(error),
        })?;
        let stored: StoredPermissionCeiling = parse_strict_record(&bytes, 64 * 1024)?;
        if stored.schema_version != STORE_SCHEMA_VERSION {
            return Err(StoreError::Corrupt(format!(
                "unsupported permission ceiling schema_version {}",
                stored.schema_version
            )));
        }
        Ok(stored)
    }

    pub(super) fn write_permission_ceiling_locked(
        &self,
        id: &str,
        mode: crate::runner::PermissionMode,
    ) -> Result<(), StoreError> {
        let user_selected = mode == crate::runner::PermissionMode::Supervised;
        self.write_ceiling_record_locked(id, mode, user_selected)
    }

    fn write_ceiling_record_locked(
        &self,
        id: &str,
        mode: crate::runner::PermissionMode,
        user_selected: bool,
    ) -> Result<(), StoreError> {
        #[cfg(test)]
        if self.fail_ceiling.0 {
            return Err(io::Error::other("injected ceiling write failure").into());
        }
        let path = self.permission_ceiling_path(id)?;
        let bytes = serde_json::to_vec(&StoredPermissionCeiling {
            schema_version: STORE_SCHEMA_VERSION,
            permission_ceiling: mode.as_str().to_owned(),
            user_selected,
        })
        .map_err(io::Error::other)?;
        atomic(&path, &bytes, None)?;
        Ok(())
    }

    /// Give a new thread its parent's limit, including whether a user chose it. A
    /// parent without a readable limit gives read only.
    pub(super) fn copy_permission_ceiling_locked(
        &self,
        parent_id: &str,
        id: &str,
    ) -> Result<(), StoreError> {
        use crate::runner::PermissionMode;
        let (mode, user_selected) = match self.read_ceiling_record_locked(parent_id) {
            Ok(stored) => match PermissionMode::parse(&stored.permission_ceiling) {
                Ok(mode) => (mode, stored.user_selected),
                Err(_) => (PermissionMode::ReadOnly, false),
            },
            Err(StoreError::Io(error)) => return Err(StoreError::Io(error)),
            Err(_) => (PermissionMode::ReadOnly, false),
        };
        self.write_ceiling_record_locked(id, mode, user_selected)
    }

    pub(super) fn write_default_permission_ceiling(&self, id: &str) -> Result<(), StoreError> {
        self.write_ceiling_record_locked(id, crate::runner::PermissionMode::Supervised, false)
    }
}
