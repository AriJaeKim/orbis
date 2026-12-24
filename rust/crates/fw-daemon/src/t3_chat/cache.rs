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
    let db = open(dir).ok()?;
    // `data_version` only reports commits by others outside a transaction.
    db.execute_batch("ROLLBACK").ok()?;
    // Every caller waits on the same lock. A busy database is read without the cache.
    db.busy_timeout(Duration::from_millis(5)).ok()?;
    let version = data_version(&db).ok()?;
    Some((db, file, version))
}

impl State {
    /// The current database state, after dropping answers from an older one. Slots that end
    /// here move to `gone`, so that the caller closes their databases without the lock.
    fn revision(&mut self, dir: &Path, gone: &mut Vec<Slot>) -> Option<u64> {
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
            gone.extend(self.slots.remove(dir));
        }
        // Without the reaper nothing would close an unused database, so do not open one.
        if !self.reaping {
            self.reaping = spawn_reaper();
            if !self.reaping {
                return None;
            }
        }
        let (watch, file, version) = watch(dir)?;
        if self.slots.len() >= MAX_FOLDERS
            && let Some(oldest) =
                self.slots.iter().min_by_key(|(_, slot)| slot.used).map(|(dir, _)| dir.clone())
        {
            gone.extend(self.slots.remove(&oldest));
        }
        self.revisions += 1;
        let revision = self.revisions;
        self.slots.insert(
            dir.to_owned(),
            Slot { watch, file, version, revision, used: now, entries: BTreeMap::new() },
        );
        Some(revision)
    }

    /// Remove and return every slot that was not used for `idle`.
    fn expired(&mut self, idle: Duration) -> BTreeMap<PathBuf, Slot> {
        let (gone, kept) = std::mem::take(&mut self.slots)
            .into_iter()
            .partition(|(_, slot)| slot.used.elapsed() >= idle);
        self.slots = kept;
        gone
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

#[cfg(test)]
thread_local! { static FAIL_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

fn spawn_reaper() -> bool {
    #[cfg(test)]
    if FAIL_SPAWN.get() {
        return false;
    }
    std::thread::Builder::new().name("t3-read-cache".into()).spawn(reap).is_ok()
}

fn reap() {
    loop {
        std::thread::sleep(REAP_EVERY);
        let mut state = state();
        let gone = state.expired(IDLE);
        state.reaping = !state.slots.is_empty();
        let done = !state.reaping;
        drop(state);
        // Closing a database can be slow. Readers must not wait for it.
        drop(gone);
        if done {
            return;
        }
    }
}

/// Answer from memory while T3 has committed nothing since the last identical read.
/// `compute` opens its own transaction and runs without the lock.
pub(super) fn read(dir: &Path, key: String, compute: impl FnOnce() -> Response) -> Response {
    // Declared before the lock guard, so it is dropped after the guard on every path.
    let mut gone = Vec::new();
    // Take the revision before reading. A commit during the read then discards the entry.
    let revision = {
        let mut state = state();
        let revision = state.revision(dir, &mut gone);
        if revision.is_some()
            && let Some(body) = state.find(dir, &key)
        {
            return json_bytes_response(200, body);
        }
        revision
    };
    drop(gone);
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
    let mut gone = Vec::new();
    state().revision(dir, &mut gone)
}

/// Drop every answer and close the database.
pub(crate) fn forget(dir: &Path) {
    let slot = state().slots.remove(dir);
    drop(slot);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> crate::storage::tests::TempDir {
        let dir = crate::storage::tests::TempDir::new("t3-read-slots");
        let db = Connection::open(dir.path().join("statev2.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE t(x)").unwrap();
        dir
    }

    #[test]
    fn a_failed_reaper_start_keeps_no_database_open() {
        let dir = folder();
        let (mut state, mut gone) = (State::default(), Vec::new());
        FAIL_SPAWN.set(true);
        assert_eq!(state.revision(dir.path(), &mut gone), None);
        assert!(state.slots.is_empty() && gone.is_empty() && !state.reaping);
        // Windows refuses this while a handle is open.
        std::fs::rename(dir.path().join("statev2.sqlite"), dir.path().join("moved")).unwrap();
        std::fs::rename(dir.path().join("moved"), dir.path().join("statev2.sqlite")).unwrap();
        FAIL_SPAWN.set(false);
        assert!(state.revision(dir.path(), &mut gone).is_some());
        assert_eq!(state.slots.len(), 1);
    }

    #[test]
    fn ended_slots_are_handed_back_instead_of_closed_under_the_lock() {
        // `reaping` is set, so no thread starts for this private state.
        let mut state = State { reaping: true, ..State::default() };
        let mut gone = Vec::new();
        let dirs: Vec<_> = (0..=MAX_FOLDERS).map(|_| folder()).collect();
        for dir in &dirs {
            assert!(state.revision(dir.path(), &mut gone).is_some());
        }
        assert_eq!((state.slots.len(), gone.len()), (MAX_FOLDERS, 1));
        assert!(!state.slots.contains_key(dirs[0].path()));
        assert!(state.expired(IDLE).is_empty());
        assert_eq!(state.expired(Duration::ZERO).len(), MAX_FOLDERS);
        assert!(state.slots.is_empty());
    }
}
