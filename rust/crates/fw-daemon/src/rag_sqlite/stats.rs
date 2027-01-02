//! Index metadata stats, read without unbounded full-table `GROUP BY` scans.
use super::*;
use std::fmt::Write as _;

/// Maximum bind parameters per batched stats query, well below SQLite's
/// historical 999-parameter ceiling (`SQLITE_MAX_VARIABLE_NUMBER`).
const SQLITE_COUNT_BATCH_PARAMS: usize = 500;
/// Maximum `(source, path)` pairs per batched query (2 bind parameters per pair).
const SQLITE_COUNT_PAIR_BATCH_SIZE: usize = SQLITE_COUNT_BATCH_PARAMS / 2;

/// The columns and row totals the stats queries choose between.
struct Shape {
    tables: BTreeSet<String>,
    files: Option<Vec<String>>,
    symbols: Option<Vec<String>>,
    chunks: Option<Vec<String>>,
    /// `files.chunk_count` exists, so per-file counts need no extra query.
    has_chunk_count: bool,
    total_symbols: Option<u64>,
    total_chunks: Option<u64>,
}

/// The table that holds one row per symbol or chunk.
struct Detail<'s, 'm> {
    table: &'static str,
    src_col: Option<&'s str>,
    path_col: Option<&'static str>,
    indexes: &'m [Vec<String>],
    total: Option<u64>,
}

/// Source, path, language and chunk count (`-1` when the index does not store one).
type FileRow = (String, String, String, i64);
// Indexed counts borrow the file rows. GROUP BY yields its own keys.
enum FileCounts<'a> {
    BySource(HashMap<(Cow<'a, str>, Cow<'a, str>), u64>),
    ByPath(HashMap<Cow<'a, str>, u64>),
}

pub(crate) fn probe_sqlite_stats_native_until(
    db_path: &Path,
    deadline: Instant,
) -> Option<RagSqliteStats> {
    let mut lease = reader::checkout(db_path, deadline)?;
    let db = lease.reader();
    #[cfg(test)]
    if let Some(hook) = tests::ON_STATS_CONN.take() {
        hook(&mut db.conn);
    }
    let meta = &mut db.meta;
    let conn = db.conn.transaction().ok()?;
    let stats = probe_sqlite_stats_tx(&conn, meta)?;
    conn.commit().ok()?;
    Some(stats)
}

fn probe_sqlite_stats_tx(
    conn: &Connection,
    meta: &mut reader::Metadata,
) -> Option<RagSqliteStats> {
    let shape = load_shape(conn, meta)?;

    #[cfg(test)]
    if let Some(change) = super::tests::AFTER_TOTALS.take() {
        change();
    }
    let mut stats = RagSqliteStats::default();
    fill_totals(conn, meta, &shape, &mut stats);
    if let Some(fcols) = &shape.files {
        fill_files(conn, meta, &shape, fcols, &mut stats);
    }
    Some(stats)
}

fn load_shape(conn: &Connection, meta: &mut reader::Metadata) -> Option<Shape> {
    if meta.tables.is_none() {
        meta.tables = load_table_names(conn);
    }
    let tables = meta.tables.clone()?;
    let files = tables.contains("files").then(|| meta.columns(conn, "files"));
    let symbols = tables.contains("symbols").then(|| meta.columns(conn, "symbols"));
    let chunks = tables.contains("chunks").then(|| meta.columns(conn, "chunks"));
    let has_chunk_count = files.as_ref().is_some_and(|cols| has_col(cols, "chunk_count"));

    // Avoid scanning huge tables when `files.chunk_count` exists.
    let total_symbols = symbols
        .as_ref()
        .and_then(|_| query_u64_scalar(conn, "SELECT COUNT(*) FROM \"symbols\""));
    let count_chunks = || query_u64_scalar(conn, "SELECT COUNT(*) FROM \"chunks\"");
    let total_chunks = chunks.as_ref().and_then(|_| {
        if has_chunk_count {
            query_u64_scalar(
                conn,
                "SELECT COALESCE(SUM(\"chunk_count\"), 0) FROM \"files\"",
            )
            .or_else(count_chunks)
        } else {
            count_chunks()
        }
    });
    Some(Shape { tables, files, symbols, chunks, has_chunk_count, total_symbols, total_chunks })
}

