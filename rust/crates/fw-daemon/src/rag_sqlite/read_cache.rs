//! Bounded raw lexical results per backend. Never cache permission decisions,
//! rendered responses, vector candidates, or the outcome of an embedding check.
use super::{RawRagProbeHit, query_scoped_terms, reader};
use std::collections::VecDeque;
use std::{
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_millis(750);
const MAX_TEXT: usize = 128 * 1024;

const MAX_ENTRIES: usize = 64;

type Generation = (u64, Option<u64>);

fn generation(index: &Path, docs: Option<&Path>) -> Option<Generation> {
    let docs = match docs {
        Some(path) => Some(reader::generation(path)?),
        None => None,
    };
    Some((reader::generation(index)?, docs))
}

#[derive(PartialEq, Clone, Copy)]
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

struct Entry {
    generation: Generation,
    mode: Mode,
    started: Instant,
    terms: Vec<String>,
    limit: usize,
    project: Option<String>,
    hits: Vec<RawRagProbeHit>,
}

#[derive(Default)]
pub(crate) struct SearchCache(Mutex<VecDeque<Entry>>);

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
        let before = generation(index, docs);
        if let Some(version) = before
            && let Ok(mut entries) = self.0.lock()
        {
            entries
                .retain(|entry| entry.started.elapsed() < TTL && entry.generation.0 == version.0);
            if let Some(entry) = entries.iter().rev().find(|e| {
                e.mode == mode
                    && e.generation == version
                    && e.limit == limit
                    && e.terms == terms
                    && e.project.as_deref() == project
            }) {
                return Some(entry.hits.clone());
            }
        }
        let hits = query()?;
        if let Some(before) = before
            && !hits.is_empty()
            && started.elapsed() < TTL
            && hits
                .iter()
                .map(|h| {
                    h.path.len() + h.snippet.len() + h.symbol.len() + h.source.len() + h.kind.len()
                })
                .sum::<usize>()
                + terms.iter().map(String::len).sum::<usize>()
                + project.map_or(0, str::len)
                <= MAX_TEXT
            && generation(index, docs).as_ref() == Some(&before)
            && let Ok(mut slot) = self.0.lock()
        {
            if slot.len() >= MAX_ENTRIES {
                slot.pop_front();
            }
            slot.push_back(Entry {
                mode,
                generation: before,
                started,
                terms: terms.to_vec(),
                limit,
                project: project.map(str::to_owned),
                hits: hits.clone(),
            });
        }
        Some(hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_generation_expires_and_tracks_wal_writes() {
        // Keep the same connection across checks despite unrelated parallel queries.
        reader::FIXTURE_POOL.set(Some(Default::default()));
        let dir = crate::storage::tests::temp_root("rag-generations");
        let path = dir.join("symbols.sqlite3");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE symbols(name TEXT, file TEXT);
            CREATE INDEX names ON symbols(name);
            INSERT INTO symbols VALUES ('router', 'first.rs')",
        )
        .unwrap();
        let cache = SearchCache::default();
        let search = || {
            cache
                .query(&path, None, &["router".to_owned()], 1, None)
                .unwrap()
        };
        assert_eq!(search()[0].path, "first.rs");
        let old = cache.0.lock().unwrap().back().unwrap().started;
        assert_eq!(search()[0].path, "first.rs");
        assert_eq!(cache.0.lock().unwrap().back().unwrap().started, old);
        cache.0.lock().unwrap().back_mut().unwrap().started -= TTL;
        assert_eq!(search()[0].path, "first.rs");
        assert!(cache.0.lock().unwrap().back().unwrap().started > old);
        db.execute_batch("UPDATE symbols SET file='second.rs'; CREATE TABLE changed(id INTEGER);")
            .unwrap();
        assert_eq!(search()[0].path, "second.rs");
        db.execute_batch("PRAGMA journal_mode=WAL; UPDATE symbols SET file='wal.rs';")
            .unwrap();
        assert_eq!(search()[0].path, "wal.rs");
        let other = cache
            .query(&path, None, &["router".into()], 2, None)
            .unwrap();
        assert_eq!(other[0].path, "wal.rs");
        assert_eq!(cache.0.lock().unwrap().len(), 2);
        let terms = ["router".to_owned()];
        let key = Key {
            index: &path,
            docs: None,
            terms: &terms,
            limit: 1,
            project: None,
            mode: Mode::Symbols,
        };
        assert!(cache.get_or_query(key, || None).is_none());
        let wal_key = Key {
            index: &path,
            docs: None,
            terms: &terms,
            limit: 1,
            project: None,
            mode: Mode::Excerpts,
        };
        let cached = cache.get_or_query(wal_key, || panic!("expected WAL cache hit"));
        assert_eq!(cached.unwrap()[0].path, "wal.rs");
        db.execute_batch("UPDATE symbols SET file='latest.rs'")
            .unwrap();
        assert_eq!(search()[0].path, "latest.rs");
        reader::FIXTURE_POOL.take();
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }
}
