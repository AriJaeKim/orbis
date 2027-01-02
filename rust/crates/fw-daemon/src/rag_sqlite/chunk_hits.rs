//! Chunk hits from `docs.sqlite3`: FTS5, then a bounded scan only without FTS5.
use super::probe::{Hits, LikeSql, Probe, kind_or, search_columns};
use super::*;

/// SQL fragments for the columns this index's `chunks` table has.
struct ChunkSql<'s> {
    pcol: &'s str,
    scope: ProjectScope<'s>,
    joined_scope: ProjectScope<'s>,
    /// Source, path, kind, start line, end line, token estimate and text length.
    head: String,
    snippet: String,
}

struct ChunkRow {
    source: String,
    path: String,
    kind: String,
    start_line: i64,
    end_line: i64,
    tokens: i64,
    text_len: i64,
    snippet: String,
}

impl ChunkRow {
    /// Column 7 is the rank or the match count, which the caller reads.
    fn read(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            source: r.get(0)?,
            path: r.get(1)?,
            kind: r.get(2)?,
            start_line: r.get(3)?,
            end_line: r.get(4)?,
            tokens: r.get(5)?,
            text_len: r.get(6)?,
            snippet: r.get(8)?,
        })
    }
}

impl<'s> ChunkSql<'s> {
    fn new(probe: &Probe<'s>, ccols: &[String]) -> Option<Self> {
        let Probe { default_source, project_id, excerpts, .. } = *probe;
        let pcol = first_col(ccols, &["file", "path"])?;
        let scol = first_col(ccols, &["root", "repo", "source"]);
        let kcol = first_col(ccols, &["kind"]);
        let tcol = first_col(ccols, &["token_estimate", "tokens_est", "tokens"]);
        let bcol = first_col(ccols, &["text", "body", "content"]);
        let has_span = has_col(ccols, "start_line") && has_col(ccols, "end_line");
        let sel_src = scol.map_or_else(
            || format!("'{default_source}'"),
            |c| format!("COALESCE(c.\"{c}\", '')"),
        );
        let sel_kind = kcol.map_or_else(
            || format!("'{DEFAULT_DOCS_KIND}'"),
            |c| format!("COALESCE(c.\"{c}\", '{DEFAULT_DOCS_KIND}')"),
        );
        let sel_sl = if has_span {
            "COALESCE(c.\"start_line\", 0)"
        } else {
            "0"
        };
        let sel_el = if has_span {
            "COALESCE(c.\"end_line\", 0)"
        } else {
            "0"
        };
        let sel_tok = tcol.map_or_else(|| "0".to_owned(), |c| format!("COALESCE(c.\"{c}\", 0)"));
        let scope = ProjectScope::new(scol, "", project_id);
        let joined_scope = ProjectScope::new(scol, "c.", project_id);
        let chunk_text = bcol.map_or_else(|| "''".to_owned(), |col| format!("COALESCE(c.\"{col}\", '')"));
        let snippet = excerpt(&chunk_text, excerpts);
        let sel_blen = bcol.map_or_else(
            || "0".to_owned(),
            |c| format!("LENGTH(COALESCE(c.\"{c}\", ''))"),
        );
        Some(Self {
            pcol,
            scope,
            joined_scope,
            head: format!(
                "{sel_src}, COALESCE(c.\"{pcol}\", ''), {sel_kind}, {sel_sl}, {sel_el}, \
                 {sel_tok}, {sel_blen}"
            ),
            snippet,
        })
    }
}

