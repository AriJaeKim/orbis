//! Subscription quotas, API rate limits, and offline usage accounting.
//!
//! Provider probes accept explicit inputs. The normalized output carries no paths,
//! account identifiers, credentials, or provider error bodies.

// Unify features across the workspace builds managed by Hakari.
use fw_workspace_hack as _;

pub mod antigravity_usage_limits;
mod byok;
pub mod claude_usage_limits;
mod compact;
pub mod credential_pool;
mod io;
mod ledger;
mod meter;
mod process;
pub mod pty_query_responder;
pub mod resource_monitor;
pub mod transcript_reader;

pub use byok::ApiHeaders;
pub use compact::{
    COMPACT_SNAPSHOT_VERSION, UNKNOWN, compact_snapshot_json, compact_snapshot_value,
    compact_window,
};
pub use io::MAX_QUOTA_RESPONSE_BYTES;
pub use ledger::{
    Ledger, LedgerError, LedgerFormat, PromptCacheSummary, TokenCounts, UsageEntry, UsageSource,
    read_ledger, read_ledger_file,
};
pub use meter::{
    Meter, MeterError, MeterLimits, MeterSource, Provider, Window, poll, poll_antigravity_usage,
    read_codex_rate_limits, read_codex_rate_limits_with_home,
};
pub use process::ChildGuard;
pub use process::stop::{
    STOP_GRACE_MS, STOP_POLL_MS, SURVIVOR_SETTLE_MS, StopRequest, Survivors, kill_slot_and_report,
    stop_and_report,
};
pub use transcript_reader::{
    CacheLoad, GUARD_BYTES, IncrementalScan, MAX_CACHE_BYTES, MAX_CACHED_FILES,
    SCAN_CACHE_FILE_NAME, SCAN_CACHE_VERSION, ScanCache,
};
