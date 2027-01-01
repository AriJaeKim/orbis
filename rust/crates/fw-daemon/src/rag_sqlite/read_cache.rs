//! Bounded raw lexical results per backend. Never cache permission decisions,
//! rendered responses, vector candidates, or the outcome of an embedding check.
use super::{RawRagProbeHit, query_scoped_terms, reader};
use std::collections::VecDeque;
use std::mem::size_of_val;
use std::{
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

const TTL_MS: u64 = 750;
const TTL: Duration = Duration::from_millis(TTL_MS);
const MAX_ENTRY_BYTES: usize = 128 * 1024;
const MAX_CACHE_BYTES: usize = 4 * 1024 * 1024;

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
    bytes: usize,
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
            entries.retain(|entry| {
                let docs_match = match (entry.generation.1, version.1) {
                    (Some(entry_docs), Some(current_docs)) => entry_docs == current_docs,
                    _ => true,
                };
                entry.started.elapsed() < TTL && entry.generation.0 == version.0 && docs_match
            });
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
        // Charge the cloned strings and their containers, including empty fields.
        let bytes = size_of::<Entry>()
            + size_of_val(terms)
            + terms.iter().map(String::len).sum::<usize>()
            + project.map_or(0, str::len)
            + size_of_val(hits.as_slice())
            + hits
                .iter()
                .map(|h| {
                    h.path.len() + h.snippet.len() + h.symbol.len() + h.source.len() + h.kind.len()
                })
                .sum::<usize>();
        if let Some(before) = before
            && !hits.is_empty()
            && started.elapsed() < TTL
            && bytes <= MAX_ENTRY_BYTES
            && generation(index, docs).as_ref() == Some(&before)
            && let Ok(mut slot) = self.0.lock()
        {
            let mut total = slot.iter().map(|e| e.bytes).sum::<usize>() + bytes;
            while slot.len() >= MAX_ENTRIES || total > MAX_CACHE_BYTES {
                total -= slot.pop_front().expect("a single entry fits").bytes;
            }
            slot.push_back(Entry {
                bytes,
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
    fn large_results_evict_oldest_before_the_entry_count_limit() {
        reader::FIXTURE_POOL.set(Some(Default::default()));
        let dir = crate::storage::tests::TempDir::new("rag-cache-budget");
        let index = dir.path().join("symbols.sqlite3");
        rusqlite::Connection::open(&index)
            .unwrap()
            .execute_batch("CREATE TABLE symbols(name TEXT)")
            .unwrap();
        let cache = SearchCache::default();
        let hit: RawRagProbeHit = serde_json::from_value(serde_json::json!({
            "path":"a.rs","snippet":"x".repeat(MAX_ENTRY_BYTES - 1024)
        }))
        .unwrap();
        for i in 0..40 {
            let key = Key {
                index: &index,
                docs: None,
                terms: &[i.to_string()],
                limit: 1,
                project: None,
                mode: Mode::Excerpts,
            };
            assert_eq!(
                cache
                    .get_or_query(key, || Some(vec![hit.clone()]))
                    .unwrap()
                    .len(),
                1
            );
        }
        let entries = cache.0.lock().unwrap();
        assert_eq!(entries.len(), 32);
        assert_eq!(entries.front().unwrap().terms, ["8"]);
        assert!(entries.iter().map(|e| e.bytes).sum::<usize>() <= MAX_CACHE_BYTES);
        reader::FIXTURE_POOL.take();
    }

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

    #[test]
    fn docs_generation_change_evicts_stale_docs_entries_without_dropping_symbol_entries() {
        reader::FIXTURE_POOL.set(Some(Default::default()));
        let dir = crate::storage::tests::temp_root("rag-docs-generations");
        let sym_path = dir.join("symbols.sqlite3");
        let docs_path = dir.join("docs.sqlite3");
        let sym_db = rusqlite::Connection::open(&sym_path).unwrap();
        sym_db
            .execute_batch(
                "CREATE TABLE symbols(name TEXT, file TEXT);
                INSERT INTO symbols VALUES ('router', 'sym.rs');",
            )
            .unwrap();
        let docs_db = rusqlite::Connection::open(&docs_path).unwrap();
        docs_db
            .execute_batch(
                "CREATE TABLE chunks(path TEXT, body TEXT);
                INSERT INTO chunks VALUES ('doc1.md', 'router guide');",
            )
            .unwrap();

        let cache = SearchCache::default();
        let terms = ["router".to_owned()];
        let sample_hit = |p: &str| {
            vec![RawRagProbeHit {
                path: p.into(),
                symbol: String::new(),
                snippet: p.into(),
                source: "orbis".into(),
                kind: "doc".into(),
                lines: 1,
                score: Some(1.0),
                tokens_est: 4,
                file_tokens_est: Some(10),
            }]
        };

        // Insert a symbols-only entry and a docs-bearing entry.
        let sym_key = Key {
            index: &sym_path,
            docs: None,
            terms: &terms,
            limit: 1,
            project: None,
            mode: Mode::Symbols,
        };
        assert_eq!(
            cache.get_or_query(sym_key, || Some(sample_hit("sym.rs"))).unwrap()[0].path,
            "sym.rs"
        );
        let doc_key = Key {
            index: &sym_path,
            docs: Some(&docs_path),
            terms: &terms,
            limit: 1,
            project: None,
            mode: Mode::Probe,
        };
        assert_eq!(
            cache.get_or_query(doc_key, || Some(sample_hit("doc1.md"))).unwrap()[0].path,
            "doc1.md"
        );
        assert_eq!(cache.0.lock().unwrap().len(), 2);

        // Mutate docs.sqlite3 only; symbols generation stays unchanged.
        docs_db
            .execute_batch("UPDATE chunks SET path='doc2.md';")
            .unwrap();
        let refreshed_doc_key = Key {
            index: &sym_path,
            docs: Some(&docs_path),
            terms: &terms,
            limit: 1,
            project: None,
            mode: Mode::Probe,
        };
        assert_eq!(
            cache
                .get_or_query(refreshed_doc_key, || Some(sample_hit("doc2.md")))
                .unwrap()[0]
                .path,
            "doc2.md"
        );
        // Stale doc1.md entry was evicted while sym.rs and fresh doc2.md remain (len == 2).
        let entries = cache.0.lock().unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|e| e.hits[0].path == "sym.rs"));
        assert!(entries.iter().any(|e| e.hits[0].path == "doc2.md"));
        assert!(!entries.iter().any(|e| e.hits[0].path == "doc1.md"));
        drop(entries);

        reader::FIXTURE_POOL.take();
        drop(docs_db);
        drop(sym_db);
        let _ = std::fs::remove_dir_all(dir);
    }
}
