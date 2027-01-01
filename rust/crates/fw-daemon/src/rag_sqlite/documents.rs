//! Native document reads. Bind scope before ranking, and never open a path supplied by a caller.
use super::*;
use crate::rag_indexer::{MAX_FILE, documents::VERSION};
use rusqlite::{OptionalExtension, Result, params};

const TOC_PAGE: usize = 64;
const SECTION_PAGE_BYTES: usize = 32 * 1024;
const MAX_BREADCRUMB_CHARS: i64 = 4096;

pub(super) fn search(
    conn: &Connection,
    query: &str,
    project: Option<&str>,
    limit: usize,
    excerpts: bool,
) -> Result<Vec<RawRagProbeHit>> {
    let scope = ProjectScope::new(Some("repo"), "f.", project);
    let snippet = excerpt("fw_doc_fts.body", excerpts);
    let label = excerpt("h.breadcrumb", excerpts);
    let sql = format!(
        "SELECT f.repo,f.file,{label},{snippet},h.end_line-h.start_line+1,
                c.end_byte-c.start_byte,octet_length(f.body),fw_doc_fts.rank
         FROM fw_doc_fts JOIN fw_doc_chunks c ON c.id=fw_doc_fts.rowid
         JOIN fw_doc_headings h ON h.id=c.heading_id JOIN fw_doc_files f ON f.id=h.file_id
         JOIN repos r ON r.name COLLATE BINARY=f.repo
         WHERE fw_doc_fts MATCH ? AND f.version=? AND octet_length(f.body)<={MAX_FILE} AND {scope}
         ORDER BY fw_doc_fts.rank,c.id LIMIT ?"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(
        &*scope.params(&[&query, &VERSION], &[&(limit as i64)]),
        |row| {
            let bytes = u64::from(row.get::<_, u32>(5)?);
            let size = u64::from(row.get::<_, u32>(6)?);
            Ok(RawRagProbeHit {
                source: row.get(0)?,
                path: row.get(1)?,
                symbol: row.get(2)?,
                snippet: row.get(3)?,
                kind: DEFAULT_DOCS_KIND.to_owned(),
                lines: u64::from(row.get::<_, u32>(4)?),
                tokens_est: bytes.div_ceil(CHARS_PER_TOKEN_EST),
                file_tokens_est: Some(size.div_ceil(CHARS_PER_TOKEN_EST)),
                score: Some(symbol_relevance(row.get(7)?)),
            })
        },
    )?;
    rows.collect()
}

/// Find candidate headings in the scoped FTS index, then rank and cite whole
/// sections from the same transaction. Never walk filesystem roots on a query.
pub(crate) fn tree_search(
    db: &Path,
    query: &str,
    terms: &[String],
    project: Option<&str>,
    limit: usize,
) -> Option<Vec<RawRagProbeHit>> {
    use crate::tree_index::{MAX_TREE_BYTES, MAX_TREE_HITS, TreeIndex};
    let deadline = Instant::now() + Duration::from_millis(SQLITE_QUERY_DEADLINE_MS);
    let mut lease = reader::checkout(db, deadline)?;
    let tx = lease.reader().conn.transaction().ok()?;
    let Some(fts) = build_fts_queries(terms).1 else {
        return Some(Vec::new());
    };
    let headings = format!("breadcrumb : ({fts})");
    // FTS ranks chunks, so repeated headings can fill a page before file deduplication.
    const MAX_TREE_CANDIDATE_HITS: usize = 32;
    let limit = limit.min(MAX_TREE_HITS);
    let candidates = search(&tx, &headings, project, MAX_TREE_CANDIDATE_HITS, false).ok()?;
    let mut body = tx
        .prepare_cached(
            "SELECT CAST(body AS TEXT) FROM fw_doc_files
         WHERE repo=? AND file=? AND version=? AND octet_length(body)<=?",
        )
        .ok()?;
    let mut seen = HashSet::new();
    let mut hits = Vec::new();
    for mut hit in candidates {
        if hits.len() >= limit || Instant::now() >= deadline {
            break;
        }
        if !seen.insert((hit.source.clone(), hit.path.clone())) {
            continue;
        }
        let Some(text) = body
            .query_row(
                params![hit.source, hit.path, VERSION, MAX_TREE_BYTES as i64],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()?
        else {
            continue;
        };
        let Ok(section) = TreeIndex::query_indexed(&hit.path, &text, query) else {
            continue;
        };
        if !section.is_empty() {
            hit.kind = "tree_index".into();
            hit.snippet = section;
            hits.push(hit);
        }
    }
    Some(hits)
}

#[derive(serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub project_id: String,
    pub path: String,
    pub section: Option<usize>,
    #[serde(default)]
    pub offset: usize,
    pub revision: Option<String>,
}

