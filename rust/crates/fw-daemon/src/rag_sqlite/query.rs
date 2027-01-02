//! Query execution, hit deduplication, path weighting, and ranking for `rag_sqlite`.

use super::{
    CHARS_PER_LINE_EST, COMMON_TERM_IDF, COMMON_TERM_SCORE_WEIGHT, DEFAULT_DOCS_KIND,
    DEFAULT_DOCS_SOURCE, DEFAULT_HIT_SCORE, DEFAULT_SYMBOLS_KIND, DEFAULT_SYMBOLS_SOURCE,
    Hits, LOG_PATH_WEIGHT, MAX_PROBE_TERM_BYTES, MAX_PROBE_TERMS, MAX_QUERY_TOP_K,
    MAX_TEXT_INFERRED_LINES, MIN_HIT_LINES, MIN_QUERY_TOP_K, Probe, RawRagProbeHit,
    SCORE_ROUND_BASE, SCORE_ROUND_DECIMALS, SQLITE_QUERY_DEADLINE_MS,
    SUB_MILLI_SCORE_PRESERVE_THRESHOLD, TEST_PATH_WEIGHT, build_fts_queries, documents,
    like_escape, load_table_names, reader,
};
use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant},
};

pub(super) fn round_score(val: f64) -> f64 {
    if !val.is_finite() {
        return DEFAULT_HIT_SCORE;
    }
    if val > 0.0 && val < SUB_MILLI_SCORE_PRESERVE_THRESHOLD {
        return val;
    }
    let scale = SCORE_ROUND_BASE.powi(SCORE_ROUND_DECIMALS);
    let rounded = (val * scale).round() / scale;
    if rounded == 0.0 { 0.0 } else { rounded }
}

pub(super) fn calc_lines(start_line: i64, end_line: i64, text_len: u64) -> u64 {
    if start_line > 0 && end_line >= start_line {
        let span = u64::try_from(end_line - start_line + 1).unwrap_or(MIN_HIT_LINES);
        return span.max(MIN_HIT_LINES);
    }
    if text_len > 0 {
        return (text_len / CHARS_PER_LINE_EST + 1).clamp(MIN_HIT_LINES, MAX_TEXT_INFERRED_LINES);
    }
    MIN_HIT_LINES
}

/// Query-local only. Leave any on-disk chunk hashes in their original format.
fn hit_fingerprint(hit: &RawRagProbeHit) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    for field in [&hit.source, &hit.path, &hit.kind] {
        hash.update(&(field.len() as u64).to_le_bytes());
        hash.update(field.as_bytes());
    }
    if !hit.snippet.is_empty() || !hit.symbol.is_empty() {
        for field in [&hit.symbol, &hit.snippet] {
            hash.update(&(field.len() as u64).to_le_bytes());
            hash.update(field.as_bytes());
        }
    }
    hash.update(&hit.lines.to_le_bytes());
    hash.finalize()
}

pub(super) fn upsert_hit(
    hits: &mut Vec<RawRagProbeHit>,
    seen: &mut HashMap<blake3::Hash, usize>,
    hit: RawRagProbeHit,
) {
    let key = hit_fingerprint(&hit);
    if let Some(&idx) = seen.get(&key) {
        let existing_score = hits[idx].score.unwrap_or(0.0);
        let new_score = hit.score.unwrap_or(0.0);
        if new_score > existing_score {
            hits[idx].score = hit.score;
        }
        if hits[idx].file_tokens_est.is_none() {
            hits[idx].file_tokens_est = hit.file_tokens_est;
        }
    } else {
        seen.insert(key, hits.len());
        hits.push(hit);
    }
}

