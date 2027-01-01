impl AnalyticsStore {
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

    fn apply_event_fail_open_on(&self, conn: &mut Option<Connection>, event: &AnalyticsEvent) {
        let _ = match event {
            AnalyticsEvent::OpMetric(f) => self.record_op_metric_on(conn, f),
            AnalyticsEvent::DailyUsage(f) => self.record_daily_usage_on(conn, f),
            AnalyticsEvent::ReviewOutcome(f) => self.record_review_outcome_on(conn, f),
            AnalyticsEvent::PrOutcome(f) => self.record_pr_outcome_on(conn, f),
            AnalyticsEvent::HostSample(f) => self.record_host_sample_on(conn, f),
        };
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
        if f.ts_ms < 0 {
            return Err(AnalyticsError::InvalidInput);
        }
        self.with_tx_on(conn, |tx| {
            let (prov, model, repo, task, node) = (
                intern_dim(tx, DimKind::Provider, &f.provider)?, intern_dim(tx, DimKind::Model, &f.model)?,
                intern_dim(tx, DimKind::Repo, &f.repo)?, intern_dim(tx, DimKind::TaskClass, &f.task_class)?,
                intern_dim(tx, DimKind::Node, &f.node)?,
            );
            if let Some((pr, head)) = &f.ci_run {
                if f.op_kind != OpKind::CiJob || head.is_empty() || *pr == 0 {
                    return Err(AnalyticsError::InvalidInput);
                }
                let pr = i64::try_from(*pr).map_err(|_| AnalyticsError::InvalidInput)?;
                if tx.execute(
                    "INSERT INTO ci_observations VALUES (?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING",
                    params![repo, pr, head, f.failed, f.ts_ms],
                )? == 0 { return Ok(()); }
            }
            let mut sk = QuantileSketch::with_scale(SketchScale::WideLatencyMs);
            sk.observe(f.duration_ms);
            let blob = sk.to_bytes();
            let (b5, b1h, op) = ((f.ts_ms / BUCKET_5M_MS) * BUCKET_5M_MS, (f.ts_ms / BUCKET_1H_MS) * BUCKET_1H_MS, f.op_kind as i64);
            let (err, prc, dur) = (i64::from(f.failed), i64::from(f.priced_complete), i64::try_from(f.duration_ms).unwrap_or(i64::MAX));
            let c5: Option<Vec<u8>> = tx.query_row(
                "SELECT hist_blob FROM rollup_5m WHERE bucket_ms=?1 AND op_kind=?2 AND provider_id=?3 AND model_id=?4 AND node_id=?5",
                params![b5, op, prov, model, node], |r| r.get(0),
            ).optional()?;
            tx.execute(
                "INSERT INTO rollup_5m VALUES (?1,?2,?3,?4,?5,1,?6,?7,?7,?8,?9,?10,?11,?12,?13,?14)
                 ON CONFLICT(bucket_ms,op_kind,provider_id,model_id,node_id) DO UPDATE SET
                 sample_count=sample_count+1, error_count=error_count+excluded.error_count, sum_ms=sum_ms+excluded.sum_ms,
                 max_ms=MAX(max_ms,excluded.max_ms), tokens_in=tokens_in+excluded.tokens_in, tokens_cached=tokens_cached+excluded.tokens_cached,
                 tokens_write=tokens_write+excluded.tokens_write, tokens_out=tokens_out+excluded.tokens_out,
                 cost_micro_usd=cost_micro_usd+excluded.cost_micro_usd, priced_complete=MIN(priced_complete,excluded.priced_complete), hist_blob=?14",
                params![b5, op, prov, model, node, err, dur, f.tokens_in, f.tokens_cached, f.tokens_write,
                        f.tokens_out, f.cost_micro_usd, prc, merge_or_new(c5.as_deref(), &blob)],
            )?;
            let c1h: Option<Vec<u8>> = tx.query_row(
                "SELECT hist_blob FROM rollup_1h WHERE bucket_ms=?1 AND op_kind=?2 AND provider_id=?3 \
                 AND model_id=?4 AND repo_id=?5 AND task_class_id=?6 AND node_id=?7",
                params![b1h, op, prov, model, repo, task, node], |r| r.get(0),
            ).optional()?;
            tx.execute(
                "INSERT INTO rollup_1h VALUES (?1,?2,?3,?4,?5,?6,?7,1,?8,?9,?9,?10,?11,?12,?13,?14,?15,?16,?17)
                 ON CONFLICT(bucket_ms,op_kind,provider_id,model_id,repo_id,task_class_id,node_id) DO UPDATE SET
                 sample_count=sample_count+1, error_count=error_count+excluded.error_count, sum_ms=sum_ms+excluded.sum_ms,
                 max_ms=MAX(max_ms,excluded.max_ms), tokens_in=tokens_in+excluded.tokens_in, tokens_cached=tokens_cached+excluded.tokens_cached,
                 tokens_write=tokens_write+excluded.tokens_write, tokens_out=tokens_out+excluded.tokens_out,
                 cost_micro_usd=cost_micro_usd+excluded.cost_micro_usd, cache_save_micro_usd=cache_save_micro_usd+excluded.cache_save_micro_usd,
                 priced_complete=MIN(priced_complete,excluded.priced_complete), hist_blob=?17",
                params![b1h, op, prov, model, repo, task, node, err, dur, f.tokens_in, f.tokens_cached,
                        f.tokens_write, f.tokens_out, f.cost_micro_usd, f.cache_save_micro_usd, prc,
                        merge_or_new(c1h.as_deref(), &blob)],
            )?;
            advance_watermark(tx, "5m", b5)?;
            advance_watermark(tx, "1h", b1h)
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
        if yyyymmdd_to_naive_date(f.day_utc).is_none() {
            return Err(AnalyticsError::InvalidInput);
        }
        self.with_tx_on(conn, |tx| {
            let d = intern_daily_dims(tx, &f.repo, &f.wave, &f.provider, &f.model, &f.task_class)?;
            let mut v = [0i64; METRICS];
            v[2] = f.tokens_in;
            v[3] = f.tokens_cached;
            v[4] = f.tokens_write;
            v[5] = f.tokens_out;
            v[6] = f.tokens_reason;
            v[7] = f.cost_micro_usd;
            v[8] = f.cache_save_micro_usd;
            v[9] = f.unpriced_tokens;
            upsert_rollup_1d(tx, f.day_utc, d, &v, None, None, None)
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
        if f.review_id.is_empty() || f.ts_ms < 0 {
            return Err(AnalyticsError::InvalidInput);
        }
        self.with_tx_on(conn, |tx| {
            let day = day_utc_from_ms(f.ts_ms);
            let d = intern_daily_dims(tx, &f.repo, &f.wave, &f.author_provider, &f.author_model, &f.task_class)?;
            let rev_fam = intern_dim(tx, DimKind::Provider, &f.reviewer_family)?;
            let eligible = f.round_num == 1 && f.coverage_complete
                && !f.author_family.is_empty() && !f.reviewer_family.is_empty()
                && !f.author_family.eq_ignore_ascii_case(&f.reviewer_family);
            let ins = tx.execute(
                "INSERT OR IGNORE INTO review_outcomes VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![sanitize_dim_label(&f.review_id), day, d.0, d.3, rev_fam, d.4,
                        i64::from(f.round_num), i64::from(f.coverage_complete), f.verdict as i64,
                        i64::try_from(f.turnaround_min).unwrap_or(i64::MAX), f.ts_ms, eligible],
            )?;
            if ins > 0 && f.verdict != ReviewVerdict::Recorded {
                let mut v = [0i64; METRICS];
                v[10] = i64::from(eligible);
                v[11] = i64::from(v[10] == 1 && f.verdict == ReviewVerdict::Accept);
                v[12] = i64::from(f.verdict == ReviewVerdict::Revise);
                let mut rsk = QuantileSketch::with_scale(SketchScale::CycleMinutes);
                rsk.observe(f.turnaround_min);
                upsert_rollup_1d(tx, day, d, &v, None, None, Some(&rsk.to_bytes()))?;
            }
            Ok(())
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
        if f.pr_number == 0 || f.closed_ms < 0 || f.opened_ms.is_some_and(|ms| ms < 0) {
            return Err(AnalyticsError::InvalidInput);
        }
        let pr = i64::try_from(f.pr_number).map_err(|_| AnalyticsError::InvalidInput)?;
        self.with_tx_on(conn, |tx| {
            let day = day_utc_from_ms(f.closed_ms);
            let d = intern_daily_dims(tx, &f.repo, &f.wave, &f.author_provider, &f.author_model, &f.task_class)?;
            let rework = i64::from(f.rework_commits_72h.unwrap_or_default());
            let reruns = i64::from(f.ci_reruns_passed.unwrap_or_default());
            let delay = i64::try_from(f.ci_flake_delay_ms.unwrap_or_default()).unwrap_or(i64::MAX);
            let ins = tx.execute(
                "INSERT OR IGNORE INTO pr_outcomes VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25)",
                params![d.0, pr, day, d.1, d.2, d.3, d.4, f.outcome as i64, f.opened_ms.unwrap_or_default(), f.ready_ms,
                        f.first_review_ms, f.closed_ms, i64::from(f.review_rounds), i64::from(f.first_pass_accept),
                        rework, i64::from(f.ci_runs_total), reruns, delay, i64::from(f.repair_attempts),
                        f.tokens_processed, f.cost_micro_usd, i64::from(f.cost_complete),
                        f.rework_commits_72h.is_some(), f.ci_reruns_passed.is_some(), f.ci_flake_delay_ms.is_some()],
            )?;
            if ins > 0 {
                let mut v = [0i64; METRICS];
                v[0] = i64::from(f.outcome == PrOutcomeKind::Merged);
                v[1] = i64::from(f.outcome == PrOutcomeKind::ClosedUnmerged);
                v[2] = f.tokens_processed; v[7] = f.cost_micro_usd;
                v[9] = if f.cost_complete { 0 } else { f.tokens_processed.max(0) };
                v[13] = rework; v[14] = i64::from(f.ci_runs_total);
                v[15] = reruns; v[16] = delay;
                v[INCOMPLETE_COST] = i64::from(!f.cost_complete);
                v[MISSING_REWORK] = i64::from(f.rework_commits_72h.is_none()) * v[0];
                v[MISSING_FLAKES] = i64::from(f.ci_reruns_passed.is_none()) * v[14];
                v[MISSING_DELAY] = i64::from(f.ci_flake_delay_ms.is_none()) * v[14];
                let (mut flk, mut cyc, mut rev) = (
                    QuantileSketch::with_scale(SketchScale::WideLatencyMs),
                    QuantileSketch::with_scale(SketchScale::CycleMinutes),
                    QuantileSketch::with_scale(SketchScale::CycleMinutes),
                );
                if f.outcome == PrOutcomeKind::Merged && let Some(opened) = f.opened_ms
                    && f.closed_ms >= opened
                {
                    cyc.observe(((f.closed_ms - opened) / 60_000) as u64);
                }
                if f.ci_reruns_passed.is_some_and(|n| n > 0) && let Some(delay) = f.ci_flake_delay_ms {
                    flk.observe(delay);
                }
                if let (Some(r), Some(fr)) = (f.ready_ms, f.first_review_ms) && fr >= r { rev.observe(((fr - r) / 60_000) as u64); }
                upsert_rollup_1d(tx, day, d, &v, Some(&flk.to_bytes()), Some(&cyc.to_bytes()), Some(&rev.to_bytes()))?;
            }
            Ok(())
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
        if f.ts_ms < 0 || !f.ram_pct.is_finite() || !f.cpu_pct.is_finite() {
            return Err(AnalyticsError::InvalidInput);
        }
        self.with_tx_on(conn, |tx| {
            let node = intern_dim(tx, DimKind::Node, &f.node)?;
            let hour_ms = (f.ts_ms / BUCKET_1H_MS) * BUCKET_1H_MS;
            let (ram_bp, cpu_bp) = ((f.ram_pct.clamp(0.0, 100.0) * 100.0).round() as i64, (f.cpu_pct.clamp(0.0, 100.0) * 100.0).round() as i64);
            let breach = if f.guard_breached { HOST_SAMPLE_INTERVAL_SECS } else { 0 };
            let idle = if f.guard_breached && f.peer_idle == Some(true) { HOST_SAMPLE_INTERVAL_SECS } else { 0 };
            tx.execute(
                "INSERT INTO host_balance_1h VALUES (?1,?2,1,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(hour_ms,node_id) DO UPDATE SET
                 samples=samples+1, sum_ram_bp=sum_ram_bp+excluded.sum_ram_bp, sum_cpu_bp=sum_cpu_bp+excluded.sum_cpu_bp,
                 weight_bp=excluded.weight_bp, heavy_jobs_cnt=heavy_jobs_cnt+excluded.heavy_jobs_cnt,
                 guard_breach_s=guard_breach_s+excluded.guard_breach_s, peer_idle_s=peer_idle_s+excluded.peer_idle_s,
                 peer_idle_samples=peer_idle_samples+excluded.peer_idle_samples",
                params![hour_ms, node, ram_bp, cpu_bp, f.weight_bp.max(1), f.heavy_jobs_cnt.max(0), breach, idle, f.peer_idle.is_some()],
            )?;
            advance_watermark(tx, "1h", hour_ms)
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

fn upsert_rollup_1d(
    tx: &Transaction<'_>,
    day: i32,
    d: (i64, i64, i64, i64, i64),
    v: &[i64; METRICS],
    flk: Option<&[u8]>,
    cyc: Option<&[u8]>,
    rev: Option<&[u8]>,
) -> Result<(), AnalyticsError> {
    let cur: Option<(Vec<u8>, Vec<u8>, Vec<u8>)> = tx.query_row(
        "SELECT ci_flake_hist_blob,cycle_hist_blob,review_hist_blob FROM rollup_1d \
         WHERE day_utc=?1 AND repo_id=?2 AND wave_id=?3 AND provider_id=?4 AND model_id=?5 AND task_class_id=?6",
        params![day, d.0, d.1, d.2, d.3, d.4], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).optional()?;
    let mf = merge_opt(
        cur.as_ref().map(|c| c.0.as_slice()),
        flk,
        SketchScale::WideLatencyMs,
    );
    let mc = merge_opt(
        cur.as_ref().map(|c| c.1.as_slice()),
        cyc,
        SketchScale::CycleMinutes,
    );
    let mr = merge_opt(
        cur.as_ref().map(|c| c.2.as_slice()),
        rev,
        SketchScale::CycleMinutes,
    );
    tx.execute(
        "INSERT INTO rollup_1d VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30)
         ON CONFLICT(day_utc,repo_id,wave_id,provider_id,model_id,task_class_id) DO UPDATE SET
         pr_merged=pr_merged+excluded.pr_merged, pr_abandoned=pr_abandoned+excluded.pr_abandoned,
         tokens_in=tokens_in+excluded.tokens_in, tokens_cached=tokens_cached+excluded.tokens_cached,
         tokens_write=tokens_write+excluded.tokens_write, tokens_out=tokens_out+excluded.tokens_out,
         tokens_reason=tokens_reason+excluded.tokens_reason, cost_micro_usd=cost_micro_usd+excluded.cost_micro_usd,
         cache_save_micro_usd=cache_save_micro_usd+excluded.cache_save_micro_usd, unpriced_tokens=unpriced_tokens+excluded.unpriced_tokens,
         reviews_total=reviews_total+excluded.reviews_total, reviews_first_accept=reviews_first_accept+excluded.reviews_first_accept,
         reviews_revise=reviews_revise+excluded.reviews_revise, rework_commits_72h=rework_commits_72h+excluded.rework_commits_72h,
         ci_runs_total=ci_runs_total+excluded.ci_runs_total, ci_rerun_pass_same_sha=ci_rerun_pass_same_sha+excluded.ci_rerun_pass_same_sha,
         ci_flake_delay_ms=ci_flake_delay_ms+excluded.ci_flake_delay_ms, ci_flake_hist_blob=?24, cycle_hist_blob=?25, review_hist_blob=?26,
         incomplete_cost=incomplete_cost+excluded.incomplete_cost, missing_rework=missing_rework+excluded.missing_rework,
         missing_flakes=missing_flakes+excluded.missing_flakes, missing_delay=missing_delay+excluded.missing_delay",
        params![day, d.0, d.1, d.2, d.3, d.4, v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7], v[8],
                v[9], v[10], v[11], v[12], v[13], v[14], v[15], v[16], mf, mc, mr,
                v[INCOMPLETE_COST], v[MISSING_REWORK], v[MISSING_FLAKES], v[MISSING_DELAY]],
    )?;
    advance_watermark(tx, "1d", i64::from(day))
}

fn intern_dim(tx: &Transaction<'_>, kind: DimKind, raw: &str) -> Result<i64, AnalyticsError> {
    let (label, k) = (sanitize_dim_label(raw), kind as i64);
    if let Some(id) = tx
        .query_row(
            "SELECT id FROM dim_dict WHERE kind=?1 AND label=?2",
            params![k, &label],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    {
        return Ok(id);
    }
    let next: i64 = tx.query_row(
        "SELECT COALESCE(MAX(id),0)+1 FROM dim_dict WHERE kind=?1",
        [k],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO dim_dict VALUES (?1,?2,?3)",
        params![k, next, label],
    )?;
    Ok(next)
}

fn intern_daily_dims(
    tx: &Transaction<'_>,
    repo: &str,
    wave: &str,
    prov: &str,
    model: &str,
    task: &str,
) -> Result<(i64, i64, i64, i64, i64), AnalyticsError> {
    Ok((
        intern_dim(tx, DimKind::Repo, repo)?,
        intern_dim(tx, DimKind::Wave, wave)?,
        intern_dim(tx, DimKind::Provider, prov)?,
        intern_dim(tx, DimKind::Model, model)?,
        intern_dim(tx, DimKind::TaskClass, task)?,
    ))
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
    tx.execute(
        "INSERT INTO rollup_watermark VALUES (?1,?2) \
         ON CONFLICT(tier) DO UPDATE SET last_bucket_ms=MAX(last_bucket_ms,excluded.last_bucket_ms)",
        params![tier, val.max(0)],
    )?;
    Ok(())
}

fn merge_or_new(existing: Option<&[u8]>, incoming: &[u8]) -> Vec<u8> {
    existing
        .and_then(|p| QuantileSketch::merge_blobs(p, incoming).ok())
        .unwrap_or_else(|| incoming.to_vec())
}
fn merge_opt(existing: Option<&[u8]>, incoming: Option<&[u8]>, scale: SketchScale) -> Vec<u8> {
    match (existing, incoming) {
        (Some(p), Some(n)) => merge_or_new(Some(p), n),
        (Some(p), None) => p.to_vec(),
        (None, Some(n)) => n.to_vec(),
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
