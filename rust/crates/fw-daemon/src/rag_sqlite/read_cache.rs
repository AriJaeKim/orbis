//! One bounded lexical result per backend. Never cache permission decisions,
//! rendered responses, vector candidates, or the outcome of an embedding check.
use super::{RawRagProbeHit, SQLITE_SIDECAR_SUFFIXES, query_scoped_terms};
use crate::storage::{is_reparse_or_symlink, regular_exists_no_follow};
use std::{
    path::Path,
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

const TTL: Duration = Duration::from_millis(750);
const MAX_TEXT: usize = 128 * 1024;

#[derive(PartialEq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
}

fn stamp(path: &Path) -> Option<Stamp> {
    // WAL and rollback journals can contain committed changes without a
    // corresponding main-file timestamp change. Let SQLite handle them.
    for suffix in SQLITE_SIDECAR_SUFFIXES {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        if regular_exists_no_follow(Path::new(&name)).ok()? {
            return None;
        }
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || is_reparse_or_symlink(&meta) {
        return None;
    }
    Some(Stamp {
        len: meta.len(),
        modified: meta.modified().ok()?,
        created: meta.created().ok(),
    })
}

type Generation = (Stamp, Option<Stamp>);

fn generation(index: &Path, docs: Option<&Path>) -> Option<Generation> {
    let docs = match docs {
        Some(path) => Some(stamp(path)?),
        None => None,
    };
    Some((stamp(index)?, docs))
}

struct Entry {
    generation: Generation,
    started: Instant,
    terms: Vec<String>,
    limit: usize,
    project: Option<String>,
    hits: Vec<RawRagProbeHit>,
}

#[derive(Default)]
pub(crate) struct SearchCache(Mutex<Option<Entry>>);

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
        let started = Instant::now();
        let before = generation(index, docs);
        if let Ok(mut slot) = self.0.lock()
            && let Some(entry) = slot.as_ref()
        {
            if entry.started.elapsed() >= TTL || Some(&entry.generation) != before.as_ref() {
                *slot = None;
            } else if entry.limit == limit
                && entry.terms == terms
                && entry.project.as_deref() == project
            {
                return Some(entry.hits.clone());
            }
        }
        let hits = query_scoped_terms(index, docs, terms, limit, project, true)?;
        if let Some(before) = before
            && !hits.is_empty()
            && started.elapsed() < TTL
            && hits
                .iter()
                .map(|h| {
                    h.path.len() + h.snippet.len() + h.symbol.len() + h.source.len() + h.kind.len()
                })
                .sum::<usize>()
                <= MAX_TEXT
            && generation(index, docs).as_ref() == Some(&before)
            && let Ok(mut slot) = self.0.lock()
        {
            *slot = Some(Entry {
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
    fn lexical_generation_expires_and_bypasses_active_writers() {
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
        let old = cache.0.lock().unwrap().as_ref().unwrap().started;
        assert_eq!(search()[0].path, "first.rs");
        assert_eq!(cache.0.lock().unwrap().as_ref().unwrap().started, old);
        cache.0.lock().unwrap().as_mut().unwrap().started -= TTL;
        assert_eq!(search()[0].path, "first.rs");
        assert!(cache.0.lock().unwrap().as_ref().unwrap().started > old);
        db.execute_batch("UPDATE symbols SET file='second.rs'; CREATE TABLE changed(id INTEGER);")
            .unwrap();
        assert_eq!(search()[0].path, "second.rs");
        db.execute_batch("PRAGMA journal_mode=WAL; UPDATE symbols SET file='wal.rs';")
            .unwrap();
        assert_eq!(search()[0].path, "wal.rs");
        assert!(cache.0.lock().unwrap().is_none());
        db.execute_batch("UPDATE symbols SET file='latest.rs'")
            .unwrap();
        assert_eq!(search()[0].path, "latest.rs");
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }
}
