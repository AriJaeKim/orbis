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

fn preview_sql(domain: Domain, table: &str, cols: &[String], marks: &str) -> Option<String> {
    let source = first_col(
        cols,
        if domain == Domain::Docs {
            &["root", "repo", "source"]
        } else {
            &["repo"]
        },
    )?;
    let file = first_col(cols, &["file", "path"])?;
    let start = first_col(cols, &["start_line"]).unwrap_or("NULL");
    let end = first_col(cols, &["end_line"]).unwrap_or("NULL");
    let tokens = first_col(cols, &["token_estimate"]).unwrap_or("NULL");
    // Shard keys are nonempty. Spell out the partial index predicate so
    // SQLite can use it for bound IN lists, including on NOCASE columns.
    Some(format!(
        "SELECT embed_digest, {source}, {file}, {start}, {end}, {tokens}
         FROM {table} WHERE embed_digest COLLATE BINARY IN ({marks})
           AND embed_digest COLLATE BINARY <> ''"
    ))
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
                let sql = preview_sql(domain, table, &cols, &marks)?;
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
                    // Enforce exact project identity even on NOCASE sources.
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

#[test]
fn preview_batches_seek_binary_digests_after_rebuild() {
    let mut db = rusqlite::Connection::open_in_memory().unwrap();
    let tx = db.transaction().unwrap();
    for (domain, table, source) in [
        (Domain::Symbols, "symbols", "repo"),
        (Domain::Docs, "chunks", "root"),
    ] {
        tx.execute_batch(&format!(
            "CREATE TABLE {table}({source} TEXT, file TEXT, embed_digest TEXT COLLATE NOCASE);
             INSERT INTO {table} VALUES ('a','first','key'),('b','second','key'),
                ('a','wrong','KEY'),('a','empty',''),('a','missing',NULL);"
        ))
        .unwrap();
        let sql = preview_sql(domain, table, &load_table_columns(&tx, table), "?,?").unwrap();
        let matches = || {
            tx.prepare(&sql)
                .unwrap()
                .query_map(["key", "absent"], |r| r.get::<_, String>(2))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        assert_eq!(matches(), ["first", "second"]);
        crate::rag_rebuild::index_previews(&tx, table).unwrap();
        assert_eq!(matches(), ["first", "second"]);
        let plan: String = tx
            .query_row(
                &format!("EXPLAIN QUERY PLAN {sql}"),
                ["absent", "miss"],
                |r| r.get(3),
            )
            .unwrap();
        assert!(
            plan.contains(&format!("SEARCH {table} USING INDEX {table}_embed_digest")),
            "{plan}"
        );
    }
}
