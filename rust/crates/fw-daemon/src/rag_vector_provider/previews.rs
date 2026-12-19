//! Resolve each ranked candidate against its own source index.
use super::{CompactCollectionVectorProvider, FALLBACK_TOKENS_PER_LINE};
use crate::{
    rag_collections::{Domain, ShardHit},
    rag_sqlite::{first_col, load_table_columns, open_readonly_sqlite},
};
use std::{collections::BTreeMap, time::Instant};

pub(super) struct Preview {
    pub source: String,
    pub file: String,
    pub kind: &'static str,
    pub lines: i64,
    pub tokens_est: i64,
}

impl CompactCollectionVectorProvider {
    // Key by rank to preserve the complete collection key and stable tie ordering.
    pub(super) fn previews(
        &self,
        hits: &[ShardHit],
        deadline: Instant,
    ) -> Option<BTreeMap<usize, Preview>> {
        let mut found = BTreeMap::new();
        for (domain, table, kind) in [
            (Domain::Docs, "chunks", "chunk"),
            (Domain::Symbols, "symbols", "symbol"),
        ] {
            let candidates: Vec<_> = hits
                .iter()
                .enumerate()
                .filter(|(_, hit)| hit.key.domain == domain)
                .collect();
            if candidates.is_empty() {
                continue;
            }
            let marks = vec!["?"; candidates.len()].join(",");
            let mut checked = false;
            for db in &self.chunk_dbs {
                let conn = open_readonly_sqlite(db, deadline)?;
                let cols = load_table_columns(&conn, table);
                if cols.is_empty() {
                    continue;
                }
                let source = first_col(
                    &cols,
                    if domain == Domain::Docs {
                        &["root", "repo", "source"]
                    } else {
                        &["repo"]
                    },
                )?;
                let file = first_col(&cols, &["file", "path"])?;
                let start = first_col(&cols, &["start_line"]).unwrap_or("NULL");
                let end = first_col(&cols, &["end_line"]).unwrap_or("NULL");
                let tokens = first_col(&cols, &["token_estimate"]).unwrap_or("NULL");
                // One bounded batch per table. Match the row's project in Rust so even
                // NOCASE indexes cannot alias distinct projects or digests.
                let sql = format!(
                    "SELECT embed_digest, {source}, {file}, {start}, {end}, {tokens}
                     FROM {table} WHERE embed_digest COLLATE BINARY IN ({marks})"
                );
                let mut stmt = conn.prepare(&sql).ok()?;
                let mut rows = stmt
                    .query(rusqlite::params_from_iter(
                        candidates.iter().map(|(_, hit)| &hit.digest),
                    ))
                    .ok()?;
                while let Some(row) = rows.next().ok()? {
                    if Instant::now() >= deadline {
                        return None;
                    }
                    let digest: String = row.get(0).ok()?;
                    let source: String = row.get(1).ok()?;
                    for &(index, hit) in &candidates {
                        if hit.digest != digest
                            || found.contains_key(&index)
                            || hit.key.project_id.as_ref().is_some_and(|id| id != &source)
                        {
                            continue;
                        }
                        let start = row.get::<_, Option<i64>>(3).ok()?.unwrap_or(1);
                        let end = row.get::<_, Option<i64>>(4).ok()?.unwrap_or(start);
                        let lines = end.saturating_sub(start).saturating_add(1).max(1);
                        let tokens_est = row
                            .get::<_, Option<i64>>(5)
                            .ok()?
                            .unwrap_or_else(|| lines.saturating_mul(FALLBACK_TOKENS_PER_LINE));
                        found.insert(
                            index,
                            Preview {
                                source: source.clone(),
                                file: row.get(2).ok()?,
                                kind,
                                lines,
                                tokens_est,
                            },
                        );
                    }
                }
                checked = true;
            }
            if !checked {
                return None;
            }
        }
        Some(found)
    }
}
