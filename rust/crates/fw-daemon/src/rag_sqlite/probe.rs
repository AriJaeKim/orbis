//! What one database probe searches for, and the hits it collects.
use super::*;

pub(super) struct Probe<'p> {
    pub(super) conn: &'p Connection,
    pub(super) tables: &'p BTreeSet<String>,
    pub(super) fcols: &'p [String],
    pub(super) terms: &'p [String],
    pub(super) top_k: usize,
    pub(super) default_source: &'p str,
    pub(super) default_kind: &'p str,
    pub(super) project_id: Option<&'p str>,
    pub(super) excerpts: bool,
    pub(super) specific_fts_q: Option<&'p str>,
    pub(super) full_fts_q: Option<&'p str>,
    pub(super) like_patterns: &'p [String],
}

/// Hits in the order found. A repeated hit updates the first one.
#[derive(Default)]
pub(super) struct Hits {
    pub(super) rows: Vec<RawRagProbeHit>,
    seen: HashMap<blake3::Hash, usize>,
}

impl Hits {
    pub(super) fn add(&mut self, hit: RawRagProbeHit) {
        upsert_hit(&mut self.rows, &mut self.seen, hit);
    }
}

/// What the FTS passes over one table established.
pub(super) struct FtsOutcome {
    /// A pass ran, or the query has no FTS tokens, so no fallback scan is needed.
    pub(super) succeeded: bool,
    pub(super) found: bool,
}

/// `LIKE` conditions over the joined text columns of one table.
pub(super) struct LikeSql {
    pub(super) where_expr: String,
    pub(super) score_expr: String,
}

