impl LocalRagBackend {
    pub fn new(index_path: impl Into<PathBuf>) -> Self {
        Self::with_prober_and_ttl(
            index_path,
            Some(Arc::new(NativeSqliteRagProber)),
            RAG_CACHE_TTL,
        )
    }

    // Only profile discovery supplies independently configured index roots.
    pub(crate) fn for_profile(index: PathBuf, roots: impl IntoIterator<Item = PathBuf>) -> Self {
        let owned_root = roots
            .into_iter()
            .find(|root| root.join("symbols.sqlite3") == index);
        Self {
            owned_root,
            ..Self::new(index)
        }
    }

    fn retry_recovered<T>(&self, mut read: impl FnMut() -> Option<T>) -> Option<T> {
        read().or_else(|| {
            crate::rag_sqlite::reader::recovery::rebuild(
                self.owned_root.as_deref()?,
                &self.index_path,
            )?;
            read()
        })
    }

    #[must_use]
    pub fn with_prober_and_ttl(
        index_path: impl Into<PathBuf>,
        prober: Option<Arc<dyn RagSqliteProbeRunner>>,
        ttl: Duration,
    ) -> Self {
        Self {
            index_path: index_path.into(),
            owned_root: None,
            prober,
            ttl,
            state: Arc::new(Mutex::new(RagStatsCacheState::default())),
            search_cache: Arc::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn probe_in_flight(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .in_flight
    }

    fn validated_path(&self) -> Option<&Path> {
        if self.index_path.as_os_str().is_empty() || has_parent_dir(&self.index_path) {
            return None;
        }
        verify_parent_no_reparse(&self.index_path).ok()?;
        match regular_exists_no_follow(&self.index_path) {
            Ok(true) => Some(self.index_path.as_path()),
            Ok(false) => {
                crate::rag_sqlite::reader::recovery::rebuild(
                    self.owned_root.as_deref()?,
                    &self.index_path,
                )?;
                Some(&self.index_path)
            }
            _ => None,
        }
    }

    fn cached_or_spawn_probe(
        &self,
        path: &Path,
        force_refresh: bool,
    ) -> (Option<RagSqliteStats>, bool) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stale = force_refresh || guard.cached_at.is_none_or(|ts| ts.elapsed() >= self.ttl);
        if stale
            && !guard.in_flight
            && let Some(prober) = self.prober.clone()
        {
            guard.in_flight = true;
            let state = Arc::clone(&self.state);
            let owned_path = path.to_path_buf();
            let in_flight_guard = RagProbeInFlightGuard {
                state: Arc::clone(&state),
            };
            drop(guard);
            let _ = thread::Builder::new()
                .name("fw-rag-probe".into())
                .spawn(move || {
                    let _guard = in_flight_guard;
                    let primary = prober.probe_sqlite(&owned_path);
                    let (secondary, secondary_failed) = match sibling_docs_path(&owned_path) {
                        Ok(Some(docs_path)) => match prober.probe_sqlite(&docs_path) {
                            Some(s) => (Some(s), false),
                            None => (None, true),
                        },
                        Ok(None) => (None, false),
                        Err(()) => (None, true),
                    };
                    let any_existing_failed = primary.is_none() || secondary_failed;
                    let probed = match (primary, secondary) {
                        (Some(p), Some(s)) => Some(merge_rag_sqlite_stats(p, s)),
                        (Some(p), None) | (None, Some(p)) => Some(p),
                        (None, None) => None,
                    };
                    let mut guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.cached_at = Some(Instant::now());
                    if any_existing_failed {
                        // Preserve last complete cached snapshot on partial or full transient DB failure.
                        if guard.stats.is_some() {
                            guard.stats_stale = true;
                        } else if let Some(partial) = probed {
                            guard.stats = Some(partial);
                            guard.stats_stale = true;
                        }
                    } else if let Some(fresh) = probed {
                        guard.stats = Some(fresh);
                        guard.stats_stale = false;
                    }
                });
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return (guard.stats.clone(), guard.stats_stale);
        }
        (guard.stats.clone(), guard.stats_stale)
    }
    fn search_paths(&self, include_docs: bool) -> Option<(&Path, Option<PathBuf>)> {
        let path = self.validated_path()?;
        if !validate_sqlite_sidecars_no_reparse(path) {
            return None;
        }
        let docs_path = if !include_docs {
            None
        } else {
            sibling_docs_path(path).ok()?
        };
        Some((path, docs_path))
    }

    fn probe_with_docs(
        &self,
        terms: &[String],
        include_docs: bool,
        project: Option<&str>,
    ) -> RagProbeReport {
        let started = Instant::now();
        let bounded_terms: Vec<String> = terms
            .iter()
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
            .take(crate::rag_sqlite::MAX_PROBE_TERMS)
            .map(|t| truncate_term_utf8(t, crate::rag_sqlite::MAX_PROBE_TERM_BYTES))
            .collect();
        if bounded_terms.is_empty() {
            return RagProbeReport::unavailable(terms.to_vec());
        }
        let Some(prober) = self.prober.as_deref() else {
            return RagProbeReport::unavailable(terms.to_vec());
        };
        let Some((path, docs_path)) = self.search_paths(include_docs) else {
            return RagProbeReport::unavailable(terms.to_vec());
        };
        use crate::rag_sqlite::read_cache::{Key, Mode};
        let raw = self.retry_recovered(|| {
            let key = Key {
                index: path,
                docs: docs_path.as_deref(),
                terms: &bounded_terms,
                limit: RAG_PROBE_TOP_K,
                project,
                mode: if include_docs {
                    Mode::Probe
                } else {
                    Mode::Symbols
                },
            };
            self.search_cache.get_or_query(key, || match project {
                Some(id) => crate::rag_sqlite::query(
                    path,
                    docs_path.as_deref(),
                    &bounded_terms,
                    RAG_PROBE_TOP_K,
                    Some(id),
                    false,
                    include_docs,
                ),
                None if !include_docs => {
                    prober.query_symbols(path, &bounded_terms, RAG_PROBE_TOP_K)
                }
                None => {
                    prober.query_terms(path, docs_path.as_deref(), &bounded_terms, RAG_PROBE_TOP_K)
                }
            })
        });
        let Some(raw_hits) = raw else {
            return RagProbeReport::unavailable(terms.to_vec());
        };

        let home = default_home_dir().map(|p| p.to_string_lossy().into_owned());
        let mut ranked: Vec<(RagProbeHit, Option<u64>)> = raw_hits
            .into_iter()
            .filter_map(|raw| {
                let clean_path = scrub_rag_probe_field(raw.path.trim(), home.as_deref());
                if clean_path.is_empty() {
                    return None;
                }
                let clean_source = scrub_rag_probe_field(raw.source.trim(), home.as_deref());
                let clean_kind = scrub_rag_probe_field(raw.kind.trim(), home.as_deref());
                let score = raw
                    .score
                    .filter(|s| s.is_finite())
                    .and_then(|s| round_dp(s, 4));
                let hit = RagProbeHit {
                    path: clean_path,
                    source: if clean_source.is_empty() {
                        "symbols".to_owned()
                    } else {
                        clean_source
                    },
                    kind: if clean_kind.is_empty() {
                        "symbol".to_owned()
                    } else {
                        clean_kind
                    },
                    lines: raw.lines.max(1),
                    score,
                    tokens_est: raw.tokens_est.max(1),
                };
                Some((hit, raw.file_tokens_est.filter(|&v| v > 0)))
            })
            .collect();

        ranked.sort_by(|(a, _), (b, _)| {
            b.score
                .unwrap_or(0.0)
                .total_cmp(&a.score.unwrap_or(0.0))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.source.cmp(&b.source))
                .then_with(|| a.kind.cmp(&b.kind))
        });
        ranked.truncate(RAG_PROBE_TOP_K);

        let (topk_tokens_est, full_file_tokens_est, savings_pct_est) = if ranked.is_empty() {
            (None, None, None)
        } else {
            let topk = ranked
                .iter()
                .map(|(h, _)| h.tokens_est)
                .fold(0u64, u64::saturating_add);
            let mut per_file: BTreeMap<(String, String), (u64, Option<u64>)> = BTreeMap::new();
            let mut all_known = true;
            for (hit, file_tok) in &ranked {
                let entry = per_file
                    .entry((hit.source.clone(), hit.path.clone()))
                    .or_insert((0, *file_tok));
                entry.0 = entry.0.saturating_add(hit.tokens_est);
                if entry.1.is_none() {
                    entry.1 = *file_tok;
                }
            }
            for &(_, ft) in per_file.values() {
                if ft.is_none() {
                    all_known = false;
                    break;
                }
            }
            if all_known && !per_file.is_empty() {
                let full = per_file
                    .values()
                    .map(|&(hit_sum, ft)| ft.unwrap_or(0).max(hit_sum))
                    .fold(0u64, u64::saturating_add);
                let savings = if full > 0 {
                    let saved = full.saturating_sub(topk);
                    round_dp((saved as f64 / full as f64) * 100.0, 1).map(|v| v.clamp(0.0, 100.0))
                } else {
                    None
                };
                (Some(topk), (full > 0).then_some(full), savings)
            } else {
                (Some(topk), None, None)
            }
        };

        let hits = ranked.into_iter().map(|(h, _)| h).collect();
        RagProbeReport {
            available: true,
            terms: terms.to_vec(),
            k: RAG_PROBE_TOP_K,
            hits,
            latency_ms: Some(elapsed_ms(started)),
            topk_tokens_est,
            full_file_tokens_est,
            savings_pct_est,
        }
    }
}

