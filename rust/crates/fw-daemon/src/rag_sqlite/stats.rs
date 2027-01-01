//! Index metadata stats, read without unbounded full-table `GROUP BY` scans.
use super::*;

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
struct Detail<'s> {
    table: &'static str,
    src_col: Option<&'s str>,
    path_col: Option<&'static str>,
    indexes: Vec<Vec<String>>,
    total: Option<u64>,
}

/// Source, path, language and chunk count (`-1` when the index does not store one).
type FileRow = (String, String, String, i64);
// Indexed counts borrow the file rows. GROUP BY yields its own keys.
type FileCounts<'a> = HashMap<(Cow<'a, str>, Cow<'a, str>), u64>;

pub(crate) fn probe_sqlite_stats_native_until(
    db_path: &Path,
    deadline: Instant,
) -> Option<RagSqliteStats> {
    let mut db = open_readonly_sqlite(db_path, deadline)?;
    let conn = db.transaction().ok()?;
    let shape = load_shape(&conn)?;

    #[cfg(test)]
    if let Some(change) = tests::AFTER_TOTALS.take() {
        change();
    }
    let mut stats = RagSqliteStats::default();
    fill_totals(&conn, &shape, &mut stats);
    if let Some(fcols) = &shape.files {
        fill_files(&conn, &shape, fcols, &mut stats);
    }
    Some(stats)
}

fn load_shape(conn: &Connection) -> Option<Shape> {
    let tables = load_table_names(conn)?;
    let columns = |table: &str| tables.contains(table).then(|| load_table_columns(conn, table));
    let (files, symbols, chunks) = (columns("files"), columns("symbols"), columns("chunks"));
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
fn fill_totals(conn: &Connection, shape: &Shape, stats: &mut RagSqliteStats) {
    let total_chunks = shape.total_chunks;
    if let Some(ccols) = &shape.chunks {
        stats.chunks = total_chunks;
        if has_col(ccols, "embed_digest") {
            let chunk_indexes = load_table_indexes(conn, "chunks");
            let can_scan_embed = has_index_prefix(&chunk_indexes, &["embed_digest"])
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
fn fill_files(conn: &Connection, shape: &Shape, fcols: &[String], stats: &mut RagSqliteStats) {
    stats.files_indexed = query_u64_scalar(conn, "SELECT COUNT(*) FROM \"files\"");

    let src_col = first_col(fcols, &["repo", "root"]);
    let path_col = first_col(fcols, &["file", "path"]);
    fill_languages(conn, fcols, path_col, stats);
    let detail = load_detail(conn, shape, src_col);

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
fn load_detail<'s>(
    conn: &Connection,
    shape: &Shape,
    src_col: Option<&'s str>,
) -> Option<Detail<'s>> {
    let (table, cols, total) = if let Some(scols) = &shape.symbols {
        ("symbols", scols, shape.total_symbols)
    } else {
        ("chunks", shape.chunks.as_ref()?, shape.total_chunks)
    };
    Some(Detail {
        table,
        src_col: src_col.filter(|sc| has_col(cols, sc)),
        path_col: first_col(cols, &["file", "path"]),
        indexes: load_table_indexes(conn, table),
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
    detail: &Detail<'_>,
    raw_files: &'f [FileRow],
) -> Option<FileCounts<'f>> {
    let (dtbl, dp) = (detail.table, detail.path_col?);
    let indexed_src = detail
        .src_col
        .filter(|ds| has_index_prefix(&detail.indexes, &[ds, dp]));
    if indexed_src.is_some() || has_index_prefix(&detail.indexes, &[dp]) {
        Some(count_indexed_files(conn, dtbl, indexed_src, dp, raw_files))
    } else if detail.total.is_some_and(|n| n <= MAX_UNINDEXED_GROUP_ROWS) {
        Some(group_files(conn, dtbl, detail.src_col, dp))
    } else {
        None
    }
}

fn count_indexed_files<'f>(
    conn: &Connection,
    dtbl: &str,
    src_col: Option<&str>,
    dp: &str,
    raw_files: &'f [FileRow],
) -> FileCounts<'f> {
    let mut map = HashMap::with_capacity(raw_files.len());
    if let Some(ds) = src_col {
        let count_sql = format!(
            "SELECT COUNT(*) FROM \"{dtbl}\" WHERE \"{ds}\" = ? AND \"{dp}\" = ?"
        );
        if let Ok(mut cstmt) = conn.prepare(&count_sql) {
            for (s_key, p_key, _, _) in raw_files {
                if let Ok(cnt) = cstmt.query_row(
                    [s_key.as_str(), p_key.as_str()],
                    |r| r.get::<_, i64>(0),
                ) && let Ok(u) = u64::try_from(cnt)
                {
                    map.insert((s_key.as_str().into(), p_key.as_str().into()), u);
                }
            }
        }
    } else {
        let count_sql = format!(
            "SELECT COUNT(*) FROM \"{dtbl}\" WHERE \"{dp}\" = ?"
        );
        if let Ok(mut cstmt) = conn.prepare(&count_sql) {
            for (_, p_key, _, _) in raw_files {
                if let Ok(cnt) =
                    cstmt.query_row([p_key.as_str()], |r| r.get::<_, i64>(0))
                    && let Ok(u) = u64::try_from(cnt)
                {
                    map.insert(("".into(), p_key.as_str().into()), u);
                }
            }
        }
    }
    map
}

fn group_files(
    conn: &Connection,
    dtbl: &str,
    src_col: Option<&str>,
    dp: &str,
) -> FileCounts<'static> {
    let mut map = HashMap::new();
    if let Some(ds) = src_col {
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
    } else {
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
                    map.insert(("".into(), p_k.into()), u);
                }
            }
        }
    }
    map
}

fn file_json((s_key, p_key, lang, cc): &FileRow, counts: Option<&FileCounts<'_>>) -> Value {
    let chunks_cnt = if *cc >= 0 {
        u64::try_from(*cc).unwrap_or(0)
    } else if let Some(map) = counts {
        map.get(&(s_key.as_str().into(), p_key.as_str().into()))
            .or_else(|| map.get(&("".into(), p_key.as_str().into())))
            .copied()
            .unwrap_or(0)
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
    detail: &Detail<'_>,
    file_sources: &'f [(String, u64, Option<u64>)],
) -> HashMap<Cow<'f, str>, u64> {
    let (dtbl, Some(ds)) = (detail.table, detail.src_col) else {
        return HashMap::new();
    };
    let indexed_src = has_index_prefix(&detail.indexes, &[ds]);
    if indexed_src {
        let mut map = HashMap::with_capacity(file_sources.len());
        let count_sql = format!("SELECT COUNT(*) FROM \"{dtbl}\" WHERE \"{ds}\" = ?");
        if let Ok(mut cstmt) = conn.prepare(&count_sql) {
            for (src_name, _, _) in file_sources {
                if let Ok(cnt) =
                    cstmt.query_row([src_name.as_str()], |r| r.get::<_, i64>(0))
                    && let Ok(u) = u64::try_from(cnt)
                {
                    map.insert(Cow::Borrowed(src_name.as_str()), u);
                }
            }
        }
        map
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