pub(crate) fn path_weight(path: &str, terms: &[String]) -> f64 {
    let lower = path.to_ascii_lowercase();
    let mut parts = lower.rsplit(['/', '\\']);
    let file = parts.next().unwrap_or_default();
    let asks = |words: &[&str]| {
        terms
            .iter()
            .flat_map(|t| t.split(['.', '_', '-', '/', '\\']))
            .any(|token| words.iter().any(|w| token.eq_ignore_ascii_case(w)))
    };
    if (file.ends_with(".log")
        || (file.ends_with(".txt")
            && file
                .split_once("crash")
                .is_some_and(|(_, rest)| rest.contains("log"))))
        && !asks(&["log", "logs", "logging", "crash", "crashes"])
        && !terms.iter().any(|t| t.eq_ignore_ascii_case(file))
    {
        return LOG_PATH_WEIGHT;
    }
    if (parts.any(|dir| dir == "tests") || file.contains("_test.") || file.contains(".test."))
        && !asks(&["test", "tests", "testing", "pytest", "unittest"])
    {
        return TEST_PATH_WEIGHT;
    }
    1.0
}

pub(super) fn symbol_relevance(rank: Option<f64>) -> f64 {
    rank.map_or(DEFAULT_HIT_SCORE, |bm| {
        let relevance = (-bm).max(0.0);
        relevance.max(COMMON_TERM_SCORE_WEIGHT * (relevance / COMMON_TERM_IDF).ln_1p())
    })
}

/// Execute fast read-only term lookups against `db_path` (and optional `docs_path`).
pub(crate) fn query_terms_native(
    db_path: &Path,
    docs_path: Option<&Path>,
    terms: &[String],
    top_k: usize,
) -> Option<Vec<RawRagProbeHit>> {
    query_scoped_terms(db_path, docs_path, terms, top_k, None, false)
}

pub(crate) fn query_scoped_terms(
    db_path: &Path,
    docs_path: Option<&Path>,
    terms: &[String],
    top_k: usize,
    project_id: Option<&str>,
    excerpts: bool,
) -> Option<Vec<RawRagProbeHit>> {
    query(db_path, docs_path, terms, top_k, project_id, excerpts, true)
}

pub(crate) fn query(
    db_path: &Path,
    docs_path: Option<&Path>,
    terms: &[String],
    top_k: usize,
    project_id: Option<&str>,
    excerpts: bool,
    include_docs: bool,
) -> Option<Vec<RawRagProbeHit>> {
    let bounded_top_k = top_k.clamp(MIN_QUERY_TOP_K, MAX_QUERY_TOP_K);
    let clean_terms: Vec<String> = terms
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .take(MAX_PROBE_TERMS)
        .map(|t| crate::dynamic_rag::truncate_utf8_bytes(t, MAX_PROBE_TERM_BYTES).to_owned())
        .collect();
    if clean_terms.is_empty() {
        return Some(Vec::new());
    }

    let mut all_hits = probe_one_db(
        db_path,
        &clean_terms,
        bounded_top_k,
        (DEFAULT_SYMBOLS_SOURCE, DEFAULT_SYMBOLS_KIND),
        project_id,
        excerpts,
        include_docs,
    )?;

    if let Some(dp) = docs_path
        && let Some(doc_hits) = probe_one_db(
            dp,
            &clean_terms,
            bounded_top_k,
            (DEFAULT_DOCS_SOURCE, DEFAULT_DOCS_KIND),
            project_id,
            excerpts,
            true,
        )
    {
        all_hits.extend(doc_hits);
        all_hits.sort_by(compare_hits);
        all_hits.truncate(bounded_top_k);
    }
    Some(all_hits)
}

fn compare_hits(a: &RawRagProbeHit, b: &RawRagProbeHit) -> std::cmp::Ordering {
    b.score
        .unwrap_or(0.0)
        .total_cmp(&a.score.unwrap_or(0.0))
        .then_with(|| a.path.cmp(&b.path))
        .then_with(|| a.source.cmp(&b.source))
        .then_with(|| a.kind.cmp(&b.kind))
}