impl RagBackend for LocalRagBackend {
    fn probe_project(&self, terms: &[String], project: &str, include_docs: bool) -> RagProbeReport {
        self.probe_with_docs(terms, include_docs, Some(project))
    }

    fn search_local(
        &self,
        terms: &[String],
        project_id: Option<&str>,
        limit: usize,
    ) -> Option<Vec<RawRagProbeHit>> {
        let (path, docs_path) = self.search_paths(true)?;
        self.retry_recovered(|| {
            self.search_cache
                .query(path, docs_path.as_deref(), terms, limit, project_id)
        })
    }

    fn sync_path(&self) -> Option<&Path> {
        self.validated_path()
            .filter(|p| p.ends_with("symbols.sqlite3") || p.ends_with("docs.sqlite3"))
    }

    fn symbol_rebuild_path(&self) -> Option<&Path> {
        self.validated_path()
            .filter(|p| p.ends_with("symbols.sqlite3"))
    }

    fn contents(&self, force_refresh: bool) -> RagContentsReport {
        let Some(path) = self.validated_path() else {
            return RagContentsReport::unavailable();
        };
        let Ok(meta) = std::fs::metadata(path) else {
            return RagContentsReport::unavailable();
        };
        let mut size_bytes = meta.len();
        let mut latest_mtime = meta.modified().ok();
        let wal_path = PathBuf::from(format!("{}-wal", path.display()));
        if let Ok(wal_meta) = std::fs::metadata(&wal_path)
            && wal_meta.is_file()
            && wal_meta.len() > 0
        {
            size_bytes = size_bytes.saturating_add(wal_meta.len());
            if let Ok(wal_m) = wal_meta.modified()
                && latest_mtime.is_none_or(|cur| wal_m > cur)
            {
                latest_mtime = Some(wal_m);
            }
        }
        let updated_at = latest_mtime.and_then(system_time_to_rfc3339);
        let (stats, stats_stale) = self.cached_or_spawn_probe(path, force_refresh);
        let (
            total_files,
            total_chunks,
            vectors,
            sources,
            files,
            files_truncated,
            languages,
            backend,
        ) = match stats {
            Some(s) => (
                s.files_indexed,
                s.chunks,
                s.vectors,
                s.sources,
                s.files,
                s.files_truncated,
                (!s.languages.is_empty()).then_some(s.languages),
                Some("sqlite-ro".to_owned()),
            ),
            None => (
                None,
                None,
                None,
                Vec::new(),
                Vec::new(),
                false,
                None,
                Some("sqlite-file-meta".to_owned()),
            ),
        };
        let (db_bytes, wal_bytes) = crate::rag_sqlite::sqlite_db_and_wal_bytes(path);
        RagContentsReport {
            available: true,
            index_path: path.file_name().map(|n| n.to_string_lossy().into_owned()),
            size_bytes: Some(size_bytes),
            db_bytes,
            wal_bytes,
            total_files,
            total_chunks,
            vectors,
            updated_at,
            sources,
            collections: Vec::new(),
            files,
            files_truncated,
            languages,
            backend,
            stats_stale,
        }
    }

    fn probe(&self, terms: &[String]) -> RagProbeReport {
        self.probe_with_docs(terms, true, None)
    }

    fn probe_symbols_only(&self, terms: &[String]) -> RagProbeReport {
        self.probe_with_docs(terms, false, None)
    }
}

/// Extract bounded ASCII alphanumeric / `_` / `-` terms (length >= 2) from a probe query.
pub fn extract_rag_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    for ch in query.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            if current.len() < 48 {
                current.push(ch);
            }
        } else if !current.is_empty() {
            if current.len() >= 2 && !terms.contains(&current) {
                terms.push(std::mem::take(&mut current));
                if terms.len() >= MAX_RAG_TERMS {
                    return terms;
                }
            } else {
                current.clear();
            }
        }
    }
    if current.len() >= 2 && !terms.contains(&current) && terms.len() < MAX_RAG_TERMS {
        terms.push(current);
    }
    terms
}