impl Probe<'_> {
    pub(super) fn source_or_default(&self, source: String) -> String {
        if source.is_empty() {
            self.default_source.to_owned()
        } else {
            source
        }
    }

    pub(super) fn candidate_limit(&self) -> i64 {
        (self.top_k * FTS_CANDIDATE_MULTIPLIER) as i64
    }

    /// Runs the specific query, then the full one if nothing was found. `None` means the
    /// probe was interrupted. Any other error leaves the rows already read in place.
    pub(super) fn run_fts_passes(
        &self,
        mut found: bool,
        mut run: impl FnMut(&str) -> rusqlite::Result<usize>,
    ) -> Option<FtsOutcome> {
        let mut succeeded = false;
        let mut pass = |query: &str, found: &mut bool| {
            match run(query) {
                Ok(added) => {
                    succeeded = true;
                    *found |= added > 0;
                }
                Err(ref err) if is_sqlite_interrupted(err) => return None,
                Err(_) => {}
            }
            Some(())
        };
        if let Some(query) = self.specific_fts_q {
            pass(query, &mut found)?;
        }
        if (!found || self.specific_fts_q.is_none())
            && let Some(query) = self.full_fts_q
        {
            pass(query, &mut found)?;
        }
        // If FTS5 exists and query had no valid FTS tokens (e.g. `%other%`),
        // treat FTS as authoritative rather than doing an unindexed table scan.
        succeeded |= self.full_fts_q.is_none();
        Some(FtsOutcome { succeeded, found })
    }

    /// `alias` qualifies the columns, such as `s`.
    pub(super) fn like_sql(&self, alias: &str, search_cols: &[&str]) -> LikeSql {
        let hay = search_cols
            .iter()
            .map(|c| format!("LOWER(COALESCE({alias}.\"{c}\", ''))"))
            .collect::<Vec<_>>()
            .join(" || char(10) || ");
        let like_patterns = self.like_patterns;
        let where_expr = (0..like_patterns.len())
            .map(|_| format!("({hay}) LIKE ? ESCAPE '\\'"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let score_expr = (0..like_patterns.len())
            .map(|_| format!("(CASE WHEN ({hay}) LIKE ? ESCAPE '\\' THEN 1 ELSE 0 END)"))
            .collect::<Vec<_>>()
            .join(" + ");
        LikeSql { where_expr, score_expr }
    }

    /// Parameters in `like_sql` order: scores, scope, scan cap, conditions, row limit.
    pub(super) fn like_params(&self, scope: &ProjectScope<'_>, multiplier: usize) -> Vec<SqlValue> {
        let like_patterns = self.like_patterns;
        let mut params: Vec<SqlValue> = Vec::with_capacity(like_patterns.len() * 2 + 2);
        for pat in like_patterns {
            params.push(SqlValue::Text(pat.clone()));
        }
        scope.push_value(&mut params);
        params.push(SqlValue::Integer(MAX_FALLBACK_SCAN_ROWS as i64));
        for pat in like_patterns {
            params.push(SqlValue::Text(pat.clone()));
        }
        params.push(SqlValue::Integer(
            (self.top_k * multiplier) as i64,
        ));
        params
    }

    /// 3. Bounded `files` path fallback when no symbol/chunk hits were found.
    pub(super) fn files(&self, hits: &mut Hits) {
        let (fcols, default_source) = (self.fcols, self.default_source);
        let Some(pcol) = first_col(fcols, &["file", "path"]) else { return };
        let scol = first_col(fcols, &["repo", "root", "source"]);
        let scope = ProjectScope::new(scol, "", self.project_id);
        let sel_src = scol.map_or_else(
            || format!("'{default_source}'"),
            |c| format!("COALESCE(f.\"{c}\", '')"),
        );
        let sel_size = if has_col(fcols, "size") {
            "COALESCE(f.\"size\", 0)"
        } else {
            "0"
        };
        let mut search_cols = vec![pcol];
        if has_col(fcols, "language") {
            search_cols.push("language");
        }
        let LikeSql { where_expr, score_expr } = self.like_sql("f", &search_cols);
        let sql = format!(
            "SELECT {sel_src}, COALESCE(f.\"{pcol}\", ''), {sel_size}, ({score_expr}) AS term_hits \
             FROM (SELECT * FROM \"files\" WHERE {scope} LIMIT ?) f \
             WHERE {where_expr} ORDER BY term_hits DESC, f.\"{pcol}\" ASC LIMIT ?"
        );
        let params = self.like_params(&scope, FILES_FALLBACK_MULTIPLIER);

        if let Ok(mut stmt) = self.conn.prepare(&sql)
            && let Ok(rows) = stmt.query_map(params_from_iter(params), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
        {
            for (r_src, r_path, r_sz, thits) in rows.flatten() {
                if r_path.is_empty() {
                    continue;
                }
                let sz = u64::try_from(r_sz).unwrap_or(0);
                let lines = if sz > 0 {
                    (sz / CHARS_PER_LINE_EST).max(MIN_HIT_LINES)
                } else {
                    MIN_HIT_LINES
                };
                let tokens_est = if sz > 0 {
                    (sz / CHARS_PER_TOKEN_EST).max(1)
                } else {
                    DEFAULT_FILE_FALLBACK_TOKENS_EST
                };
                let file_tok = (sz > 0).then(|| (sz / CHARS_PER_TOKEN_EST).max(1));
                hits.add(RawRagProbeHit {
                    symbol: String::new(),
                    snippet: String::new(),
                    path: r_path,
                    source: self.source_or_default(r_src),
                    kind: DEFAULT_FILE_KIND.to_owned(),
                    lines,
                    score: Some(round_score(thits.max(1) as f64)),
                    tokens_est,
                    file_tokens_est: file_tok,
                });
            }
        }
    }
}

/// The candidates that exist in the table, each once.
pub(super) fn search_columns<'c>(cols: &[String], candidates: &[&'c str]) -> Vec<&'c str> {
    let mut search_cols: Vec<&str> = Vec::new();
    for &cand in candidates {
        if has_col(cols, cand) && !search_cols.contains(&cand) {
            search_cols.push(cand);
        }
    }
    search_cols
}

pub(super) fn kind_or(kind: String, default: &str) -> String {
    if kind.is_empty() { default.to_owned() } else { kind }
}