pub(crate) fn read(db: &Path, input: &Request) -> Result<Option<Value>> {
    let deadline = Instant::now() + Duration::from_millis(SQLITE_QUERY_DEADLINE_MS);
    let mut conn = open_readonly_sqlite(db, deadline).ok_or(rusqlite::Error::InvalidQuery)?;
    let tx = conn.transaction()?;
    let file: Option<(i64, String)> = tx
        .query_row(
            "SELECT f.id,f.sha FROM fw_doc_files f JOIN repos r ON r.name COLLATE BINARY=f.repo
         WHERE f.repo=? AND f.file=? AND f.version=? AND octet_length(f.body)<=?",
            params![input.project_id, input.path, VERSION, MAX_FILE as i64],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((file, revision)) = file else {
        return Ok(None);
    };
    if input.revision.as_ref().is_some_and(|rev| *rev != revision) {
        return Ok(None);
    }
    let home = crate::live_routes::default_home_dir();
    let home = home.as_ref().map(|p| p.to_string_lossy());
    let scrub = |raw: &str| crate::live_routes::scrub_rag_probe_field(raw, home.as_deref());
    let mut result = json!({"ok":true,"revision":revision});
    if let Some(section) = input.section {
        // Extract the complete half-open byte span before scrubbing and paging.
        let raw: Option<String> = tx
            .query_row(
                "SELECT CAST(substr(CAST(f.body AS BLOB),h.start_byte+1,h.end_byte-h.start_byte) AS TEXT)
             FROM fw_doc_headings h JOIN fw_doc_files f ON f.id=h.file_id
             WHERE h.file_id=? AND h.ordinal=? AND h.start_byte>=0
             AND h.end_byte BETWEEN h.start_byte AND octet_length(f.body)",
                params![file, section as i64],
                |row| row.get(0),
            )
            .optional()?;
        let Some(raw) = raw else { return Ok(None) };
        let text = scrub(&raw);
        let Some(tail) = text.get(input.offset..) else {
            return Ok(None);
        };
        let page = crate::dynamic_rag::truncate_utf8_bytes(tail, SECTION_PAGE_BYTES);
        result["section"] = json!(section);
        result["text"] = json!(page);
        if page.len() < tail.len() {
            result["next_offset"] = json!(input.offset + page.len());
        }
    } else {
        let mut stmt = tx.prepare(
            "SELECT ordinal,level,substr(breadcrumb,1,?),start_line,end_line,start_byte,end_byte
             FROM fw_doc_headings WHERE file_id=? AND ordinal>=? ORDER BY ordinal LIMIT ?",
        )?;
        let rows = stmt.query_map(
            params![
                MAX_BREADCRUMB_CHARS,
                file,
                input.offset as i64,
                (TOC_PAGE + 1) as i64
            ],
            |r| {
                Ok(json!({
                    "section":r.get::<_,i64>(0)?, "level":r.get::<_,i64>(1)?,
                    "breadcrumb":scrub(&r.get::<_,String>(2)?),
                    "start_line":r.get::<_,i64>(3)?, "end_line":r.get::<_,i64>(4)?,
                    "start_byte":r.get::<_,i64>(5)?, "end_byte":r.get::<_,i64>(6)?,
                }))
            },
        )?;
        let mut toc = rows.collect::<Result<Vec<_>>>()?;
        if toc.len() > TOC_PAGE {
            toc.pop();
            result["next_offset"] = json!(input.offset + TOC_PAGE);
        }
        result["toc"] = Value::Array(toc);
    }
    Ok(Some(result))
}
