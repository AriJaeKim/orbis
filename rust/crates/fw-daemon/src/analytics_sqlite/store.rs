impl AnalyticsStore {
    fn with_tx_state<T>(
        &self,
        writer: &mut WriterState,
        f: impl FnOnce(&Transaction<'_>, &DimCache, &mut DimCache) -> Result<T, AnalyticsError>,
    ) -> Result<T, AnalyticsError> {
        if writer.conn.is_none() {
            writer.dims.clear();
            writer.conn = Some(self.open_rw()?);
        }
        let conn = writer.conn.as_mut().expect("rw connection initialized");
        let mut staged = DimCache::default();
        let res = (|| {
            let tx = sqlite_pool::write_transaction(conn, SCHEMA_VERSION)?;
            let out = f(&tx, &writer.dims, &mut staged)?;
            tx.commit()?;
            Ok(out)
        })();
        match res {
            Ok(out) => {
                writer.dims.merge(staged);
                Ok(out)
            }
            Err(err) => {
                writer.conn = None;
                writer.dims.clear();
                Err(err)
            }
        }
    }

    fn with_tx_on<T>(
        &self,
        slot: &mut Option<Connection>,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, AnalyticsError>,
    ) -> Result<T, AnalyticsError> {
        if slot.is_none() {
            *slot = Some(self.open_rw()?);
        }
        let conn = slot.as_mut().expect("rw connection initialized");
        let res = (|| {
            let tx = sqlite_pool::write_transaction(conn, SCHEMA_VERSION)?;
            let out = f(&tx)?;
            tx.commit()?;
            Ok(out)
        })();
        if res.is_err() {
            *slot = None;
        }
        res
    }

    fn with_tx<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, AnalyticsError>,
    ) -> Result<T, AnalyticsError> {
        let mut conn = None;
        self.with_tx_on(&mut conn, f)
    }

    fn apply_batch_fail_open_on(&self, writer: &mut WriterState, events: &[Box<AnalyticsEvent>]) {
        if events.is_empty() {
            return;
        }
        let _ = self.apply_batch_on(writer, events);
    }

    fn apply_batch_on(
        &self,
        writer: &mut WriterState,
        events: &[Box<AnalyticsEvent>],
    ) -> Result<(), AnalyticsError> {
        if events.is_empty() {
            return Ok(());
        }
        self.with_tx_state(writer, |tx, dims, staged| {
            let mut batch = BatchAccumulator::default();
            for event in events {
                let staged_res = match event.as_ref() {
                    AnalyticsEvent::OpMetric(f) => batch.stage_op_metric(tx, dims, staged, f),
                    AnalyticsEvent::DailyUsage(f) => batch.stage_daily_usage(tx, dims, staged, f),
                    AnalyticsEvent::ReviewOutcome(f) => batch.stage_review_outcome(tx, dims, staged, f),
                    AnalyticsEvent::PrOutcome(f) => batch.stage_pr_outcome(tx, dims, staged, f),
                    AnalyticsEvent::HostSample(f) => batch.stage_host_sample(tx, dims, staged, f),
                };
                match staged_res {
                    Ok(()) | Err(AnalyticsError::InvalidInput) => {}
                    Err(err) => return Err(err),
                }
            }
            batch.flush(tx)
        })
    }

    pub fn quick_check(&self) -> Result<bool, AnalyticsError> {
        Ok(self
            .with_ro(|c| {
                Ok(
                    c.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))?
                        .eq_ignore_ascii_case("ok"),
                )
            })?
            .unwrap_or(true))
    }

    pub fn record_op_metric(&self, f: &OpMetricFact) -> Result<(), AnalyticsError> {
        let mut conn = None;
        self.record_op_metric_on(&mut conn, f)
    }

    fn record_op_metric_on(
        &self,
        conn: &mut Option<Connection>,
        f: &OpMetricFact,
    ) -> Result<(), AnalyticsError> {
        self.with_tx_on(conn, |tx| {
            let (dims, mut staged) = (DimCache::default(), DimCache::default());
            let mut batch = BatchAccumulator::default();
            batch.stage_op_metric(tx, &dims, &mut staged, f)?;
            batch.flush(tx)
        })
    }

    pub fn record_daily_usage(&self, f: &DailyUsageFact) -> Result<(), AnalyticsError> {
        let mut conn = None;
        self.record_daily_usage_on(&mut conn, f)
    }

    fn record_daily_usage_on(
        &self,
        conn: &mut Option<Connection>,
        f: &DailyUsageFact,
    ) -> Result<(), AnalyticsError> {
        self.with_tx_on(conn, |tx| {
            let (dims, mut staged) = (DimCache::default(), DimCache::default());
            let mut batch = BatchAccumulator::default();
            batch.stage_daily_usage(tx, &dims, &mut staged, f)?;
            batch.flush(tx)
        })
    }

    pub fn record_review_outcome(&self, f: &ReviewOutcomeFact) -> Result<(), AnalyticsError> {
        let mut conn = None;
        self.record_review_outcome_on(&mut conn, f)
    }

    fn record_review_outcome_on(
        &self,
        conn: &mut Option<Connection>,
        f: &ReviewOutcomeFact,
    ) -> Result<(), AnalyticsError> {
        self.with_tx_on(conn, |tx| {
            let (dims, mut staged) = (DimCache::default(), DimCache::default());
            let mut batch = BatchAccumulator::default();
            batch.stage_review_outcome(tx, &dims, &mut staged, f)?;
            batch.flush(tx)
        })
    }

    pub fn record_pr_outcome(&self, f: &PrOutcomeFact) -> Result<(), AnalyticsError> {
        let mut conn = None;
        self.record_pr_outcome_on(&mut conn, f)
    }

    fn record_pr_outcome_on(
        &self,
        conn: &mut Option<Connection>,
        f: &PrOutcomeFact,
    ) -> Result<(), AnalyticsError> {
        self.with_tx_on(conn, |tx| {
            let (dims, mut staged) = (DimCache::default(), DimCache::default());
            let mut batch = BatchAccumulator::default();
            batch.stage_pr_outcome(tx, &dims, &mut staged, f)?;
            batch.flush(tx)
        })
    }

    pub fn record_host_sample(&self, f: &HostSampleFact) -> Result<(), AnalyticsError> {
        let mut conn = None;
        self.record_host_sample_on(&mut conn, f)
    }

    fn record_host_sample_on(
        &self,
        conn: &mut Option<Connection>,
        f: &HostSampleFact,
    ) -> Result<(), AnalyticsError> {
        self.with_tx_on(conn, |tx| {
            let (dims, mut staged) = (DimCache::default(), DimCache::default());
            let mut batch = BatchAccumulator::default();
            batch.stage_host_sample(tx, &dims, &mut staged, f)?;
            batch.flush(tx)
        })
    }

    pub fn prune_expired(&self, now_ms: i64) -> Result<PruneStats, AnalyticsError> {
        let now_ms = now_ms.max(0);
        let (c5, c1h, now_day) = (
            now_ms.saturating_sub(RETENTION_5M_MS),
            now_ms.saturating_sub(RETENTION_1H_MS),
            day_utc_from_ms(now_ms),
        );
        let (cf, c1d) = (
            shift_day(now_day, -RETENTION_FACTS_DAYS).unwrap_or(0),
            shift_day(now_day, -RETENTION_1D_DAYS).unwrap_or(0),
        );
        self.with_tx(|tx| {
            tx.execute("DELETE FROM ci_observations WHERE ts_ms < ?1", [c1h])?;
            Ok(PruneStats {
                deleted_5m: tx.execute("DELETE FROM rollup_5m WHERE bucket_ms < ?1", [c5])?,
                deleted_1h: tx.execute("DELETE FROM rollup_1h WHERE bucket_ms < ?1", [c1h])?,
                deleted_host_1h: tx
                    .execute("DELETE FROM host_balance_1h WHERE hour_ms < ?1", [c1h])?,
                deleted_pr_outcomes: tx
                    .execute("DELETE FROM pr_outcomes WHERE day_utc < ?1", [cf])?,
                deleted_review_outcomes: tx
                    .execute("DELETE FROM review_outcomes WHERE day_utc < ?1", [cf])?,
                deleted_1d: tx.execute("DELETE FROM rollup_1d WHERE day_utc < ?1", [c1d])?,
            })
        })
    }

    pub fn explain_scorecard_plans(
        &self,
        query: &ScorecardQuery,
    ) -> Result<Vec<String>, AnalyticsError> {
        let (s_ms, e_ms) = day_range_to_utc_ms(query.start_day, query.end_day)
            .ok_or(AnalyticsError::InvalidInput)?;
        Ok(self.with_ro(|conn| {
            let mut plans = Vec::new();
            for (sql, p0, p1) in [
                ("EXPLAIN QUERY PLAN SELECT repo_id,pr_merged FROM rollup_1d WHERE day_utc BETWEEN ?1 AND ?2", i64::from(query.start_day), i64::from(query.end_day)),
                ("EXPLAIN QUERY PLAN SELECT node_id,samples FROM host_balance_1h WHERE hour_ms BETWEEN ?1 AND ?2", s_ms, e_ms),
                ("EXPLAIN QUERY PLAN SELECT id,label FROM dim_dict WHERE kind=?1 AND id>=?2", DimKind::Model as i64, 0),
            ] {
                let mut stmt = conn.prepare(sql)?;
                let mut rows = stmt.query(params![p0, p1])?;
                while let Some(r) = rows.next()? { plans.push(r.get::<_, String>(3)?); }
            }
            Ok(plans)
        })?.unwrap_or_default())
    }
}

