/// Acquire before opening a write transaction. Never wait for a sidecar
/// while holding a SQLite write transaction, including during recovery.
pub fn store_lock(path: &Path) -> io::Result<crate::storage::SidecarLock> {
    crate::storage::lock_sidecar(path, crate::storage::LOCK_WAIT, STORE_LOCK_POLL)
}

#[cfg(windows)]
use std::thread;
#[cfg(any(windows, test))]
use std::time::{Duration, SystemTime};
use std::{
    fs::{self, File, OpenOptions, Permissions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

/// Bounded retries when Windows open-file locks (AV/indexer/readers) block a rename.
/// Derived from `pingdotgg/t3code` (MIT, `packages/shared/src/atomicWrite.ts`): ~2 s cap.
#[cfg(windows)]
const LOCKED_RENAME_RETRIES: usize = 20;
/// Delay between bounded Windows rename retries.
#[cfg(windows)]
const LOCKED_RENAME_RETRY_DELAY_MS: u64 = 100;
#[cfg(windows)]
const WIN_ERROR_ACCESS_DENIED: i32 = 5;
#[cfg(windows)]
const WIN_ERROR_SHARING_VIOLATION: i32 = 32;
#[cfg(windows)]
const WIN_ERROR_LOCK_VIOLATION: i32 = 33;
#[cfg(unix)]
const DEFAULT_NEW_FILE_MODE: u32 = 0o600;
#[cfg(unix)]
const UNIX_PERM_MASK: u32 = 0o777;

mod private_file;
pub use private_file::private_dir;

pub const STORE_LOCK_POLL: std::time::Duration = std::time::Duration::from_millis(10);
mod atomic;
pub use atomic::*;
mod files;
pub use files::*;
#[cfg(any(test, feature = "test-support"))]
#[path = "test_support.rs"]
pub mod tests;
