//! Warm answers for repeated T3 reads.
//!
//! One read-only connection per T3 state folder stays open without a transaction, so
//! `PRAGMA data_version` reports every commit made by T3. That check costs microseconds.
//! The queries behind an answer only run again after a commit.
use super::*;
use crate::http::json_bytes_response;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Instant,
};

const MAX_FOLDERS: usize = 16;
const MAX_ENTRIES: usize = 64;
const MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(30);
// An open handle stops Windows from replacing the database, so do not keep it once polling ends.
const IDLE: Duration = Duration::from_secs(30);
const REAP_EVERY: Duration = Duration::from_secs(10);

struct Entry {
    body: Vec<u8>,
    stored: Instant,
    used: Instant,
}

struct Slot {
    watch: Connection,
    file: FileId,
    version: i64,
    /// Identifies this database state. It is never reused, even after the slot is dropped.
    revision: u64,
    used: Instant,
    entries: BTreeMap<String, Entry>,
}

#[derive(Default)]
struct State {
    slots: BTreeMap<PathBuf, Slot>,
    revisions: u64,
    reaping: bool,
}

static STATE: Mutex<State> = Mutex::new(State { slots: BTreeMap::new(), revisions: 0, reaping: false });

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Detects a replaced file. Windows refuses to replace it while `watch` is open.
#[derive(PartialEq, Eq)]
struct FileId(u64, u64);

fn file_id(dir: &Path) -> Option<FileId> {
    // Only stat the file. Closing another handle to it would drop SQLite's POSIX locks.
    let meta = std::fs::metadata(dir.join("statev2.sqlite")).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(FileId(meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        Some(FileId(0, 0))
    }
}

fn data_version(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("PRAGMA data_version", [], |row| row.get(0))
}

fn watch(dir: &Path) -> Option<(Connection, FileId, i64)> {
    let file = file_id(dir)?;
    let db =
        Connection::open_with_flags(dir.join("statev2.sqlite"), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?;
    // Every caller waits on the same lock. A busy database is read without the cache.
    db.busy_timeout(Duration::from_millis(5)).ok()?;
    let version = data_version(&db).ok()?;
    Some((db, file, version))
}

impl State {
    /// The current database state, after dropping answers from an older one.
    fn revision(&mut self, dir: &Path) -> Option<u64> {
        let now = Instant::now();
        if let Some(slot) = self.slots.get_mut(dir) {
            if file_id(dir).is_some_and(|file| file == slot.file)
                && let Ok(version) = data_version(&slot.watch)
            {
                slot.used = now;
                if version != slot.version {
                    self.revisions += 1;
                    slot.version = version;
                    slot.revision = self.revisions;
                    slot.entries.clear();
                }
                return Some(slot.revision);
            }
            self.slots.remove(dir);
        }
        let (watch, file, version) = watch(dir)?;
        if self.slots.len() >= MAX_FOLDERS
            && let Some(oldest) =
                self.slots.iter().min_by_key(|(_, slot)| slot.used).map(|(dir, _)| dir.clone())
        {
            self.slots.remove(&oldest);
        }
        self.revisions += 1;
        let revision = self.revisions;
        self.slots.insert(
            dir.to_owned(),
            Slot { watch, file, version, revision, used: now, entries: BTreeMap::new() },
        );
        if !self.reaping {
            self.reaping =
                std::thread::Builder::new().name("t3-read-cache".into()).spawn(reap).is_ok();
        }
        Some(revision)
    }

    fn find(&mut self, dir: &Path, key: &str) -> Option<Vec<u8>> {
        let now = Instant::now();
        let entry = self.slots.get_mut(dir)?.entries.get_mut(key)?;
        if now.duration_since(entry.stored) >= TTL {
            return None;
        }
        entry.used = now;
        Some(entry.body.clone())
    }

    fn store(&mut self, dir: &Path, key: String, revision: u64, body: &[u8]) {
        if body.len() > MAX_ENTRY_BYTES {
            return;
        }
        let Some(slot) = self.slots.get_mut(dir).filter(|slot| slot.revision == revision) else {
            return;
        };
        let now = Instant::now();
        let entries = &mut slot.entries;
        entries.insert(key, Entry { body: body.to_vec(), stored: now, used: now });
        while entries.len() > MAX_ENTRIES
            || entries.values().map(|entry| entry.body.len()).sum::<usize>() > MAX_TOTAL_BYTES
        {
            let Some(oldest) =
                entries.iter().min_by_key(|(_, entry)| entry.used).map(|(key, _)| key.clone())
            else {
                return;
            };
            entries.remove(&oldest);
        }
    }
}

fn reap() {
    loop {
        std::thread::sleep(REAP_EVERY);
        let mut state = state();
        state.slots.retain(|_, slot| slot.used.elapsed() < IDLE);
        if state.slots.is_empty() {
            state.reaping = false;
            return;
        }
    }
}

/// Answer from memory while T3 has committed nothing since the last identical read.
/// `compute` opens its own transaction and runs without the lock.
pub(super) fn read(dir: &Path, key: String, compute: impl FnOnce() -> Response) -> Response {
    // Take the revision before reading. A commit during the read then discards the entry.
    let revision = {
        let mut state = state();
        let revision = state.revision(dir);
        if revision.is_some()
            && let Some(body) = state.find(dir, &key)
        {
            return json_bytes_response(200, body);
        }
        revision
    };
    let response = compute();
    if response.status == 200
        && let Some(revision) = revision
    {
        state().store(dir, key, revision, &response.body);
    }
    response
}

/// Identifies the current T3 database state, or `None` if it cannot be checked.
pub(crate) fn revision(dir: &Path) -> Option<u64> {
    state().revision(dir)
}

/// Drop every answer and close the database.
pub(crate) fn forget(dir: &Path) {
    let slot = state().slots.remove(dir);
    drop(slot);
}
