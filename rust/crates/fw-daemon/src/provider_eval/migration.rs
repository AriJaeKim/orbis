use super::*;

/// One-time copy of the version 1 store, kept so an older daemon can be restored.
pub const PROVIDER_CAPABILITIES_V1_BACKUP_FILE_NAME: &str = "provider-capabilities.v1.bak";
/// Version 1 wrote `latency_ms: 0` both for a missing timing and for a measured 0 ms.
const LEGACY_ZERO_LATENCY_SCHEMA_VERSION: u8 = 1;

impl ProviderCapabilitiesFile {
    /// Upgrade a version 1 file in memory. Its zero latencies cannot be told apart from
    /// missing timings, so they become unknown. `source` is kept for [`back_up_v1`], because
    /// the next write stores the new version.
    pub(super) fn migrate(&mut self, source: Vec<u8>) {
        if self.schema_version == LEGACY_ZERO_LATENCY_SCHEMA_VERSION {
            for profile in self.profiles.values_mut() {
                profile.latency_ms = profile.latency_ms.filter(|lat| *lat != 0);
            }
            self.schema_version = PROVIDER_CAPABILITIES_SCHEMA_VERSION;
            self.v1_source = Some(source);
        }
    }
}

/// Save the original bytes of a migrated version 1 store before it is replaced. An existing
/// backup is kept. A redirected or non-regular backup path fails closed, so the version 1
/// store is not replaced without a backup.
pub(super) fn back_up_v1(
    state_dir: &Path,
    file: &ProviderCapabilitiesFile,
) -> Result<(), ProviderEvalError> {
    let Some(source) = &file.v1_source else {
        return Ok(());
    };
    let path = state_dir.join(PROVIDER_CAPABILITIES_V1_BACKUP_FILE_NAME);
    if regular_exists_no_follow(&path).map_err(|_| ProviderEvalError::StoreUnavailable)? {
        return Ok(());
    }
    atomic(&path, source, None).map_err(|_| ProviderEvalError::StoreUnavailable)
}