/// Chunk, symbol and vector totals.
fn fill_totals(
    conn: &Connection,
    meta: &mut reader::Metadata,
    shape: &Shape,
    stats: &mut RagSqliteStats,
) {
    let total_chunks = shape.total_chunks;
    if let Some(ccols) = &shape.chunks {
        stats.chunks = total_chunks;
        if has_col(ccols, "embed_digest") {
            let chunk_indexes = meta.indexes(conn, "chunks");
            let can_scan_embed = has_index_prefix(chunk_indexes, &["embed_digest"])
                || total_chunks.is_some_and(|n| n <= MAX_UNINDEXED_VECTOR_SCAN_ROWS);
            if can_scan_embed {
                stats.vectors = query_u64_scalar(
                    conn,
                    "SELECT COUNT(*) FROM \"chunks\" WHERE \"embed_digest\" != ''",
                );
            }
        }
    } else if shape.symbols.is_some() {
        stats.chunks = shape.total_symbols;
    }

    if stats.vectors.is_none() {
        for vt in VECTOR_TABLE_CANDIDATES {
            if shape.tables.contains(vt) {
                let sql = format!("SELECT COUNT(*) FROM \"{vt}\"");
                stats.vectors = query_u64_scalar(conn, &sql);
                break;
            }
        }
    }
}

/// Files metadata, language breakdown, bounded per-file counts, and per-source counts.
fn fill_files(
    conn: &Connection,
    meta: &mut reader::Metadata,
    shape: &Shape,
    fcols: &[String],
    stats: &mut RagSqliteStats,
) {
    stats.files_indexed = query_u64_scalar(conn, "SELECT COUNT(*) FROM \"files\"");

    let src_col = first_col(fcols, &["repo", "root"]);
    let path_col = first_col(fcols, &["file", "path"]);
    fill_languages(conn, fcols, path_col, stats);
    let detail = load_detail(conn, meta, shape, src_col);

    if let Some(pcol) = path_col
        && let Some(mut raw_files) = read_files(conn, shape, fcols, src_col, pcol)
    {
        stats.files_truncated = raw_files.len() > MAX_RAG_CONTENT_FILES;
        raw_files.truncate(MAX_RAG_CONTENT_FILES);
        let counts = if shape.has_chunk_count {
            None
        } else {
            detail.as_ref().and_then(|detail| count_files(conn, detail, &raw_files))
        };
        stats.files = raw_files.iter().map(|row| file_json(row, counts.as_ref())).collect();
    }
    if let Some(sc) = src_col {
        let file_sources = read_sources(conn, shape, sc);
        let per_src_chunks = match &detail {
            Some(detail) if !shape.has_chunk_count => count_sources(conn, detail, &file_sources),
            _ => HashMap::new(),
        };
        stats.sources = file_sources
            .iter()
            .map(|(name, fcnt, cc_opt)| {
                let chunks_opt = cc_opt.or_else(|| per_src_chunks.get(name.as_str()).copied());
                let mut obj = serde_json::Map::new();
                obj.insert("name".to_owned(), Value::String(redact_string(name)));
                obj.insert("files".to_owned(), json!(fcnt));
                if let Some(c) = chunks_opt {
                    obj.insert("chunks".to_owned(), json!(c));
                }
                Value::Object(obj)
            })
            .collect();
    }
}

