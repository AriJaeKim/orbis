//! Device-tier SQLite memory profiles for the read-only RAG prober.
//!
//! RAG caps every reader at 1 MiB without changing the shared profiles used by other stores.
//! Constrained tiers (mobile, smart glasses) scale the
//! page cache, memory map and temp store down and set a process-wide `PRAGMA soft_heap_limit` so
//! SQLite recycles page-cache memory before the daemon outgrows its RSS envelope.
//!
//! The tier is resolved once at daemon start ([`install_from_state_dir`]): the
//! `FW_SQLITE_MEMORY_TIER` environment override wins, otherwise `rag-policy.json`'s `device_tier`
//! is mapped (`thin_wearable` -> smart glasses). Changing the tier takes effect after a restart.
#![forbid(unsafe_code)]

use crate::dynamic_rag::{DeviceTier, RagPolicyStore};
use crate::ports::memory_profile::{self, SQLITE_MEMORY_TIER_ENV, install_process_profile};
#[cfg(test)]
use crate::ports::memory_profile::{DESKTOP_PROFILE, KIB, MIB, SqliteTempStore, with_profile};
pub use crate::ports::memory_profile::{SqliteMemoryProfile, SqliteMemoryTier};
use std::path::Path;

/// Negative SQLite cache sizes are KiB. Preserve the smaller wearable budget.
pub fn active_profile() -> SqliteMemoryProfile {
    let mut profile = memory_profile::active_profile();
    profile.cache_size_kib = profile
        .cache_size_kib
        .clamp(-crate::sqlite_pool::RAG_READER_KIB, -1);
    profile
}

impl From<DeviceTier> for SqliteMemoryTier {
    fn from(tier: DeviceTier) -> Self {
        match tier {
            DeviceTier::Desktop => Self::Desktop,
            DeviceTier::ThinWearable => Self::SmartGlasses,
        }
    }
}
/// Resolve the tier from `FW_SQLITE_MEMORY_TIER` (if valid) or `<state_dir>/rag-policy.json`.
/// Unreadable or absent policy means desktop.
#[must_use]
pub fn resolve_tier(state_dir: &Path, env_override: Option<&str>) -> SqliteMemoryTier {
    if let Some(tier) = env_override.and_then(SqliteMemoryTier::parse) {
        return tier;
    }
    RagPolicyStore::new(state_dir)
        .load()
        .map_or(SqliteMemoryTier::Desktop, |cfg| cfg.device_tier.into())
}

/// Resolve and install the process profile at daemon start.
pub fn install_from_state_dir(state_dir: &Path) -> SqliteMemoryProfile {
    let env_override = std::env::var(SQLITE_MEMORY_TIER_ENV).ok();
    let tier = resolve_tier(state_dir, env_override.as_deref());
    install_process_profile(SqliteMemoryProfile::for_device_tier(tier))
}

#[cfg(test)]
mod tests;
