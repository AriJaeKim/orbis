//! Bounded raw lexical results per backend. Never cache permission decisions,
//! rendered responses, vector candidates, or the outcome of an embedding check.
use super::{RawRagProbeHit, query_scoped_terms, reader};
use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::mem::size_of_val;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const TTL_MS: u64 = 750;
const TTL: Duration = Duration::from_millis(TTL_MS);
const MAX_ENTRY_BYTES: usize = 128 * 1024;
const MAX_CACHE_BYTES: usize = 4 * 1024 * 1024;

const MAX_ENTRIES: usize = 64;

type Generation = (u64, Option<u64>);

struct GenSnapshot {
    generation: Generation,
    index_stamp: reader::Stamp,
    docs_stamp: Option<reader::Stamp>,
}

fn generation_snapshot(index: &Path, docs: Option<&Path>) -> Option<GenSnapshot> {
    let (docs_gen, docs_stamp) = match docs {
        Some(path) => {
            let (g, s) = reader::generation_with_stamp(path)?;
            (Some(g), Some(s))
        }
        None => (None, None),
    };
    let (index_gen, index_stamp) = reader::generation_with_stamp(index)?;
    Some(GenSnapshot {
        generation: (index_gen, docs_gen),
        index_stamp,
        docs_stamp,
    })
}

#[derive(PartialEq, Eq, Hash, Clone, Copy)]
pub(crate) enum Mode {
    Excerpts,
    Symbols,
    Probe,
}

pub(crate) struct Key<'a> {
    pub index: &'a Path,
    pub docs: Option<&'a Path>,
    pub terms: &'a [String],
    pub limit: usize,
    pub project: Option<&'a str>,
    pub mode: Mode,
}

#[derive(Clone)]
struct OwnedKey {
    index: PathBuf,
    docs: Option<PathBuf>,
    mode: Mode,
    limit: usize,
    project: Option<String>,
    terms: Vec<String>,
}

impl OwnedKey {
    fn from_key(key: &Key<'_>) -> Self {
        Self {
            index: key.index.to_path_buf(),
            docs: key.docs.map(Path::to_path_buf),
            mode: key.mode,
            limit: key.limit,
            project: key.project.map(str::to_owned),
            terms: key.terms.to_vec(),
        }
    }
}

trait KeyParts {
    fn key_parts(&self) -> (&Path, Option<&Path>, Mode, usize, Option<&str>, &[String]);
}

impl KeyParts for OwnedKey {
    fn key_parts(&self) -> (&Path, Option<&Path>, Mode, usize, Option<&str>, &[String]) {
        (
            self.index.as_path(),
            self.docs.as_deref(),
            self.mode,
            self.limit,
            self.project.as_deref(),
            self.terms.as_slice(),
        )
    }
}

impl KeyParts for Key<'_> {
    fn key_parts(&self) -> (&Path, Option<&Path>, Mode, usize, Option<&str>, &[String]) {
        (
            self.index,
            self.docs,
            self.mode,
            self.limit,
            self.project,
            self.terms,
        )
    }
}

impl PartialEq for OwnedKey {
    fn eq(&self, other: &Self) -> bool {
        self.key_parts() == other.key_parts()
    }
}

impl Eq for OwnedKey {}

impl Hash for OwnedKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key_parts().hash(state);
    }
}

impl PartialEq for dyn KeyParts + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.key_parts() == other.key_parts()
    }
}

impl Eq for dyn KeyParts + '_ {}

impl Hash for dyn KeyParts + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key_parts().hash(state);
    }
}

impl<'a> Borrow<dyn KeyParts + 'a> for Arc<OwnedKey> {
    fn borrow(&self) -> &(dyn KeyParts + 'a) {
        &**self
    }
}

struct Entry {
    bytes: usize,
    generation: Generation,
    started: Instant,
    hits: Vec<RawRagProbeHit>,
    #[cfg(test)]
    terms: Vec<String>,
}

struct Node {
    key: Arc<OwnedKey>,
    entry: Entry,
    prev: Option<usize>,
    next: Option<usize>,
}

/// O(1) lookup, promotion, and byte/entry-bounded LRU eviction using an
/// intrusive doubly-linked list backed by a reusable slot vector.
#[derive(Default)]
struct LruCache {
    map: HashMap<Arc<OwnedKey>, usize>,
    nodes: Vec<Option<Node>>,
    free: Vec<usize>,
    /// Least recently used node (evicted first).
    head: Option<usize>,
    /// Most recently used node.
    tail: Option<usize>,
    total_bytes: usize,
    last_sym_gen: Option<u64>,
    last_docs_gen: Option<u64>,
}

