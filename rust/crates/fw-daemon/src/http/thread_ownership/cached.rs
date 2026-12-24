//! Parsed copies of the ownership files and encoded answers, for repeated reads.
//! Writers never use these copies: they read the files again under the writer lock.
use super::*;
use crate::http::{etag, tagged_bytes};
use crate::web_host_routes::{Coding, negotiate};
use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime},
};

// A write inside one timestamp tick can keep the length and the modification time. Two
// seconds covers the coarsest file system. A younger file is read every time.
const SETTLED: Duration = Duration::from_secs(2);
const UNUSED: Duration = Duration::from_secs(300);
const MAX_SAVED_BYTES: u64 = 24 * 1024 * 1024;
const MAX_LINK_FILES: usize = 16;
const MAX_CHECKED: usize = 4096;
const MAX_ENCODED: usize = 32;
pub(super) const MAX_ENCODED_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
    inode: u64,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::symlink_metadata(path).ok().filter(|meta| meta.is_file())?;
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let inode = 0;
    Some(Stamp { len: meta.len(), modified: meta.modified().ok()?, created: meta.created().ok(), inode })
}

fn settled(stamp: &Stamp) -> bool {
    SystemTime::now().duration_since(stamp.modified).is_ok_and(|age| age >= SETTLED)
}

struct Kept<T> {
    stamp: Stamp,
    used: Instant,
    value: T,
}

type Files<T> = Mutex<BTreeMap<PathBuf, Kept<T>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Load `path`, or reuse the last result while the file is unchanged.
fn load<T: Clone>(
    files: &Files<T>,
    path: &Path,
    full: impl Fn(&BTreeMap<PathBuf, Kept<T>>) -> bool,
    read: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let before = stamp(path);
    if let Some(kept) = lock(files).get_mut(path)
        && Some(kept.stamp) == before
    {
        kept.used = Instant::now();
        return Ok(kept.value.clone());
    }
    let value = read()?;
    let mut files = lock(files);
    files.remove(path);
    // Keep the value only if the file did not change while it was read.
    if let Some(stamp) = before.filter(|before| settled(before) && self::stamp(path) == Some(*before)) {
        files.retain(|_, kept| kept.used.elapsed() < UNUSED);
        files.insert(path.to_owned(), Kept { stamp, used: Instant::now(), value: value.clone() });
        while full(&files) {
            let Some(oldest) = files.iter().min_by_key(|(_, kept)| kept.used).map(|(p, _)| p.clone())
            else {
                break;
            };
            files.remove(&oldest);
        }
    }
    Ok(value)
}

static LINK_FILES: Files<Arc<Links>> = Mutex::new(BTreeMap::new());

pub(super) fn links(dir: &Path) -> Result<Arc<Links>> {
    // A pending appointment must be settled first. Only the uncached path does that.
    if storage::regular_exists_no_follow(&dir.join(APPOINTMENT)).map_err(|_| failed())? {
        return super::links(dir).map(Arc::new);
    }
    load(&LINK_FILES, &dir.join(LINKS), |files| files.len() > MAX_LINK_FILES, || {
        super::links(dir).map(Arc::new)
    })
}

pub(super) fn read_history(dir: &Path, id: &str) -> Result<Value> {
    let bytes = storage::read(&snapshot(dir, id), MAX_BYTES).map_err(|_| failed())?;
    let data: Value = serde_json::from_slice(&bytes).map_err(|_| failed())?;
    let messages = data["messages"].as_array().ok_or_else(failed)?;
    if data["id"] != id
        || messages
            .iter()
            .any(|row| !row.is_object() || row.get("thread_id").is_some_and(|thread| thread != id))
    {
        return Err(failed());
    }
    Ok(data)
}

static SAVED: Files<Arc<Value>> = Mutex::new(BTreeMap::new());

pub(super) fn saved_history(dir: &Path, id: &str) -> Result<Arc<Value>> {
    load(
        &SAVED,
        &snapshot(dir, id),
        |files| files.values().map(|kept| kept.stamp.len).sum::<u64>() > MAX_SAVED_BYTES,
        || read_history(dir, id).map(Arc::new),
    )
}

static CHECKED: Files<()> = Mutex::new(BTreeMap::new());

#[cfg(test)]
pub(super) fn forget_files() {
    lock(&LINK_FILES).clear();
    lock(&SAVED).clear();
    lock(&CHECKED).clear();
    lock(&LISTS).clear();
}

/// Whether the snapshot can be read. The list does not need its messages.
pub(super) fn has_history(dir: &Path, id: &str) -> bool {
    load(&CHECKED, &snapshot(dir, id), |files| files.len() > MAX_CHECKED, || {
        read_history(dir, id).map(|_| ())
    })
    .is_ok()
}