impl Probe<'_> {
    /// `None` means the probe was interrupted.
    pub(super) fn chunks(&self, meta: &mut reader::Metadata, hits: &mut Hits) -> Option<()> {
        if !self.tables.contains("chunks") {
            return Some(());
        }
        let ccols = meta.columns(self.conn, "chunks");
        let Some(sql) = ChunkSql::new(self, &ccols) else {
            return Some(());
        };
        if self.tables.contains("chunks_fts") && has_col(&ccols, "id") {
            let fts = self.chunks_by_fts(&sql, meta, hits)?;
            if fts.succeeded || fts.found {
                return Some(());
            }
        }
        self.chunks_by_scan(&sql, &ccols, hits);
        Some(())
    }

    fn chunks_by_fts(
        &self,
        sql: &ChunkSql<'_>,
        meta: &mut reader::Metadata,
        hits: &mut Hits,
    ) -> Option<probe::FtsOutcome> {
        let ChunkSql { joined_scope, head, snippet, .. } = sql;
        let candidate_limit = self.candidate_limit();
        let rank_clause =
            crate::rag_chunks_rank::chunks_fts_rank_clause(&meta.columns(self.conn, "chunks_fts"));
        let fts_sql = format!(
            "SELECT {head}, \"chunks_fts\".rank, {snippet} \
             FROM \"chunks_fts\" JOIN \"chunks\" c ON c.\"id\" = \"chunks_fts\".rowid \
             WHERE \"chunks_fts\" MATCH ?{rank_clause} AND {joined_scope} ORDER BY \"chunks_fts\".rank LIMIT ?"
        );
        self.run_fts_passes(false, |query_expr| {
            let mut stmt = self.conn.prepare_cached(&fts_sql)?;
            let rows = stmt.query_map(
                &*joined_scope.params(&[&query_expr], &[&candidate_limit]),
                |r| Ok((ChunkRow::read(r)?, r.get::<_, Option<f64>>(7)?)),
            )?;
            let mut added = 0usize;
            for row_res in rows {
                let (row, rank_opt) = row_res?;
                if row.path.is_empty() {
                    continue;
                }
                let score = rank_opt.map_or(DEFAULT_HIT_SCORE, |bm| {
                    if bm.is_finite() {
                        (-bm).max(0.0)
                    } else {
                        DEFAULT_HIT_SCORE
                    }
                });
                hits.add(self.chunk_hit(row, score));
                added += 1;
            }
            Ok(added)
        })
    }

    fn chunks_by_scan(&self, sql: &ChunkSql<'_>, ccols: &[String], hits: &mut Hits) {
        let ChunkSql { pcol, scope, head, snippet, .. } = sql;
        let search_cols =
            search_columns(ccols, &["heading", "title", "text", "body", "content", pcol]);
        if search_cols.is_empty() {
            return;
        }
        let LikeSql { where_expr, score_expr } = self.like_sql("c", &search_cols);
        let scan_sql = format!(
            "SELECT {head}, ({score_expr}) AS term_hits, {snippet} \
             FROM (SELECT * FROM \"chunks\" WHERE {scope} LIMIT ?) c \
             WHERE {where_expr} ORDER BY term_hits DESC, c.\"{pcol}\" ASC LIMIT ?"
        );
        let params = self.like_params(scope, FALLBACK_CANDIDATE_MULTIPLIER);
        if let Ok(mut stmt) = self.conn.prepare(&scan_sql)
            && let Ok(rows) = stmt.query_map(params_from_iter(params), |r| {
                Ok((ChunkRow::read(r)?, r.get::<_, i64>(7)?))
            })
        {
            for (row, thits) in rows.flatten() {
                if !row.path.is_empty() {
                    hits.add(self.chunk_hit(row, thits.max(1) as f64));
                }
            }
        }
    }

    fn chunk_hit(&self, row: ChunkRow, score: f64) -> RawRagProbeHit {
        let blen_u64 = u64::try_from(row.text_len).unwrap_or(0);
        let lines = calc_lines(row.start_line, row.end_line, blen_u64);
        let tok_u64 = u64::try_from(row.tokens).unwrap_or(0);
        let tokens_est = if tok_u64 > 0 {
            tok_u64
        } else {
            MIN_SYMBOL_TOKENS_EST
                .max(blen_u64 / CHARS_PER_TOKEN_EST)
                .max(lines.saturating_mul(TOKENS_PER_LINE_EST))
        };
        let source = self.source_or_default(row.source);
        let snippet = if self.excerpts && !row.snippet.is_empty() {
            headers::prepend_context_header(&source, &row.path, "", &row.snippet)
        } else {
            row.snippet
        };
        RawRagProbeHit {
            symbol: String::new(),
            snippet,
            path: row.path,
            source,
            kind: kind_or(row.kind, DEFAULT_DOCS_KIND),
            lines,
            score: Some(round_score(score)),
            tokens_est,
            file_tokens_est: None,
        }
    }
}