fn rank_probe(hits: &mut Vec<RawRagProbeHit>, terms: &[String], top_k: usize) {
    for hit in hits.iter_mut() {
        let weight = path_weight(&hit.path, terms);
        hit.score = hit.score.map(|score| round_score(score * weight));
    }
    hits.sort_by(compare_hits);
    hits.truncate(top_k);
}

pub(super) fn excerpt(expr: &str, include: bool) -> String {
    if include {
        format!(
            "SUBSTR({expr}, 1, {})",
            crate::rag_admin::MAX_INDEX_EXCERPT_CHARS
        )
    } else {
        "''".to_owned()
    }
}

pub(super) fn is_sqlite_interrupted(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(inner, _)
            if inner.code == rusqlite::ErrorCode::OperationInterrupted
    ) || crate::dynamic_rag::cancel::cancelled()
}

// Optional indexes may have incompatible schemas. Only interruption aborts the probe.
pub(super) fn optional_fts<T>(result: rusqlite::Result<T>) -> Option<Option<T>> {
    if crate::dynamic_rag::cancel::cancelled() {
        return None;
    }
    match result {
        Ok(value) => Some(Some(value)),
        Err(err) if is_sqlite_interrupted(&err) => None,
        Err(_) => Some(None),
    }
}

fn probe_one_db(
    db_path: &Path,
    terms: &[String],
    top_k: usize,
    (default_source, default_kind): (&str, &str),
    project_id: Option<&str>,
    excerpts: bool,
    include_docs: bool,
) -> Option<Vec<RawRagProbeHit>> {
    let deadline = Instant::now() + Duration::from_millis(SQLITE_QUERY_DEADLINE_MS);
    let mut lease = reader::checkout(db_path, deadline)?;
    let db = lease.reader();
    let meta = &mut db.meta;
    // Keep the same snapshot after the last candidate cursor is dropped.
    let conn = db.conn.transaction().ok()?;
    if meta.tables.is_none() {
        meta.tables = load_table_names(&conn);
    }
    let tables = meta.tables.clone()?;
    // Playground responses never use per-file token estimates. Keep file
    // columns for repo scoping but avoid the size SELECT for each candidate.
    let has_files = tables.contains("files");
    let load_file_sizes = !excerpts && has_files;
    let fcols = if has_files {
        meta.columns(&conn, "files")
    } else {
        Vec::new()
    };
    let (specific_fts_q, full_fts_q) = build_fts_queries(terms);
    let like_patterns: Vec<String> = terms.iter().map(|t| format!("%{}%", like_escape(t))).collect();

    let probe = Probe {
        conn: &conn,
        tables: &tables,
        fcols: &fcols,
        terms,
        top_k,
        default_source,
        default_kind,
        project_id,
        excerpts,
        specific_fts_q: specific_fts_q.as_deref(),
        full_fts_q: full_fts_q.as_deref(),
        like_patterns: &like_patterns,
    };
    let mut found = Hits::default();

    probe.symbols(meta, &mut found)?;
    if include_docs
        && tables.contains("fw_doc_fts")
        && let Some(query) = full_fts_q.as_deref()
        && let Some(rows) =
            optional_fts(documents::search(&conn, query, project_id, top_k, excerpts))?
    {
        found.rows.extend(rows);
    }
    probe.chunks(meta, &mut found)?;
    let file_fallback = found.rows.is_empty();
    if file_fallback && has_files {
        probe.files(&mut found);
    }
    let mut hits = found.rows;

    // A row outside a database's stable top-k cannot survive the identical
    // global ordering. Resolve sizes only now, on the same read-only connection.
    rank_probe(&mut hits, terms, top_k);
    if load_file_sizes && !file_fallback {
        #[cfg(test)]
        if let Some(change) = super::tests::BEFORE_FILE_SIZES.take() {
            change();
        }
        reader::fill_file_tokens(&conn, &fcols, &mut hits);
    }
    conn.commit().ok()?;
    Some(hits)
}