fn fill_languages(
    conn: &Connection,
    fcols: &[String],
    path_col: Option<&str>,
    stats: &mut RagSqliteStats,
) {
    if has_col(fcols, "language") {
        let lang_sql = "SELECT \"language\", COUNT(*) FROM \"files\" WHERE \"language\" != '' GROUP BY \"language\" ORDER BY \"language\" LIMIT ?";
        if let Ok(mut stmt) = conn.prepare(lang_sql)
            && let Ok(rows) = stmt.query_map([MAX_STATS_LANGUAGES as i64], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
        {
            for item in rows.flatten() {
                if let Ok(cnt) = u64::try_from(item.1) {
                    stats.languages.insert(redact_string(&item.0), cnt);
                }
            }
        }
    } else if let Some(pcol) = path_col {
        let ext_sql = format!("SELECT COALESCE(\"{pcol}\", '') FROM \"files\" LIMIT ?");
        if let Ok(mut stmt) = conn.prepare(&ext_sql)
            && let Ok(rows) = stmt.query_map([MAX_UNINDEXED_GROUP_ROWS as i64], |row| {
                row.get::<_, String>(0)
            })
        {
            for p in rows.flatten() {
                if let Some(lang) = infer_language_from_path(Path::new(&p))
                    && (stats.languages.contains_key(lang)
                        || stats.languages.len() < MAX_STATS_LANGUAGES)
                {
                    *stats.languages.entry(lang.to_owned()).or_insert(0) += 1;
                }
            }
        }
    }
}

/// Table and index capabilities for the bounded per-file and per-source chunk counts.
fn load_detail<'s, 'm>(
    conn: &Connection,
    meta: &'m mut reader::Metadata,
    shape: &Shape,
    src_col: Option<&'s str>,
) -> Option<Detail<'s, 'm>> {
    let (table, cols, total) = if let Some(scols) = &shape.symbols {
        ("symbols", scols, shape.total_symbols)
    } else {
        ("chunks", shape.chunks.as_ref()?, shape.total_chunks)
    };
    Some(Detail {
        table,
        src_col: src_col.filter(|sc| has_col(cols, sc)),
        path_col: first_col(cols, &["file", "path"]),
        indexes: meta.indexes(conn, table),
        total,
    })
}

/// Up to one row more than the response holds, so the caller can tell it was truncated.
fn read_files(
    conn: &Connection,
    shape: &Shape,
    fcols: &[String],
    src_col: Option<&str>,
    pcol: &str,
) -> Option<Vec<FileRow>> {
    let sel_src = src_col.map_or_else(|| "''".to_owned(), |c| format!("\"{c}\""));
    let sel_lang = if has_col(fcols, "language") {
        "\"language\""
    } else {
        "''"
    };
    let sel_cc = if shape.has_chunk_count {
        "COALESCE(\"chunk_count\", 0)"
    } else {
        "-1"
    };
    let order_by = match src_col {
        Some(sc) => format!("\"{sc}\", \"{pcol}\""),
        None => format!("\"{pcol}\""),
    };
    let files_sql = format!(
        "SELECT COALESCE({sel_src}, ''), COALESCE(\"{pcol}\", ''), COALESCE({sel_lang}, ''), {sel_cc} \
         FROM \"files\" ORDER BY {order_by} LIMIT ?"
    );
    let fetch_limit = (MAX_RAG_CONTENT_FILES + 1) as i64;
    let mut stmt = conn.prepare(&files_sql).ok()?;
    let rows = stmt
        .query_map([fetch_limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .ok()?;
    Some(rows.filter_map(Result::ok).collect())
}

/// Counts only the returned files when an index covers them, or groups a small table.
/// `None` means neither is bounded.
fn count_files<'f>(
    conn: &Connection,
    detail: &Detail<'_, '_>,
    raw_files: &'f [FileRow],
) -> Option<FileCounts<'f>> {
    let (dtbl, dp) = (detail.table, detail.path_col?);
    let indexed_src = detail
        .src_col
        .filter(|ds| has_index_prefix(detail.indexes, &[ds, dp]));
    if indexed_src.is_some() || has_index_prefix(detail.indexes, &[dp]) {
        Some(count_indexed_files(conn, dtbl, indexed_src, dp, raw_files))
    } else if detail.total.is_some_and(|n| n <= MAX_UNINDEXED_GROUP_ROWS) {
        Some(group_files(conn, dtbl, detail.src_col, dp))
    } else {
        None
    }
}

fn repeat_placeholders(count: usize) -> String {
    let mut out = String::with_capacity(count.saturating_mul(2));
    for i in 0..count {
        if i > 0 {
            out.push(',');
        }
        out.push('?');
    }
    out
}

fn values_ord_pairs(count: usize) -> String {
    let mut out = String::with_capacity(count.saturating_mul(10));
    for i in 0..count {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "({i},?,?)");
    }
    out
}