fn intern_dim_cached(
    tx: &Transaction<'_>,
    dims: &DimCache,
    staged: &mut DimCache,
    kind: DimKind,
    raw: &str,
) -> Result<i64, AnalyticsError> {
    let (label, k) = (sanitize_dim_label(raw), kind as i64);
    if let Some(id) = dims.get(kind, &label).or_else(|| staged.get(kind, &label)) {
        return Ok(id);
    }
    if let Some(id) = tx
        .prepare_cached("SELECT id FROM dim_dict WHERE kind=?1 AND label=?2")?
        .query_row(params![k, &label], |r| r.get::<_, i64>(0))
        .optional()?
    {
        staged.insert(kind, label, id);
        return Ok(id);
    }
    let next: i64 = tx
        .prepare_cached("SELECT COALESCE(MAX(id),0)+1 FROM dim_dict WHERE kind=?1")?
        .query_row([k], |r| r.get(0))?;
    tx.prepare_cached("INSERT INTO dim_dict VALUES (?1,?2,?3)")?
        .execute(params![k, next, &label])?;
    staged.insert(kind, label, next);
    Ok(next)
}

#[cfg(test)]
fn intern_dim(tx: &Transaction<'_>, kind: DimKind, raw: &str) -> Result<i64, AnalyticsError> {
    let (dims, mut staged) = (DimCache::default(), DimCache::default());
    intern_dim_cached(tx, &dims, &mut staged, kind, raw)
}

