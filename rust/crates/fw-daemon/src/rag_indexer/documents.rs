//! Native document projection in symbols.sqlite3. The sibling docs database is independent.
use super::{Symbol, clean, markdown};
use rusqlite::{Result, Transaction, params};

pub(crate) const VERSION: i64 = 1;
const CHUNK_BYTES: usize = 4096;
pub(crate) const MAX_SECTIONS: usize = 16_384;
const SEPARATOR: &str = " > ";

pub(super) fn ensure_schema(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS fw_doc_files(
            id INTEGER PRIMARY KEY, repo TEXT NOT NULL, file TEXT NOT NULL,
            version INTEGER NOT NULL, sha TEXT NOT NULL, body BLOB NOT NULL, UNIQUE(repo,file));
         CREATE TABLE IF NOT EXISTS fw_doc_headings(
            id INTEGER PRIMARY KEY, file_id INTEGER NOT NULL, ordinal INTEGER NOT NULL,
            level INTEGER NOT NULL, breadcrumb TEXT NOT NULL,
            start_line INTEGER NOT NULL, end_line INTEGER NOT NULL,
            start_byte INTEGER NOT NULL, end_byte INTEGER NOT NULL, UNIQUE(file_id,ordinal));
         CREATE TABLE IF NOT EXISTS fw_doc_chunks(
            id INTEGER PRIMARY KEY, heading_id INTEGER NOT NULL,
            start_byte INTEGER NOT NULL, end_byte INTEGER NOT NULL, UNIQUE(heading_id,start_byte));
         CREATE VIRTUAL TABLE IF NOT EXISTS fw_doc_fts USING fts5(breadcrumb,body);",
    )
}

/// One projection read per Markdown repository, independent of its file count.
pub(super) fn current(
    tx: &Transaction<'_>,
    repo: &str,
) -> Result<std::collections::HashMap<String, String>> {
    let mut stmt =
        tx.prepare("SELECT file,sha FROM fw_doc_files WHERE repo=? AND version=? LIMIT ?")?;
    let rows = stmt
        .query_map(
            params![repo, VERSION, (super::MAX_ENTRIES + 1) as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<Result<std::collections::HashMap<_, _>>>()?;
    if rows.len() > super::MAX_ENTRIES {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(rows)
}

const DELETE_BATCH_SIZE: usize = 200;

pub(super) fn remove(tx: &Transaction<'_>, repo: &str, file: &str) -> Result<()> {
    use rusqlite::OptionalExtension;
    let id: Option<i64> = tx
        .prepare_cached("SELECT id FROM fw_doc_files WHERE repo=? AND file=?")?
        .query_row([repo, file], |r| r.get(0))
        .optional()?;
    let Some(id) = id else { return Ok(()) };
    // The shared writer disallows triggers. Delete in dependency order even with foreign keys off.
    for sql in [
        "DELETE FROM fw_doc_fts WHERE rowid IN (
            SELECT c.id FROM fw_doc_chunks c JOIN fw_doc_headings h ON h.id=c.heading_id WHERE h.file_id=?)",
        "DELETE FROM fw_doc_chunks WHERE heading_id IN (SELECT id FROM fw_doc_headings WHERE file_id=?)",
        "DELETE FROM fw_doc_headings WHERE file_id=?",
        "DELETE FROM fw_doc_files WHERE id=?",
    ] {
        tx.prepare_cached(sql)?.execute([id])?;
    }
    Ok(())
}

/// Remove multiple native document projections in bounded batches of `file_id`s
/// so sweeps and unregistered-repo purges avoid 4N per-file DELETE statements.
pub(super) fn remove_many(tx: &Transaction<'_>, pairs: &[(&str, &str)]) -> Result<usize> {
    if pairs.is_empty() {
        return Ok(0);
    }
    if pairs.len() == 1 {
        remove(tx, pairs[0].0, pairs[0].1)?;
        return Ok(1);
    }
    let mut ids = Vec::new();
    for chunk in pairs.chunks(DELETE_BATCH_SIZE) {
        let values = std::iter::repeat_n("(?,?)", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "WITH wanted(repo,file) AS (VALUES {values})
             SELECT d.id FROM fw_doc_files d JOIN wanted w ON d.repo=w.repo AND d.file=w.file"
        );
        let mut stmt = tx.prepare(&sql)?;
        let args = chunk.iter().flat_map(|(r, f)| [*r, *f]);
        for row in stmt.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, i64>(0))? {
            ids.push(row?);
        }
    }
    remove_ids(tx, &ids)
}

fn remove_ids(tx: &Transaction<'_>, ids: &[i64]) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let mut deleted = 0;
    for chunk in ids.chunks(DELETE_BATCH_SIZE) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        // The shared writer disallows triggers. Delete in dependency order even with foreign keys off.
        tx.execute(
            &format!(
                "DELETE FROM fw_doc_fts WHERE rowid IN (
                    SELECT c.id FROM fw_doc_chunks c JOIN fw_doc_headings h ON h.id=c.heading_id
                    WHERE h.file_id IN ({placeholders}))"
            ),
            rusqlite::params_from_iter(chunk.iter().copied()),
        )?;
        tx.execute(
            &format!(
                "DELETE FROM fw_doc_chunks WHERE heading_id IN (
                    SELECT id FROM fw_doc_headings WHERE file_id IN ({placeholders}))"
            ),
            rusqlite::params_from_iter(chunk.iter().copied()),
        )?;
        tx.execute(
            &format!("DELETE FROM fw_doc_headings WHERE file_id IN ({placeholders})"),
            rusqlite::params_from_iter(chunk.iter().copied()),
        )?;
        deleted += tx.execute(
            &format!("DELETE FROM fw_doc_files WHERE id IN ({placeholders})"),
            rusqlite::params_from_iter(chunk.iter().copied()),
        )?;
    }
    Ok(deleted)
}

