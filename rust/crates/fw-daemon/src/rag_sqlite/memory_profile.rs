//! Device-tier SQLite memory profiles for the read-only RAG prober.
//!
//! Desktop / workstation keeps the exact connection settings `rag_sqlite` has always used and
//! never touches the process-wide heap limit. Constrained tiers (mobile, smart glasses) scale the
//! page cache, memory map and temp store down and set a process-wide `PRAGMA soft_heap_limit` so
//! SQLite recycles page-cache memory before the daemon outgrows its RSS envelope.
//!
//! The tier is resolved once at daemon start ([`install_from_state_dir`]): the
//! `FW_SQLITE_MEMORY_TIER` environment override wins, otherwise `rag-policy.json`'s `device_tier`
//! is mapped (`thin_wearable` -> smart glasses). Changing the tier takes effect after a restart.
#![forbid(unsafe_code)]

use crate::dynamic_rag::{DeviceTier, RagPolicyStore};
use rusqlite::Connection;
use std::{path::Path, sync::OnceLock};

/// Bytes in one KiB.
const KIB: i64 = 1024;
/// Bytes in one MiB.
const MIB: i64 = 1024 * KIB;

/// Environment override for the SQLite memory tier (`desktop`, `mobile`, `smart_glasses`, ...).
pub const SQLITE_MEMORY_TIER_ENV: &str = "FW_SQLITE_MEMORY_TIER";

/// Desktop page cache: 8 000 KiB (negative `cache_size` = KiB). Quadruples SQLite's 2 MiB default
/// to accelerate FTS5 ranking on large indexes. Unchanged from the original prober setting.
pub(crate) const DESKTOP_CACHE_SIZE_KIB: i64 = -8_000;
/// Desktop memory map on non-Windows hosts: 16 MiB (unchanged).
pub(crate) const DESKTOP_MMAP_BYTES: i64 = 16 * MIB;

/// Mobile page cache: 2 048 KiB, SQLite's own default footprint.
pub(crate) const MOBILE_CACHE_SIZE_KIB: i64 = -2_048;
/// Mobile memory map on non-Windows hosts: 4 MiB of file-backed pages.
pub(crate) const MOBILE_MMAP_BYTES: i64 = 4 * MIB;
/// Mobile process-wide SQLite heap soft limit: 16 MiB.
pub(crate) const MOBILE_SOFT_HEAP_LIMIT_BYTES: i64 = 16 * MIB;

/// Smart-glasses page cache: 512 KiB per connection.
pub(crate) const SMART_GLASSES_CACHE_SIZE_KIB: i64 = -512;
/// Smart glasses never memory-map indexes: mapped pages count against the RSS envelope.
pub(crate) const SMART_GLASSES_MMAP_BYTES: i64 = 0;
/// Smart-glasses process-wide SQLite heap soft limit: 4 MiB, under a third of the `< 15 MiB`
/// whole-daemon RSS envelope `headless_doctor` checks.
pub(crate) const SMART_GLASSES_SOFT_HEAP_LIMIT_BYTES: i64 = 4 * MIB;

/// Prepared statements each pooled desktop reader keeps. One search needs at most seven.
pub(crate) const DESKTOP_STATEMENT_CACHE: usize = 16;
/// Mobile statement cache: one search shape per connection.
pub(crate) const MOBILE_STATEMENT_CACHE: usize = 8;
/// Smart-glasses statement cache.
pub(crate) const SMART_GLASSES_STATEMENT_CACHE: usize = 4;

/// Windows mapped-file locks can block a concurrent WAL checkpoint/truncate by the index owner,
/// so every tier disables `mmap_size` there.
const WINDOWS_MMAP_BYTES: i64 = 0;

/// SQLite `temp_store` setting for sorter / temp b-tree storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqliteTempStore {
    /// `temp_store = FILE` (1): spill temp b-trees to disk instead of the heap.
    File,
    /// `temp_store = MEMORY` (2): keep temp b-trees on the heap for speed.
    Memory,
}

impl SqliteTempStore {
    /// Value accepted by `PRAGMA temp_store`.
    #[must_use]
    pub const fn pragma_value(self) -> &'static str {
        match self {
            Self::File => "FILE",
            Self::Memory => "MEMORY",
        }
    }
}

/// Hardware class used to size SQLite memory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SqliteMemoryTier {
    /// Desktop / workstation: original settings, no heap limit.
    #[default]
    Desktop,
    /// Phone / tablet.
    Mobile,
    /// Smart glasses and other thin wearables (`< 15 MiB` daemon RSS).
    SmartGlasses,
}

impl SqliteMemoryTier {
    /// Parse a tier name. Accepts the `rag-policy.json` `device_tier` spellings too.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "desktop" | "power" | "workstation" => Some(Self::Desktop),
            "mobile" | "phone" | "tablet" => Some(Self::Mobile),
            "smart_glasses" | "glasses" | "thin_wearable" | "thin" | "wearable" | "low_ram" => {
                Some(Self::SmartGlasses)
            }
            _ => None,
        }
    }
}

impl From<DeviceTier> for SqliteMemoryTier {
    fn from(tier: DeviceTier) -> Self {
        match tier {
            DeviceTier::Desktop => Self::Desktop,
            DeviceTier::ThinWearable => Self::SmartGlasses,
        }
    }
}