impl LruCache {
    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg(test)]
    fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    fn unlink(&mut self, idx: usize) {
        let (prev, next) = {
            let node = self.nodes[idx].as_ref().expect("live LRU node");
            (node.prev, node.next)
        };
        match prev {
            Some(p) => self.nodes[p].as_mut().expect("prev node").next = next,
            None => self.head = next,
        }
        match next {
            Some(n) => self.nodes[n].as_mut().expect("next node").prev = prev,
            None => self.tail = prev,
        }
        let node = self.nodes[idx].as_mut().expect("live LRU node");
        node.prev = None;
        node.next = None;
    }

    fn push_tail(&mut self, idx: usize) {
        let old_tail = self.tail;
        let node = self.nodes[idx].as_mut().expect("live LRU node");
        node.prev = old_tail;
        node.next = None;
        match old_tail {
            Some(t) => self.nodes[t].as_mut().expect("tail node").next = Some(idx),
            None => self.head = Some(idx),
        }
        self.tail = Some(idx);
    }

    fn touch(&mut self, idx: usize) {
        if self.tail == Some(idx) {
            return;
        }
        self.unlink(idx);
        self.push_tail(idx);
    }

    fn remove_idx(&mut self, idx: usize) -> Option<Entry> {
        self.unlink(idx);
        let node = self.nodes[idx].take()?;
        self.map.remove(&node.key);
        self.total_bytes = self.total_bytes.saturating_sub(node.entry.bytes);
        self.free.push(idx);
        Some(node.entry)
    }

    fn evict_for_generation(&mut self, version: Generation) {
        let sym_changed = self.last_sym_gen.is_some_and(|g| g != version.0);
        let docs_changed = matches!((self.last_docs_gen, version.1), (Some(prev), Some(cur)) if prev != cur);
        if sym_changed || docs_changed {
            let mut cur = self.head;
            while let Some(idx) = cur {
                let (next, stale) = {
                    let node = self.nodes[idx].as_ref().expect("live LRU node");
                    let e = &node.entry;
                    let docs_match = match (e.generation.1, version.1) {
                        (Some(entry_docs), Some(current_docs)) => entry_docs == current_docs,
                        _ => true,
                    };
                    (
                        node.next,
                        e.started.elapsed() >= TTL || e.generation.0 != version.0 || !docs_match,
                    )
                };
                if stale {
                    self.remove_idx(idx);
                }
                cur = next;
            }
        }
        self.last_sym_gen = Some(version.0);
        if version.1.is_some() {
            self.last_docs_gen = version.1;
        }
    }

    fn get(&mut self, key: &Key<'_>, version: Generation) -> Option<Vec<RawRagProbeHit>> {
        self.evict_for_generation(version);
        let lookup: &dyn KeyParts = key;
        let idx = *self.map.get(lookup)?;
        let valid = {
            let entry = &self.nodes[idx].as_ref().expect("live LRU node").entry;
            entry.started.elapsed() < TTL && entry.generation == version
        };
        if !valid {
            self.remove_idx(idx);
            return None;
        }
        self.touch(idx);
        Some(self.nodes[idx].as_ref().expect("live LRU node").entry.hits.clone())
    }

    fn insert(&mut self, key: OwnedKey, entry: Entry) {
        let lookup: &dyn KeyParts = &key;
        if let Some(&existing_idx) = self.map.get(lookup) {
            self.remove_idx(existing_idx);
        }
        while (self.map.len() >= MAX_ENTRIES
            || self.total_bytes.saturating_add(entry.bytes) > MAX_CACHE_BYTES)
            && let Some(lru) = self.head
        {
            self.remove_idx(lru);
        }
        let idx = self.free.pop().unwrap_or_else(|| {
            self.nodes.push(None);
            self.nodes.len() - 1
        });
        let key = Arc::new(key);
        self.total_bytes = self.total_bytes.saturating_add(entry.bytes);
        self.map.insert(Arc::clone(&key), idx);
        self.nodes[idx] = Some(Node {
            key,
            entry,
            prev: None,
            next: None,
        });
        self.push_tail(idx);
    }

    #[cfg(test)]
    fn front(&self) -> Option<&Entry> {
        self.nodes[self.head?].as_ref().map(|n| &n.entry)
    }

    #[cfg(test)]
    fn back(&self) -> Option<&Entry> {
        self.nodes[self.tail?].as_ref().map(|n| &n.entry)
    }

    #[cfg(test)]
    fn back_mut(&mut self) -> Option<&mut Entry> {
        self.nodes[self.tail?].as_mut().map(|n| &mut n.entry)
    }

    #[cfg(test)]
    fn iter(&self) -> impl Iterator<Item = &Entry> {
        let mut cur = self.head;
        std::iter::from_fn(move || {
            let idx = cur?;
            let node = self.nodes[idx].as_ref()?;
            cur = node.next;
            Some(&node.entry)
        })
    }
}