fn count_column_batched<'f>(
    conn: &Connection,
    dtbl: &str,
    col: &str,
    keys: impl IntoIterator<Item = &'f str>,
) -> HashMap<Cow<'f, str>, u64> {
    let mut seen = HashSet::new();
    let mut unique: Vec<&'f str> = Vec::new();
    for key in keys {
        if seen.insert(key) {
            unique.push(key);
        }
    }
    if unique.is_empty() {
        return HashMap::new();
    }
    let mut map = HashMap::with_capacity(unique.len());
    for chunk in unique.chunks(SQLITE_COUNT_BATCH_PARAMS) {
        let placeholders = repeat_placeholders(chunk.len());
        let sql = format!(
            "SELECT \"{col}\", COUNT(*) FROM \"{dtbl}\" \
             WHERE \"{col}\" IN ({placeholders}) GROUP BY \"{col}\""
        );
        if let Ok(mut stmt) = conn.prepare(&sql)
            && let Ok(rows) = stmt.query_map(params_from_iter(chunk.iter().copied()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })
        {
            let mut found = Vec::with_capacity(chunk.len());
            let mut completed = true;
            for row in rows {
                match row {
                    Ok(pair) => found.push(pair),
                    Err(_) => {
                        completed = false;
                        break;
                    }
                }
            }
            if completed {
                for &key in chunk {
                    map.insert(Cow::Borrowed(key), 0);
                }
                for (key, cnt) in found {
                    if let Ok(u) = u64::try_from(cnt) {
                        map.insert(Cow::Owned(key), u);
                    }
                }
            }
        }
    }
    map
}

fn count_indexed_files<'f>(
    conn: &Connection,
    dtbl: &str,
    src_col: Option<&str>,
    dp: &str,
    raw_files: &'f [FileRow],
) -> FileCounts<'f> {
    if let Some(ds) = src_col {
        if raw_files.is_empty() {
            return FileCounts::BySource(HashMap::new());
        }
        let mut map = HashMap::with_capacity(raw_files.len());
        let mut seen = HashSet::with_capacity(raw_files.len());
        let mut pairs: Vec<(&'f str, &'f str)> = Vec::with_capacity(raw_files.len());
        for (s_key, p_key, _, _) in raw_files {
            let pair = (s_key.as_str(), p_key.as_str());
            if seen.insert(pair) {
                pairs.push(pair);
            }
        }
        // SQLite row-value `IN (VALUES ...)` can fall back to a `(ds, ...)` index
        // instead of the composite `(ds, dp)` index. A `VALUES` CTE with a correlated
        // covering-index count keeps O(1) batches and avoids temp-B-tree sorting.
        for chunk in pairs.chunks(SQLITE_COUNT_PAIR_BATCH_SIZE) {
            let values = values_ord_pairs(chunk.len());
            let sql = format!(
                "WITH wanted(ord, s, p) AS (VALUES {values}) \
                 SELECT w.ord, (SELECT COUNT(*) FROM \"{dtbl}\" t \
                   WHERE t.\"{ds}\" = w.s AND t.\"{dp}\" = w.p) \
                 FROM wanted w"
            );
            let params = chunk.iter().flat_map(|&(s, p)| [s, p]);
            if let Ok(mut stmt) = conn.prepare(&sql)
                && let Ok(rows) = stmt.query_map(params_from_iter(params), |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })
            {
                for (ord, cnt) in rows.flatten() {
                    if let (Ok(idx), Ok(u)) = (usize::try_from(ord), u64::try_from(cnt))
                        && let Some(&(s_key, p_key)) = chunk.get(idx)
                    {
                        map.insert((Cow::Borrowed(s_key), Cow::Borrowed(p_key)), u);
                    }
                }
            }
        }
        FileCounts::BySource(map)
    } else {
        FileCounts::ByPath(count_column_batched(
            conn,
            dtbl,
            dp,
            raw_files.iter().map(|(_, p, _, _)| p.as_str()),
        ))
    }
}

