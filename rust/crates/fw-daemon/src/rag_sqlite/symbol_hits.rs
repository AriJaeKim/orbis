//! Symbol hits: indexed names, then FTS5, then a bounded scan only without FTS5.
use super::probe::{Hits, LikeSql, Probe, kind_or, search_columns};
use super::*;

/// SQL fragments for the columns this index's `symbols` table has.
struct SymbolSql<'s> {
    pcol: &'s str,
    scol: Option<&'s str>,
    scope: ProjectScope<'s>,
    joined_scope: ProjectScope<'s>,
    has_id: bool,
    has_name: bool,
    has_is_test: bool,
    demote_tests: bool,
    /// Source, path, kind, start line, end line and metadata length.
    head: String,
    sel_name: &'static str,
    display_name: String,
    snippet: String,
}

struct SymbolRow {
    source: String,
    path: String,
    kind: String,
    start_line: i64,
    end_line: i64,
    meta_len: i64,
    name: String,
    snippet: String,
}

impl SymbolRow {
    /// `name` and `snippet` are column indexes. The other columns are always first.
    fn read(r: &rusqlite::Row<'_>, name: usize, snippet: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            source: r.get(0)?,
            path: r.get(1)?,
            kind: r.get(2)?,
            start_line: r.get(3)?,
            end_line: r.get(4)?,
            meta_len: r.get(5)?,
            name: r.get(name)?,
            snippet: r.get(snippet)?,
        })
    }
}

impl<'s> SymbolSql<'s> {
    fn new(probe: &Probe<'s>, scols: &[String]) -> Option<Self> {
        let Probe { default_source, default_kind, project_id, excerpts, .. } = *probe;
        let pcol = first_col(scols, &["file", "path"])?;
        let scol = first_col(scols, &["repo", "root", "source"]);
        let kcol = first_col(scols, &["kind"]);
        let scope = ProjectScope::new(scol, "", project_id);
        let joined_scope = ProjectScope::new(scol, "s.", project_id);
        let has_span = has_col(scols, "start_line") && has_col(scols, "end_line");
        let has_id = has_col(scols, "id");
        let has_name = has_col(scols, "name");

        let sel_src = scol.map_or_else(
            || format!("'{default_source}'"),
            |c| format!("COALESCE(s.\"{c}\", '')"),
        );
        let sel_kind = kcol.map_or_else(
            || format!("'{default_kind}'"),
            |c| format!("COALESCE(s.\"{c}\", '{default_kind}')"),
        );
        let sel_sl = if has_span {
            "COALESCE(s.\"start_line\", 0)"
        } else {
            "0"
        };
        let sel_el = if has_span {
            "COALESCE(s.\"end_line\", 0)"
        } else {
            "0"
        };
        let sel_sig = if has_col(scols, "signature") {
            "COALESCE(s.\"signature\", '')"
        } else {
            "''"
        };
        let sel_doc = if has_col(scols, "doc_summary") {
            "COALESCE(s.\"doc_summary\", '')"
        } else {
            "''"
        };
        let sel_name = if has_name {
            "COALESCE(s.\"name\", '')"
        } else {
            "''"
        };

        let snippet = excerpt(&format!("COALESCE(NULLIF({sel_doc}, ''), {sel_sig})"), excerpts);
        let display_name = excerpt(sel_name, excerpts);
        Some(Self {
            pcol,
            scol,
            scope,
            joined_scope,
            has_id,
            has_name,
            has_is_test: has_col(scols, "is_test"),
            demote_tests: !crate::dynamic_rag::symbols_rank::asks_for_tests(probe.terms),
            head: format!(
                "{sel_src}, COALESCE(s.\"{pcol}\", ''), {sel_kind}, {sel_sl}, {sel_el}, \
                 LENGTH({sel_sig}) + LENGTH({sel_doc})"
            ),
            sel_name,
            display_name,
            snippet,
        })
    }
}