#[derive(Default)]
pub(crate) struct SearchCache(Mutex<LruCache>);

impl SearchCache {
    // The owning LocalRagBackend fixes the index and optional sibling paths.
    pub(crate) fn query(
        &self,
        index: &Path,
        docs: Option<&Path>,
        terms: &[String],
        limit: usize,
        project: Option<&str>,
    ) -> Option<Vec<RawRagProbeHit>> {
        self.get_or_query(
            Key {
                index,
                docs,
                terms,
                limit,
                project,
                mode: Mode::Excerpts,
            },
            || query_scoped_terms(index, docs, terms, limit, project, true),
        )
    }

    pub(crate) fn get_or_query(
        &self,
        key: Key<'_>,
        query: impl FnOnce() -> Option<Vec<RawRagProbeHit>>,
    ) -> Option<Vec<RawRagProbeHit>> {
        let Key {
            index,
            docs,
            terms,
            limit,
            project,
            mode,
        } = key;
        let started = Instant::now();
        let before = generation_snapshot(index, docs);
        if let Some(snap) = before.as_ref()
            && let Ok(mut cache) = self.0.lock()
            && let Some(hits) = cache.get(&key, snap.generation)
        {
            return Some(hits);
        }
        let guard = before.as_ref().map(|snap| {
            let mut items = vec![(index.to_path_buf(), snap.generation.0, snap.index_stamp)];
            if let (Some(dp), Some(dg), Some(ds)) = (docs, snap.generation.1, snap.docs_stamp)
                && dp != index
            {
                items.push((dp.to_path_buf(), dg, ds));
            }
            reader::CaptureGuard::enter(items)
        });
        let hits = query()?;
        let post_check = guard.map(reader::CaptureGuard::finish);
        // Charge the shared Arc<OwnedKey> (including path/term/project allocations),
        // the node slot, map entry, and cloned hit payloads.
        let key_bytes = size_of::<OwnedKey>()
            + 2 * size_of::<usize>()
            + index.as_os_str().len()
            + docs.map_or(0, |p| p.as_os_str().len())
            + size_of_val(terms)
            + terms.iter().map(String::len).sum::<usize>()
            + project.map_or(0, str::len);
        let bytes = size_of::<Option<Node>>()
            + size_of::<(Arc<OwnedKey>, usize)>()
            + key_bytes
            + size_of_val(hits.as_slice())
            + hits
                .iter()
                .map(|h| {
                    h.path.len() + h.snippet.len() + h.symbol.len() + h.source.len() + h.kind.len()
                })
                .sum::<usize>();
        let unchanged = before.as_ref().is_some_and(|snap| match &post_check {
            Some(Ok(ok)) => *ok,
            Some(Err(unchecked)) => unchecked.iter().all(|path| {
                let expected = if path == index {
                    snap.generation.0
                } else {
                    match snap.generation.1 {
                        Some(g) => g,
                        None => return false,
                    }
                };
                reader::generation(path) == Some(expected)
            }),
            None => false,
        });
        if let Some(snap) = before
            && !hits.is_empty()
            && started.elapsed() < TTL
            && bytes <= MAX_ENTRY_BYTES
            && unchanged
            && let Ok(mut cache) = self.0.lock()
        {
            cache.insert(
                OwnedKey::from_key(&Key {
                    index,
                    docs,
                    terms,
                    limit,
                    project,
                    mode,
                }),
                Entry {
                    bytes,
                    generation: snap.generation,
                    started,
                    hits: hits.clone(),
                    #[cfg(test)]
                    terms: terms.to_vec(),
                },
            );
        }
        Some(hits)
    }
}

#[cfg(test)]
mod tests;
