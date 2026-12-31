//! Exclusive checkout. Never hold the pool lock across a query or a filesystem read.
use super::*;
use crate::storage::{FileStamp, file_stamp};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

mod recovery;

const MAX_IDLE: usize = 4;
type Pool = Mutex<VecDeque<Reader>>;
static IDLE: Pool = Mutex::new(VecDeque::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
thread_local! {
    pub(super) static FIXTURE_POOL: std::cell::RefCell<Option<Pool>> = const { std::cell::RefCell::new(None) };
}

fn with_pool<T>(f: impl FnOnce(&Pool) -> T) -> T {
    #[cfg(test)]
    return FIXTURE_POOL.with_borrow(|pool| f(pool.as_ref().unwrap_or(&IDLE)));
    #[cfg(not(test))]
    f(&IDLE)
}

#[derive(PartialEq)]
struct Stamp(FileStamp, Option<FileStamp>);

fn stamp(path: &Path) -> Option<Stamp> {
    let mut wal = None;
    for suffix in SQLITE_SIDECAR_SUFFIXES {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        let sidecar = Path::new(&name);
        if regular_exists_no_follow(sidecar).ok()? {
            match suffix {
                "-journal" => return None,
                "-wal" => wal = Some(file_stamp(sidecar)?),
                _ => {}
            }
        }
    }
    Some(Stamp(file_stamp(path)?, wal))
}

#[derive(Default)]
pub(super) struct Metadata {
    pub tables: Option<BTreeSet<String>>,
    columns: HashMap<&'static str, Vec<String>>,
    pub indexes: Option<Vec<Vec<String>>>,
    pub repos: Option<Vec<String>>,
    roots: HashMap<&'static str, BTreeMap<String, PathBuf>>,
}

impl Metadata {
    pub fn columns(&mut self, conn: &Connection, table: &'static str) -> Vec<String> {
        self.columns
            .entry(table)
            .or_insert_with(|| load_table_columns(conn, table))
            .clone()
    }
}

pub(super) struct Reader {
    path: PathBuf,
    stamp: Option<Stamp>,
    profile: memory_profile::SqliteMemoryProfile,
    version: i64,
    generation: u64,
    pub conn: Connection,
    pub meta: Metadata,
}

pub(super) struct Lease(Option<Reader>, Instant);

impl Lease {
    pub fn reader(&mut self) -> &mut Reader {
        self.0.as_mut().expect("live checkout")
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Some(reader) = self.0.take() else { return };
        if Instant::now() >= self.1
            || reader.stamp.is_none()
            || !reader.conn.is_autocommit()
            || std::thread::panicking()
            || crate::dynamic_rag::cancel::cancelled()
            || reader.stamp != stamp(&reader.path)
        {
            return;
        }
        with_pool(|idle| {
            let Ok(mut pool) = idle.lock() else { return };
            if pool.iter().any(|entry| entry.path == reader.path) {
                return;
            }
            let evicted = if pool.len() >= MAX_IDLE {
                pool.pop_front()
            } else {
                None
            };
            pool.push_back(reader);
            drop(pool);
            drop(evicted);
        });
    }
}

fn take_idle(path: &Path) -> Option<Reader> {
    with_pool(|idle| {
        let mut pool = idle.lock().ok()?;
        let index = pool.iter().position(|entry| entry.path == path)?;
        pool.remove(index)
    })
}

#[cfg(test)]
pub(crate) fn release_fixture(path: &Path) {
    drop(take_idle(path));
}

pub(super) fn checkout(path: &Path, deadline: Instant) -> Option<Lease> {
    checkout_once(path, deadline, true)
}

fn checkout_once(path: &Path, deadline: Instant, can_recover: bool) -> Option<Lease> {
    if Instant::now() >= deadline || crate::dynamic_rag::cancel::cancelled() {
        return None;
    }
    let before = stamp(path);
    let profile = memory_profile::active_profile();
    let cached = take_idle(path);
    let mut reader = match cached.filter(|r| r.stamp == before && r.profile == profile) {
        Some(mut r) => {
            super::reset_deadline(&mut r.conn, deadline)?;
            r
        }
        None => {
            if can_recover && matches!(before, Some(Stamp(_, Some(_)))) {
                recovery::check_wal_header(path, deadline)?;
            }
            Reader {
                conn: match open_readonly_sqlite(path, deadline) {
                    Some(conn) => conn,
                    None if can_recover => {
                        recovery::failed_open(path, deadline)?;
                        return checkout_once(path, deadline, false);
                    }
                    None => return None,
                },
                path: path.to_owned(),
                stamp: before,
                profile,
                version: -1,
                generation: 0,
                meta: Metadata::default(),
            }
        }
    };
    // data_version is comparable only on the same connection. It catches
    // same-length WAL rewrites even on filesystems with coarse timestamps.
    let version = match reader
        .conn
        .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
    {
        Ok(version) => version,
        Err(error) => {
            drop(reader);
            if !can_recover {
                return None;
            }
            recovery::rebuild(path, deadline, error.sqlite_error_code()?)?;
            return checkout_once(path, deadline, false);
        }
    };
    if version != reader.version {
        reader.version = version;
        reader.generation = NEXT.fetch_add(1, Ordering::Relaxed);
        reader.meta = Metadata::default();
    }
    Some(Lease(Some(reader), deadline))
}

pub(super) fn generation(path: &Path) -> Option<u64> {
    // A busy cache check must not consume the actual search budget.
    const CACHE_CHECK_MS: u64 = 10;
    let budget = Duration::from_millis(CACHE_CHECK_MS);
    #[cfg(test)]
    let budget = if FIXTURE_POOL.with_borrow(Option::is_some) {
        Duration::from_millis(SQLITE_QUERY_DEADLINE_MS)
    } else {
        budget
    };
    let mut lease = checkout(path, Instant::now() + budget)?;
    let reader = lease.reader();
    reader.stamp.as_ref().map(|_| reader.generation)
}

pub(crate) fn roots(
    path: &Path,
    table: &'static str,
    deadline: Instant,
) -> Option<BTreeMap<String, PathBuf>> {
    let mut lease = checkout(path, deadline)?;
    let reader = lease.reader();
    if let Some(roots) = reader.meta.roots.get(table) {
        return Some(roots.clone());
    }
    let roots = if reader.conn.table_exists(None, table).ok()? {
        crate::file_policy::registered_roots(&reader.conn, table).ok()?
    } else {
        BTreeMap::new()
    };
    reader.meta.roots.insert(table, roots.clone());
    Some(roots)
}

// Resolve only retained hits. A path alone identifies a file only on legacy
// schemas without a source column. A missing scoped row means unknown size.
pub(super) fn fill_file_tokens(conn: &Connection, fcols: &[String], hits: &mut [RawRagProbeHit]) {
    let Some(path_col) = first_col(fcols, &["file", "path"]) else {
        return;
    };
    if !has_col(fcols, "size") {
        return;
    }
    let source_col = first_col(fcols, &["repo", "root", "source"]);
    // One bound VALUES table, one scalar lookup per ranked path. The ordinal
    // preserves duplicates and LIMIT 1 semantics even on legacy schemas.
    let mut wanted: Vec<_> = hits
        .iter_mut()
        .filter(|h| h.file_tokens_est.is_none())
        .collect();
    if wanted.is_empty() {
        return;
    }
    let scope = source_col
        .map(|col| format!(r#" AND f."{col}" COLLATE BINARY = w.src"#))
        .unwrap_or_default();
    let rows = (0..wanted.len())
        .map(|i| format!("({i},?,?)"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        r#"WITH wanted(ord,p,src) AS (VALUES {rows})
        SELECT w.ord,(SELECT f.size FROM files f
          WHERE f."{path_col}" COLLATE BINARY = w.p{scope} LIMIT 1) FROM wanted w"#
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return;
    };
    let args = wanted
        .iter()
        .flat_map(|h| [h.path.as_str(), h.source.as_str()]);
    let Ok(mut rows) = stmt.query(params_from_iter(args)) else {
        return;
    };
    while let Ok(Some(row)) = rows.next() {
        if let Ok(i) = row.get::<_, u32>(0)
            && let Some(hit) = wanted.get_mut(i as usize)
        {
            hit.file_tokens_est = row
                .get::<_, i64>(1)
                .ok()
                .and_then(|n| u64::try_from(n).ok())
                .filter(|&sz| sz > 0)
                .map(|sz| (sz / CHARS_PER_TOKEN_EST).max(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_readers_share_at_most_four_mib_of_page_cache() {
        let dir = crate::storage::tests::TempDir::new("rag-idle");
        FIXTURE_POOL.set(Some(Default::default()));
        for n in 0..9 {
            let path = dir.path().join(format!("index-{n}.sqlite3"));
            Connection::open(&path)
                .unwrap()
                .execute_batch("CREATE TABLE t(x)")
                .unwrap();
            drop(checkout(&path, Instant::now() + Duration::from_secs(2)).unwrap());
        }
        let pool = FIXTURE_POOL.take().unwrap().into_inner().unwrap();
        assert_eq!(pool.len(), 4);
        let mut total = 0;
        for reader in pool {
            let pragma = |name| {
                reader
                    .conn
                    .pragma_query_value(None, name, |r| r.get::<_, i64>(0))
                    .unwrap()
            };
            let size = pragma("cache_size");
            assert!((-1024..0).contains(&size));
            total -= size;
            assert_eq!(pragma("trusted_schema"), 0);
            assert!((1..=500).contains(&pragma("busy_timeout")));
            #[cfg(windows)]
            assert_eq!(pragma("mmap_size"), 0);
        }
        assert!(total <= 4096);
    }

    #[test]
    fn wal_commit_invalidates_cached_roots_and_schema() {
        let dir = crate::storage::tests::temp_root("rag-reader-wal");
        let path = dir.join("symbols.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE repos(name TEXT, root TEXT)")
            .unwrap();
        db.execute(
            "INSERT INTO repos VALUES('demo', ?)",
            [dir.to_str().unwrap()],
        )
        .unwrap();
        let read = || roots(&path, "repos", Instant::now() + Duration::from_secs(1)).unwrap();
        assert_eq!(read()["demo"], dir);
        assert_eq!(read()["demo"], dir);
        let columns = || {
            let mut lease = checkout(&path, Instant::now() + Duration::from_secs(1)).unwrap();
            let reader = lease.reader();
            reader.meta.columns(&reader.conn, "repos")
        };
        assert_eq!(columns().len(), 2);
        db.execute_batch(
            "ALTER TABLE repos ADD COLUMN changed INTEGER; UPDATE repos SET name='new'",
        )
        .unwrap();
        assert_eq!(columns().len(), 3);
        assert!(!read().contains_key("demo"));
        assert_eq!(read()["new"], dir);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }
}