/// Snapshots that decided the detached rows, and whether each could be read.
pub(super) type Checks = Vec<(String, bool)>;

/// Everything that determines the first list page, except the snapshots in `Checks`.
pub(super) struct ListKey {
    dir: PathBuf,
    revision: u64,
    links: Arc<Links>,
    source: blake3::Hash,
}

struct List {
    key: ListKey,
    checks: Checks,
    used: Instant,
    body: Vec<u8>,
}

static LISTS: Mutex<Vec<List>> = Mutex::new(Vec::new());
const MAX_LISTS: usize = 8;

impl ListKey {
    pub(super) fn new(dir: &Path, userdata: &Path, links: &Arc<Links>, source: &[u8]) -> Option<Self> {
        Some(Self {
            dir: dir.to_owned(),
            revision: t3_chat::cache::revision(userdata)?,
            links: Arc::clone(links),
            source: blake3::hash(source),
        })
    }

    fn matches(&self, other: &Self) -> bool {
        // `links` returns the same allocation only while the ownership file is unchanged.
        self.revision == other.revision
            && self.source == other.source
            && Arc::ptr_eq(&self.links, &other.links)
            && self.dir == other.dir
    }

    pub(super) fn find(&self) -> Option<Vec<u8>> {
        let (checks, body) = {
            let mut lists = lock(&LISTS);
            let list = lists.iter_mut().find(|list| list.key.matches(self))?;
            list.used = Instant::now();
            (list.checks.clone(), list.body.clone())
        };
        checks.iter().all(|(id, readable)| has_history(&self.dir, id) == *readable).then_some(body)
    }

    pub(super) fn keep(self, checks: Checks, body: &[u8]) {
        if body.len() > MAX_ENCODED_BYTES / MAX_LISTS {
            return;
        }
        let mut lists = lock(&LISTS);
        lists.retain(|list| !list.key.matches(&self) && list.used.elapsed() < UNUSED);
        if lists.len() >= MAX_LISTS
            && let Some(oldest) = lists.iter().enumerate().min_by_key(|(_, list)| list.used).map(|(at, _)| at)
        {
            lists.swap_remove(oldest);
        }
        lists.push(List { key: self, checks, used: Instant::now(), body: body.to_vec() });
    }
}

pub(super) struct Encoded {
    pub(super) bytes: Vec<u8>,
    pub(super) coding: Option<Coding>,
    pub(super) tag: String,
}

type Key = (blake3::Hash, Option<Coding>);
type Answers = Vec<(Key, Instant, Arc<Encoded>)>;

pub(super) fn keep(kept: &mut Answers, key: Key, encoded: &Arc<Encoded>) {
    kept.retain(|(k, used, _)| *k != key && used.elapsed() < UNUSED);
    // An oversized answer would push out every other one and then itself.
    if encoded.bytes.len() > MAX_ENCODED_BYTES {
        return;
    }
    kept.push((key, Instant::now(), Arc::clone(encoded)));
    while kept.len() > MAX_ENCODED
        || kept.iter().map(|(.., entry)| entry.bytes.len()).sum::<usize>() > MAX_ENCODED_BYTES
    {
        let oldest = kept.iter().enumerate().min_by_key(|(_, (_, used, _))| *used).map(|(at, _)| at);
        kept.swap_remove(oldest.unwrap_or(0));
    }
}

/// Like `tagged_json`, but compress and tag each distinct body once.
pub(super) fn tagged(head: &Head, body: Vec<u8>) -> Response {
    static ENCODED: Mutex<Answers> = Mutex::new(Vec::new());
    let coding = (head.method != "HEAD")
        .then(|| negotiate(head.accept_encoding.as_deref(), body.len()))
        .flatten();
    let key = (blake3::hash(&body), coding);
    let found = lock(&ENCODED).iter_mut().find(|(k, ..)| *k == key).map(|(_, used, found)| {
        *used = Instant::now();
        Arc::clone(found)
    });
    let encoded = found.unwrap_or_else(|| {
        let compressed = coding.and_then(|coding| Some((coding.compress(&body).ok()?, coding)));
        let (bytes, coding) = match compressed {
            Some((bytes, coding)) => (bytes, Some(coding)),
            None => (body, None),
        };
        let encoded = Arc::new(Encoded { tag: etag(&bytes), bytes, coding });
        keep(&mut lock(&ENCODED), key, &encoded);
        encoded
    });
    tagged_bytes(head, &encoded.bytes, encoded.coding.map(Coding::name), &encoded.tag, "no-store")
}