fn intern_daily_dims_cached(
    tx: &Transaction<'_>,
    dims: &DimCache,
    staged: &mut DimCache,
    [repo, wave, prov, model, task]: [&str; 5],
) -> Result<(i64, i64, i64, i64, i64), AnalyticsError> {
    Ok((
        intern_dim_cached(tx, dims, staged, DimKind::Repo, repo)?,
        intern_dim_cached(tx, dims, staged, DimKind::Wave, wave)?,
        intern_dim_cached(tx, dims, staged, DimKind::Provider, prov)?,
        intern_dim_cached(tx, dims, staged, DimKind::Model, model)?,
        intern_dim_cached(tx, dims, staged, DimKind::TaskClass, task)?,
    ))
}

#[cfg(test)]
fn intern_daily_dims(
    tx: &Transaction<'_>,
    repo: &str,
    wave: &str,
    prov: &str,
    model: &str,
    task: &str,
) -> Result<(i64, i64, i64, i64, i64), AnalyticsError> {
    let (dims, mut staged) = (DimCache::default(), DimCache::default());
    intern_daily_dims_cached(tx, &dims, &mut staged, [repo, wave, prov, model, task])
}

pub(crate) fn load_dim_kind(
    conn: &Connection,
    kind: DimKind,
) -> Result<HashMap<i64, String>, AnalyticsError> {
    let mut stmt = conn.prepare_cached("SELECT id,label FROM dim_dict WHERE kind=?1")?;
    let mut rows = stmt.query([kind as i64])?;
    let mut map = HashMap::new();
    while let Some(r) = rows.next()? {
        if let (Ok(id), Ok(lbl)) = (r.get::<_, i64>(0), r.get::<_, String>(1)) {
            map.insert(id, lbl);
        }
    }
    Ok(map)
}

fn advance_watermark(tx: &Transaction<'_>, tier: &str, val: i64) -> Result<(), AnalyticsError> {
    tx.prepare_cached(
        "INSERT INTO rollup_watermark VALUES (?1,?2) \
         ON CONFLICT(tier) DO UPDATE SET last_bucket_ms=MAX(last_bucket_ms,excluded.last_bucket_ms)",
    )?
    .execute(params![tier, val.max(0)])?;
    Ok(())
}

fn merge_sketch_into_blob(existing: Option<&[u8]>, incoming: &QuantileSketch) -> Vec<u8> {
    if let Some(bytes) = existing
        && let Ok(mut dst) = QuantileSketch::from_bytes(bytes)
        && dst.merge(incoming).is_ok()
    {
        return dst.to_bytes();
    }
    incoming.to_bytes()
}

fn merge_opt_sketch(
    existing: Option<&[u8]>,
    incoming: Option<&QuantileSketch>,
    scale: SketchScale,
) -> Vec<u8> {
    match (existing, incoming) {
        (Some(p), Some(n)) => merge_sketch_into_blob(Some(p), n),
        (Some(p), None) => p.to_vec(),
        (None, Some(n)) => n.to_bytes(),
        (None, None) => QuantileSketch::with_scale(scale).to_bytes(),
    }
}

pub(crate) fn merge_blob_into(dst: &mut QuantileSketch, blob: Option<Vec<u8>>) {
    if let Some(b) = blob
        && let Ok(sk) = QuantileSketch::from_bytes(&b)
    {
        let _ = dst.merge(&sk);
    }
}