impl Probe<'_> {
    /// `None` means the probe was interrupted.
    pub(super) fn symbols(&self, meta: &mut reader::Metadata, hits: &mut Hits) -> Option<()> {
        if self.tables.contains("symbols") {
            let scols = meta.columns(self.conn, "symbols");
            if let Some(sql) = SymbolSql::new(self, &scols) {
                let mut found = sql.has_name && self.symbols_by_name(&sql, meta, hits);
                let mut fts_succeeded = false;
                if self.tables.contains("symbols_fts") && sql.has_id {
                    let fts = self.symbols_by_fts(&sql, meta, found, hits)?;
                    (fts_succeeded, found) = (fts.succeeded, fts.found);
                }
                if !fts_succeeded && !found {
                    self.symbols_by_scan(&sql, &scols, hits);
                }
            }
        } else if self.tables.contains("symbols_fts")
            && let Some(fts_q) = self.specific_fts_q.or(self.full_fts_q)
        {
            self.symbols_fts_only(fts_q, meta, hits)?;
        }
        Some(())
    }

    /// 1a. Indexed exact / prefix lookup on `symbols.name` when backed by an index.
    fn symbols_by_name(&self, sql: &SymbolSql<'_>, meta: &mut reader::Metadata, hits: &mut Hits) -> bool {
        let SymbolSql { scol, joined_scope, head, sel_name, display_name, snippet, .. } = sql;
        let conn = self.conn;
        let sym_indexes = meta.indexes.get_or_insert_with(|| load_table_indexes(conn, "symbols"));
        let repo_col = scol.filter(|sc| has_index_prefix(sym_indexes, &[sc, "name"]));
        if repo_col.is_none() && !has_index_prefix(sym_indexes, &["name"]) {
            return false;
        }
        // One lookup per repo when the index starts with the repo, else one without it.
        let (repos, repo_key) = match (repo_col, self.project_id) {
            (Some(sc), Some(id)) => (vec![Some(id.to_owned())], format!("s.\"{sc}\" = ? AND ")),
            (Some(sc), None) => (
                meta.repos
                    .get_or_insert_with(|| load_repo_scopes(conn, self.tables, self.fcols, sc))
                    .iter()
                    .cloned()
                    .map(Some)
                    .collect(),
                format!("s.\"{sc}\" = ? AND "),
            ),
            (None, _) => (vec![None], String::new()),
        };
        let exact_order = if sql.has_is_test && sql.demote_tests {
            "ORDER BY COALESCE(s.\"is_test\", 0) ASC "
        } else {
            ""
        };
        let candidate_limit = self.candidate_limit();
        let mut found = false;
        let mut lookup = |stmt: &mut rusqlite::CachedStatement<'_>,
                          names: &[&str],
                          limit: i64,
                          bonus: f64,
                          hits: &mut Hits| {
            for repo in &repos {
                let mut keys: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(names.len() + 1);
                if let Some(repo) = repo {
                    keys.push(repo);
                }
                keys.extend(names.iter().map(|name| name as &dyn rusqlite::ToSql));
                if let Ok(rows) = stmt.query_map(&*joined_scope.params(&keys, &[&limit]), |r| {
                    SymbolRow::read(r, 6, 7)
                }) {
                    for row in rows.flatten() {
                        found |= self.add_named(row, bonus, hits);
                    }
                }
            }
        };

        let exact_sql = format!(
            "SELECT {head}, {sel_name}, {snippet} \
             FROM \"symbols\" s WHERE {repo_key}s.\"name\" = ? AND {joined_scope} {exact_order}LIMIT ?"
        );
        if let Ok(mut stmt) = conn.prepare_cached(&exact_sql) {
            for term in self.terms {
                if term.contains('%') || term.contains('*') {
                    continue;
                }
                let (lookup_name, exact_limit) =
                    match crate::dynamic_rag::tokenize::split_qualified_path(term) {
                        Some((_, tail)) => (tail, (candidate_limit * 4).max(64)),
                        None => (term.as_str(), candidate_limit),
                    };
                lookup(&mut stmt, &[lookup_name], exact_limit, EXACT_NAME_SCORE_BONUS, hits);
            }
        }

        // Indexed prefix lookup when exact hits haven't already filled `top_k`.
        let prefix_sql = format!(
            "SELECT {head}, {display_name}, {snippet} \
             FROM \"symbols\" s WHERE {repo_key}s.\"name\" >= ? AND s.\"name\" < ? AND {joined_scope} LIMIT ?"
        );
        if hits.rows.len() < self.top_k
            && let Ok(mut stmt) = conn.prepare_cached(&prefix_sql)
        {
            for term in self.terms {
                if term.len() < MIN_PREFIX_TERM_LEN
                    || term.contains('%')
                    || term.contains('*')
                    || term.contains("::")
                {
                    continue;
                }
                let Some(upper) = next_lexicographic_prefix(term) else {
                    continue;
                };
                lookup(&mut stmt, &[term, &upper], candidate_limit, PREFIX_NAME_SCORE_BONUS, hits);
            }
        }
        found
    }

    /// 1b. FTS5 MATCH with schema-guarded BM25F weights and pre-LIMIT test demotion.
    fn symbols_by_fts(
        &self,
        sql: &SymbolSql<'_>,
        meta: &mut reader::Metadata,
        found: bool,
        hits: &mut Hits,
    ) -> Option<probe::FtsOutcome> {
        let SymbolSql { joined_scope, head, sel_name, snippet, .. } = sql;
        let candidate_limit = self.candidate_limit();
        let ftscols = meta.columns(self.conn, "symbols_fts");
        let rank_clause =
            crate::dynamic_rag::symbols_rank::symbols_fts_rank_clause(&ftscols);
        // ORDER BY rank scores every match before LIMIT. When indexed
        // names already fill the page, only rerank a bounded supplement.
        let saturated = hits.rows.len() >= self.top_k;
        let order = if saturated {
            String::new()
        } else {
            crate::dynamic_rag::symbols_rank::pre_limit_order_clause(
                "s.",
                sql.pcol,
                sql.has_is_test,
                sql.demote_tests,
            )
        };
        let limit = if saturated {
            candidate_limit * SATURATED_FTS_MULTIPLIER
        } else {
            candidate_limit
        };
        let fts_sql = format!(
            "SELECT {head}, \"symbols_fts\".rank, {sel_name}, {snippet} \
             FROM \"symbols_fts\" JOIN \"symbols\" s ON s.\"id\" = \"symbols_fts\".rowid \
             WHERE \"symbols_fts\" MATCH ?{rank_clause} AND {joined_scope} {order} LIMIT ?"
        );
        self.run_fts_passes(found, |query_expr| {
            let mut stmt = self.conn.prepare_cached(&fts_sql)?;
            let rows = stmt.query_map(&*joined_scope.params(&[&query_expr], &[&limit]), |r| {
                Ok((SymbolRow::read(r, 7, 8)?, r.get::<_, Option<f64>>(6)?))
            })?;
            let mut added = 0usize;
            for row_res in rows {
                let (mut row, rank_opt) = row_res?;
                if row.path.is_empty() {
                    continue;
                }
                row.source = self.source_or_default(row.source);
                let score = symbol_relevance(rank_opt) + self.name_bonus(&row, sql.has_name);
                let symbol = std::mem::take(&mut row.name);
                hits.add(self.symbol_hit(row, symbol, score));
                added += 1;
            }
            Ok(added)
        })
    }

    /// 1c. Bounded fallback ONLY when `symbols_fts` is absent or errored.
    fn symbols_by_scan(&self, sql: &SymbolSql<'_>, scols: &[String], hits: &mut Hits) {
        let SymbolSql { pcol, scope, head, sel_name, snippet, .. } = sql;
        let search_cols = search_columns(
            scols,
            &[
                "name",
                "qualname",
                "signature",
                "doc_summary",
                "name_words",
                "alias_words",
                "text",
                "content",
                pcol,
            ],
        );
        if search_cols.is_empty() {
            return;
        }
        let LikeSql { where_expr, score_expr } = self.like_sql("s", &search_cols);
        let scan_sql = format!(
            "SELECT {head}, {sel_name}, ({score_expr}) AS term_hits, {snippet} \
             FROM (SELECT * FROM \"symbols\" WHERE {scope} LIMIT ?) s \
             WHERE {where_expr} ORDER BY term_hits DESC, s.\"{pcol}\" ASC LIMIT ?"
        );
        let params = self.like_params(scope, FALLBACK_CANDIDATE_MULTIPLIER);
        if let Ok(mut stmt) = self.conn.prepare(&scan_sql)
            && let Ok(rows) = stmt.query_map(params_from_iter(params), |r| {
                Ok((SymbolRow::read(r, 6, 8)?, r.get::<_, i64>(7)?))
            })
        {
            for (mut row, thits) in rows.flatten() {
                if row.path.is_empty() {
                    continue;
                }
                row.source = self.source_or_default(row.source);
                let name_l = row.name.to_lowercase();
                let path_l = row.path.to_lowercase();
                let bonus: f64 = self
                    .terms
                    .iter()
                    .filter(|t| {
                        let tl = t.to_lowercase();
                        tl == name_l || path_l.contains(&tl)
                    })
                    .count() as f64
                    * FALLBACK_NAME_OR_PATH_BONUS;
                let base = (thits.max(1)) as f64;
                let symbol = std::mem::take(&mut row.name);
                hits.add(self.symbol_hit(row, symbol, base + bonus));
            }
        }
    }

    /// An index that has the FTS table without the `symbols` table behind it.
    fn symbols_fts_only(
        &self,
        fts_q: &str,
        meta: &mut reader::Metadata,
        hits: &mut Hits,
    ) -> Option<()> {
        let Probe { conn, terms, default_source, default_kind, project_id, excerpts, .. } = *self;
        let ftscols = meta.columns(conn, "symbols_fts");
        let Some(pcol) = first_col(&ftscols, &["path", "file"]) else {
            return Some(());
        };
        let scol = first_col(&ftscols, &["repo", "root", "source"]);
        let kcol = first_col(&ftscols, &["kind"]);
        let scope = ProjectScope::new(scol, "", project_id);
        let display_name = excerpt(if has_col(&ftscols, "name") { "COALESCE(name, '')" } else { "''" }, excerpts);
        let snippet = excerpt(if has_col(&ftscols, "doc_summary") { "COALESCE(doc_summary, '')" } else { "''" }, excerpts);
        let sel_src = scol.map_or_else(
            || format!("'{default_source}'"),
            |c| format!("COALESCE(\"{c}\", '')"),
        );
        let sel_kind = kcol.map_or_else(
            || format!("'{default_kind}'"),
            |c| format!("COALESCE(\"{c}\", '{default_kind}')"),
        );
        let rank_clause =
            crate::dynamic_rag::symbols_rank::symbols_fts_rank_clause(&ftscols);
        let demote_tests = !crate::dynamic_rag::symbols_rank::asks_for_tests(terms);
        let order = crate::dynamic_rag::symbols_rank::pre_limit_order_clause(
            "",
            pcol,
            false,
            demote_tests,
        );
        let sql = format!(
            "SELECT {sel_src}, COALESCE(\"{pcol}\", ''), {sel_kind}, \"symbols_fts\".rank, {display_name}, {snippet} \
             FROM \"symbols_fts\" WHERE \"symbols_fts\" MATCH ?{rank_clause} AND {scope} {order} LIMIT ?"
        );
        let limit = self.candidate_limit();
        if let Some(mut stmt) = optional_fts(conn.prepare_cached(&sql))?
            && let Some(rows) = optional_fts(stmt.query_map(&*scope.params(&[&fts_q], &[&limit]), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<f64>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            }))?
        {
            for row in rows {
                let Some((r_src, r_path, r_kind, rank_opt, symbol, snippet)) = optional_fts(row)? else {
                    continue;
                };
                if r_path.is_empty() {
                    continue;
                }
                hits.add(RawRagProbeHit {
                    path: r_path,
                    source: self.source_or_default(r_src),
                    kind: kind_or(r_kind, default_kind),
                    symbol,
                    snippet,
                    lines: MIN_HIT_LINES,
                    score: Some(round_score(symbol_relevance(rank_opt))),
                    tokens_est: FTS_ONLY_DEFAULT_TOKENS_EST,
                    file_tokens_est: None,
                });
            }
        }
        Some(())
    }

    /// Adds a row found by name. Returns `false` when it has no path.
    fn add_named(&self, mut row: SymbolRow, base_bonus: f64, hits: &mut Hits) -> bool {
        if row.path.is_empty() {
            return false;
        }
        row.source = self.source_or_default(row.source);
        let score = qualified_name_bonus(self.terms, &row.source, &row.path, &row.name)
            .unwrap_or(DEFAULT_HIT_SCORE + base_bonus);
        let symbol = if self.excerpts {
            row.name
                .chars()
                .take(crate::rag_admin::MAX_INDEX_EXCERPT_CHARS)
                .collect()
        } else {
            String::new()
        };
        hits.add(self.symbol_hit(row, symbol, score));
        true
    }

    fn name_bonus(&self, row: &SymbolRow, has_name: bool) -> f64 {
        let terms = self.terms;
        if let Some(qbonus) = qualified_name_bonus(terms, &row.source, &row.path, &row.name) {
            qbonus
        } else if has_name && terms.iter().any(|t| t.eq_ignore_ascii_case(&row.name)) {
            DEFAULT_HIT_SCORE + EXACT_NAME_SCORE_BONUS
        } else if terms
            .iter()
            .any(|t| t.len() >= MIN_PREFIX_TERM_LEN && row.name.starts_with(t))
        {
            DEFAULT_HIT_SCORE + PREFIX_NAME_SCORE_BONUS
        } else {
            0.0
        }
    }

    fn symbol_hit(&self, row: SymbolRow, symbol: String, score: f64) -> RawRagProbeHit {
        let lines = calc_lines(row.start_line, row.end_line, 0);
        let meta_u64 = u64::try_from(row.meta_len).unwrap_or(0);
        let tokens_est = MIN_SYMBOL_TOKENS_EST
            .max(lines.saturating_mul(TOKENS_PER_LINE_EST))
            .max(meta_u64 / CHARS_PER_TOKEN_EST);
        RawRagProbeHit {
            symbol,
            snippet: row.snippet,
            path: row.path,
            source: row.source,
            kind: kind_or(row.kind, self.default_kind),
            lines,
            score: Some(round_score(score)),
            tokens_est,
            file_tokens_est: None,
        }
    }
}