pub(super) fn index(
    tx: &Transaction<'_>,
    repo: &str,
    file: &str,
    sha: &str,
    text: &str,
    remaining: usize,
) -> Result<Vec<Symbol>> {
    let sections = markdown::sections(text, remaining.min(MAX_SECTIONS))?;
    let file_id = tx
        .prepare_cached("INSERT INTO fw_doc_files(repo,file,version,sha,body) VALUES(?,?,?,?,?)")?
        .insert(params![repo, file, VERSION, sha, text.as_bytes()])?;
    let mut heading = tx.prepare_cached(
        "INSERT INTO fw_doc_headings(file_id,ordinal,level,breadcrumb,start_line,end_line,start_byte,end_byte)
         VALUES(?,?,?,?,?,?,?,?)",
    )?;
    let mut chunk =
        tx.prepare_cached("INSERT INTO fw_doc_chunks(heading_id,start_byte,end_byte) VALUES(?,?,?)")?;
    let mut fts = tx.prepare_cached("INSERT INTO fw_doc_fts(rowid,breadcrumb,body) VALUES(?,?,?)")?;
    let mut symbols = Vec::new();
    let mut parents: Vec<(usize, String)> = Vec::new();
    let filename = clean(file.rsplit('/').next().unwrap_or(file));
    for (ordinal, section) in sections.into_iter().enumerate() {
        parents.retain(|(level, _)| *level < section.level);
        if let Some(symbol) = section.symbol(text) {
            parents.push((section.level, symbol.name.clone()));
            symbols.push(symbol);
        }
        let mut breadcrumb = filename.clone();
        for (_, title) in &parents {
            breadcrumb.push_str(SEPARATOR);
            breadcrumb.push_str(title);
        }
        let span = section.bytes;
        let heading_id = heading.insert(params![
            file_id,
            ordinal as i64,
            section.level as i64,
            breadcrumb,
            section.start as i64,
            section.end as i64,
            span.start as i64,
            span.end as i64
        ])?;
        let mut start = span.start;
        while start < span.end {
            let mut end = (start + CHUNK_BYTES).min(span.end);
            while end > start && !text.is_char_boundary(end) {
                end -= 1;
            }
            // Prefer a word boundary without losing whitespace or stalling on a giant word.
            if end < span.end
                && let Some(pos) = text[start..end].rfind(char::is_whitespace)
                && pos > 0
            {
                end = start + pos;
            }
            let id = chunk.insert(params![heading_id, start as i64, end as i64])?;
            let chunk_body = crate::rag_sqlite::headers::prepend_context_header(
                repo,
                file,
                &breadcrumb,
                &text[start..end],
            );
            fts.execute(params![id, breadcrumb, chunk_body])?;
            start = end;
        }
    }
    Ok(symbols)
}