/// SQLite memory settings for one device tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqliteMemoryProfile {
    /// Tier this profile was built for.
    pub tier: SqliteMemoryTier,
    /// `PRAGMA cache_size` (negative = KiB).
    pub cache_size_kib: i64,
    /// `PRAGMA mmap_size` in bytes on non-Windows hosts (Windows always uses 0).
    pub mmap_bytes: i64,
    /// `PRAGMA temp_store`.
    pub temp_store: SqliteTempStore,
    /// Process-wide `PRAGMA soft_heap_limit` in bytes; `None` leaves SQLite's default untouched.
    pub soft_heap_limit_bytes: Option<i64>,
    /// Least-recently-used prepared statements retained per connection.
    pub statement_cache_capacity: usize,
}

/// Desktop profile: byte-for-byte the settings used before device-tier profiles existed.
pub const DESKTOP_PROFILE: SqliteMemoryProfile = SqliteMemoryProfile {
    tier: SqliteMemoryTier::Desktop,
    cache_size_kib: DESKTOP_CACHE_SIZE_KIB,
    mmap_bytes: DESKTOP_MMAP_BYTES,
    temp_store: SqliteTempStore::Memory,
    soft_heap_limit_bytes: None,
    statement_cache_capacity: DESKTOP_STATEMENT_CACHE,
};

impl SqliteMemoryProfile {
    /// Profile for `tier`.
    #[must_use]
    pub const fn for_device_tier(tier: SqliteMemoryTier) -> Self {
        match tier {
            SqliteMemoryTier::Desktop => DESKTOP_PROFILE,
            SqliteMemoryTier::Mobile => Self {
                tier,
                cache_size_kib: MOBILE_CACHE_SIZE_KIB,
                mmap_bytes: MOBILE_MMAP_BYTES,
                temp_store: SqliteTempStore::Memory,
                soft_heap_limit_bytes: Some(MOBILE_SOFT_HEAP_LIMIT_BYTES),
                statement_cache_capacity: MOBILE_STATEMENT_CACHE,
            },
            SqliteMemoryTier::SmartGlasses => Self {
                tier,
                cache_size_kib: SMART_GLASSES_CACHE_SIZE_KIB,
                mmap_bytes: SMART_GLASSES_MMAP_BYTES,
                // Requests disk spill where SQLite allows it; on builds compiled with
                // SQLITE_TEMP_STORE=3 (e.g. bundled libsqlite3-sys on Android), SQLite keeps
                // temp storage in RAM and relies on `soft_heap_limit` + `cache_size` bounds.
                temp_store: SqliteTempStore::File,
                soft_heap_limit_bytes: Some(SMART_GLASSES_SOFT_HEAP_LIMIT_BYTES),
                statement_cache_capacity: SMART_GLASSES_STATEMENT_CACHE,
            },
        }
    }

    /// `mmap_size` actually applied on this host.
    #[must_use]
    pub const fn effective_mmap_bytes(&self) -> i64 {
        if cfg!(windows) {
            WINDOWS_MMAP_BYTES
        } else {
            self.mmap_bytes
        }
    }

    /// Apply the per-connection settings (`mmap_size`, `temp_store`, `cache_size`, statement cache).
    pub fn apply_to_connection(&self, conn: &Connection) -> rusqlite::Result<()> {
        conn.set_prepared_statement_cache_capacity(self.statement_cache_capacity);
        conn.pragma_update(None, "mmap_size", self.effective_mmap_bytes())?;
        conn.pragma_update(None, "temp_store", self.temp_store.pragma_value())?;
        conn.pragma_update(None, "cache_size", self.cache_size_kib)
    }

    /// Apply the process-wide `soft_heap_limit`, if this profile sets one. Returns the limit SQLite
    /// reports afterwards (`None` when the profile leaves it alone).
    pub fn apply_process_soft_heap_limit(&self) -> rusqlite::Result<Option<i64>> {
        let Some(limit) = self.soft_heap_limit_bytes else {
            return Ok(None);
        };
        let conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "soft_heap_limit", limit)?;
        conn.pragma_query_value(None, "soft_heap_limit", |r| r.get(0))
            .map(Some)
    }
}

static PROCESS_PROFILE: OnceLock<SqliteMemoryProfile> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static TEST_PROFILE: std::cell::Cell<Option<SqliteMemoryProfile>> =
        const { std::cell::Cell::new(None) };
}

/// Profile new read-only RAG connections use. Desktop until [`install_process_profile`] runs.
#[must_use]
pub fn active_profile() -> SqliteMemoryProfile {
    #[cfg(test)]
    if let Some(profile) = TEST_PROFILE.with(std::cell::Cell::get) {
        return profile;
    }
    PROCESS_PROFILE.get().copied().unwrap_or(DESKTOP_PROFILE)
}

/// Install `profile` for the rest of the process and apply its soft heap limit. The first install
/// wins; later calls return the already-installed profile unchanged.
pub fn install_process_profile(profile: SqliteMemoryProfile) -> SqliteMemoryProfile {
    *PROCESS_PROFILE.get_or_init(|| {
        // Advisory only: apply before publishing so concurrent callers see the initialized limit.
        let _ = profile.apply_process_soft_heap_limit();
        profile
    })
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

/// Run `f` with `profile` as this thread's active profile (tests only; never process-wide).
#[cfg(test)]
pub(crate) fn with_profile<R>(profile: SqliteMemoryProfile, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<SqliteMemoryProfile>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_PROFILE.with(|c| c.set(self.0));
        }
    }
    let _reset = Reset(TEST_PROFILE.with(|c| c.replace(Some(profile))));
    f()
}

#[cfg(test)]
mod tests;