fn group_files(
    conn: &Connection,
    dtbl: &str,
    src_col: Option<&str>,
    dp: &str,
) -> FileCounts<'static> {
    if let Some(ds) = src_col {
        let mut map = HashMap::new();
        let grp_sql = format!(
            "SELECT COALESCE(\"{ds}\", ''), COALESCE(\"{dp}\", ''), COUNT(*) \
             FROM \"{dtbl}\" GROUP BY \"{ds}\", \"{dp}\" LIMIT ?"
        );
        if let Ok(mut gstmt) = conn.prepare(&grp_sql)
            && let Ok(grows) = gstmt.query_map(
                [MAX_UNINDEXED_GROUP_ROWS as i64],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
        {
            for (s_k, p_k, cnt) in grows.flatten() {
                if let Ok(u) = u64::try_from(cnt) {
                    map.insert((s_k.into(), p_k.into()), u);
                }
            }
        }
        FileCounts::BySource(map)
    } else {
        let mut map = HashMap::new();
        let grp_sql = format!(
            "SELECT COALESCE(\"{dp}\", ''), COUNT(*) \
             FROM \"{dtbl}\" GROUP BY \"{dp}\" LIMIT ?"
        );
        if let Ok(mut gstmt) = conn.prepare(&grp_sql)
            && let Ok(grows) = gstmt.query_map(
                [MAX_UNINDEXED_GROUP_ROWS as i64],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
        {
            for (p_k, cnt) in grows.flatten() {
                if let Ok(u) = u64::try_from(cnt) {
                    map.insert(p_k.into(), u);
                }
            }
        }
        FileCounts::ByPath(map)
    }
}

fn file_json((s_key, p_key, lang, cc): &FileRow, counts: Option<&FileCounts<'_>>) -> Value {
    let chunks_cnt = if *cc >= 0 {
        u64::try_from(*cc).unwrap_or(0)
    } else if let Some(counts) = counts {
        match counts {
            FileCounts::BySource(map) => map
                .get(&(s_key.as_str().into(), p_key.as_str().into()))
                .copied()
                .unwrap_or(0),
            FileCounts::ByPath(map) => map.get(p_key.as_str()).copied().unwrap_or(0),
        }
    } else {
        0
    };
    let resolved_lang = if lang.is_empty() {
        infer_language_from_path(Path::new(p_key)).unwrap_or("")
    } else {
        lang.as_str()
    };
    json!({
        "path": redact_string(p_key),
        "source": redact_string(s_key),
        "language": redact_string(resolved_lang),
        "chunks": chunks_cnt,
    })
}

/// Source name, file count and stored chunk count, when the index has one.
fn read_sources(conn: &Connection, shape: &Shape, sc: &str) -> Vec<(String, u64, Option<u64>)> {
    let src_sql = if shape.has_chunk_count {
        format!(
            "SELECT COALESCE(\"{sc}\", ''), COUNT(*), COALESCE(SUM(\"chunk_count\"), 0) \
             FROM \"files\" GROUP BY \"{sc}\" ORDER BY \"{sc}\" LIMIT ?"
        )
    } else {
        format!(
            "SELECT COALESCE(\"{sc}\", ''), COUNT(*), -1 \
             FROM \"files\" GROUP BY \"{sc}\" ORDER BY \"{sc}\" LIMIT ?"
        )
    };

    let mut file_sources: Vec<(String, u64, Option<u64>)> = Vec::new();
    if let Ok(mut stmt) = conn.prepare(&src_sql)
        && let Ok(rows) = stmt.query_map([MAX_STATS_SOURCES as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
    {
        for (name, fcnt, csum) in rows.flatten() {
            if let Ok(fc) = u64::try_from(fcnt) {
                let cc = if csum >= 0 {
                    u64::try_from(csum).ok()
                } else {
                    None
                };
                file_sources.push((name, fc, cc));
            }
        }
    }
    file_sources
}

fn count_sources<'f>(
    conn: &Connection,
    detail: &Detail<'_, '_>,
    file_sources: &'f [(String, u64, Option<u64>)],
) -> HashMap<Cow<'f, str>, u64> {
    let (dtbl, Some(ds)) = (detail.table, detail.src_col) else {
        return HashMap::new();
    };
    if has_index_prefix(detail.indexes, &[ds]) {
        count_column_batched(
            conn,
            dtbl,
            ds,
            file_sources.iter().map(|(src_name, _, _)| src_name.as_str()),
        )
    } else if detail.total.is_some_and(|n| n <= MAX_UNINDEXED_GROUP_ROWS) {
        let mut map = HashMap::new();
        let grp_sql = format!(
            "SELECT COALESCE(\"{ds}\", ''), COUNT(*) FROM \"{dtbl}\" GROUP BY \"{ds}\" LIMIT ?"
        );
        if let Ok(mut gstmt) = conn.prepare(&grp_sql)
            && let Ok(grows) = gstmt.query_map([MAX_STATS_SOURCES as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })
        {
            for (src_name, cnt) in grows.flatten() {
                if let Ok(u) = u64::try_from(cnt) {
                    map.insert(Cow::Owned(src_name), u);
                }
            }
        }
        map
    } else {
        HashMap::new()
    }
}

#[cfg(test)]
mod tests;
