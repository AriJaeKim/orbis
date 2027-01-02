#[derive(Default)]
struct DimCache {
    maps: [HashMap<String, i64>; 6],
    len: usize,
}

impl DimCache {
    fn get(&self, kind: DimKind, label: &str) -> Option<i64> {
        self.maps[(kind as usize) - 1].get(label).copied()
    }

    fn insert(&mut self, kind: DimKind, label: String, id: i64) {
        use std::collections::hash_map::Entry;
        let idx = (kind as usize) - 1;
        match self.maps[idx].entry(label) {
            Entry::Occupied(mut e) => {
                e.insert(id);
            }
            Entry::Vacant(e) => {
                if self.len >= MAX_DIM_CACHE_ENTRIES {
                    let key = e.into_key();
                    self.clear();
                    self.maps[idx].insert(key, id);
                } else {
                    e.insert(id);
                }
                self.len += 1;
            }
        }
    }

    fn merge(&mut self, staged: DimCache) {
        for (idx, map) in staged.maps.into_iter().enumerate() {
            for (label, id) in map {
                if !self.maps[idx].contains_key(&label) {
                    if self.len >= MAX_DIM_CACHE_ENTRIES {
                        self.clear();
                    }
                    self.len += 1;
                }
                self.maps[idx].insert(label, id);
            }
        }
    }

    fn clear(&mut self) {
        for map in &mut self.maps {
            map.clear();
        }
        self.len = 0;
    }
}

#[derive(Default)]
struct WriterState {
    conn: Option<Connection>,
    dims: DimCache,
}

struct Rollup5mDelta {
    sample_count: i64,
    error_count: i64,
    sum_ms: i64,
    max_ms: i64,
    tokens_in: i64,
    tokens_cached: i64,
    tokens_write: i64,
    tokens_out: i64,
    cost_micro_usd: i64,
    priced_complete: i64,
    sketch: QuantileSketch,
}

impl Default for Rollup5mDelta {
    fn default() -> Self {
        Self {
            sample_count: 0,
            error_count: 0,
            sum_ms: 0,
            max_ms: 0,
            tokens_in: 0,
            tokens_cached: 0,
            tokens_write: 0,
            tokens_out: 0,
            cost_micro_usd: 0,
            priced_complete: 1,
            sketch: QuantileSketch::with_scale(SketchScale::WideLatencyMs),
        }
    }
}

#[derive(Default)]
struct Rollup1hDelta {
    base: Rollup5mDelta,
    cache_save_micro_usd: i64,
}

impl Rollup5mDelta {
    fn observe(&mut self, f: &OpMetricFact, err: i64, dur: i64, prc: i64) {
        self.sample_count = self.sample_count.saturating_add(1);
        self.error_count = self.error_count.saturating_add(err);
        self.sum_ms = self.sum_ms.saturating_add(dur);
        self.max_ms = self.max_ms.max(dur);
        self.tokens_in = self.tokens_in.saturating_add(f.tokens_in);
        self.tokens_cached = self.tokens_cached.saturating_add(f.tokens_cached);
        self.tokens_write = self.tokens_write.saturating_add(f.tokens_write);
        self.tokens_out = self.tokens_out.saturating_add(f.tokens_out);
        self.cost_micro_usd = self.cost_micro_usd.saturating_add(f.cost_micro_usd);
        self.priced_complete = self.priced_complete.min(prc);
        self.sketch.observe(f.duration_ms);
    }
}

#[derive(Default)]
struct Rollup1dDelta {
    values: [i64; METRICS],
    flk: Option<QuantileSketch>,
    cyc: Option<QuantileSketch>,
    rev: Option<QuantileSketch>,
}

impl Rollup1dDelta {
    fn add_values(&mut self, v: &[i64; METRICS]) {
        for (dst, src) in self.values.iter_mut().zip(v.iter()) {
            *dst = dst.saturating_add(*src);
        }
    }

    fn merge_sketch(slot: &mut Option<QuantileSketch>, incoming: Option<QuantileSketch>) {
        if let Some(sk) = incoming {
            match slot {
                Some(dst) => {
                    let _ = dst.merge(&sk);
                }
                None => *slot = Some(sk),
            }
        }
    }
}

#[derive(Default)]
struct HostSampleDelta {
    samples: i64,
    sum_ram_bp: i64,
    sum_cpu_bp: i64,
    weight_bp: i64,
    heavy_jobs_cnt: i64,
    guard_breach_s: i64,
    peer_idle_s: i64,
    peer_idle_samples: i64,
}

type Op5mKey = (i64, i64, i64, i64, i64);
type Op1hKey = (i64, i64, i64, i64, i64, i64, i64);
type DailyKey = (i32, (i64, i64, i64, i64, i64));

#[derive(Default)]
struct BatchAccumulator {
    op_5m: BTreeMap<Op5mKey, Rollup5mDelta>,
    op_1h: BTreeMap<Op1hKey, Rollup1hDelta>,
    daily: BTreeMap<DailyKey, Rollup1dDelta>,
    hosts: BTreeMap<(i64, i64), HostSampleDelta>,
    wm_5m: Option<i64>,
    wm_1h: Option<i64>,
    wm_1d: Option<i64>,
}

impl BatchAccumulator {
    fn stage_op_metric(
        &mut self,
        tx: &Transaction<'_>,
        dims: &DimCache,
        staged: &mut DimCache,
        f: &OpMetricFact,
    ) -> Result<(), AnalyticsError> {
        if f.ts_ms < 0 {
            return Err(AnalyticsError::InvalidInput);
        }
        let ci_run = if let Some((pr, head)) = &f.ci_run {
            if f.op_kind != OpKind::CiJob || head.is_empty() || *pr == 0 {
                return Err(AnalyticsError::InvalidInput);
            }
            let pr = i64::try_from(*pr).map_err(|_| AnalyticsError::InvalidInput)?;
            Some((pr, head.as_str()))
        } else {
            None
        };
        let (prov, model, repo, task, node) = (
            intern_dim_cached(tx, dims, staged, DimKind::Provider, &f.provider)?,
            intern_dim_cached(tx, dims, staged, DimKind::Model, &f.model)?,
            intern_dim_cached(tx, dims, staged, DimKind::Repo, &f.repo)?,
            intern_dim_cached(tx, dims, staged, DimKind::TaskClass, &f.task_class)?,
            intern_dim_cached(tx, dims, staged, DimKind::Node, &f.node)?,
        );
        if let Some((pr, head)) = ci_run
            && tx
                .prepare_cached(
                    "INSERT INTO ci_observations VALUES (?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING",
                )?
                .execute(params![repo, pr, head, f.failed, f.ts_ms])?
                == 0
        {
            return Ok(());
        }
        let b5 = (f.ts_ms / BUCKET_5M_MS) * BUCKET_5M_MS;
        let b1h = (f.ts_ms / BUCKET_1H_MS) * BUCKET_1H_MS;
        let op = f.op_kind as i64;
        let err = i64::from(f.failed);
        let prc = i64::from(f.priced_complete);
        let dur = i64::try_from(f.duration_ms).unwrap_or(i64::MAX);
        self.op_5m
            .entry((b5, op, prov, model, node))
            .or_default()
            .observe(f, err, dur, prc);
        let h1 = self
            .op_1h
            .entry((b1h, op, prov, model, repo, task, node))
            .or_default();
        h1.base.observe(f, err, dur, prc);
        h1.cache_save_micro_usd = h1.cache_save_micro_usd.saturating_add(f.cache_save_micro_usd);
        self.wm_5m = Some(self.wm_5m.map_or(b5, |cur| cur.max(b5)));
        self.wm_1h = Some(self.wm_1h.map_or(b1h, |cur| cur.max(b1h)));
        Ok(())
    }

    fn stage_daily_usage(
        &mut self,
        tx: &Transaction<'_>,
        dims: &DimCache,
        staged: &mut DimCache,
        f: &DailyUsageFact,
    ) -> Result<(), AnalyticsError> {
        if yyyymmdd_to_naive_date(f.day_utc).is_none() {
            return Err(AnalyticsError::InvalidInput);
        }
        let d = intern_daily_dims_cached(
            tx,
            dims,
            staged,
            [&f.repo, &f.wave, &f.provider, &f.model, &f.task_class],
        )?;
        let mut v = [0i64; METRICS];
        v[2] = f.tokens_in;
        v[3] = f.tokens_cached;
        v[4] = f.tokens_write;
        v[5] = f.tokens_out;
        v[6] = f.tokens_reason;
        v[7] = f.cost_micro_usd;
        v[8] = f.cache_save_micro_usd;
        v[9] = f.unpriced_tokens;
        self.daily.entry((f.day_utc, d)).or_default().add_values(&v);
        let day_wm = i64::from(f.day_utc);
        self.wm_1d = Some(self.wm_1d.map_or(day_wm, |cur| cur.max(day_wm)));
        Ok(())
    }

    fn stage_review_outcome(
        &mut self,
        tx: &Transaction<'_>,
        dims: &DimCache,
        staged: &mut DimCache,
        f: &ReviewOutcomeFact,
    ) -> Result<(), AnalyticsError> {
        if f.review_id.is_empty() || f.ts_ms < 0 {
            return Err(AnalyticsError::InvalidInput);
        }
        let day = day_utc_from_ms(f.ts_ms);
        let d = intern_daily_dims_cached(
            tx,
            dims,
            staged,
            [&f.repo, &f.wave, &f.author_provider, &f.author_model, &f.task_class],
        )?;
        let rev_fam = intern_dim_cached(tx, dims, staged, DimKind::Provider, &f.reviewer_family)?;
        let eligible = f.round_num == 1
            && f.coverage_complete
            && !f.author_family.is_empty()
            && !f.reviewer_family.is_empty()
            && !f.author_family.eq_ignore_ascii_case(&f.reviewer_family);
        let ins = tx
            .prepare_cached(
                "INSERT OR IGNORE INTO review_outcomes VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            )?
            .execute(params![
                sanitize_dim_label(&f.review_id), day, d.0, d.3, rev_fam, d.4,
                i64::from(f.round_num), i64::from(f.coverage_complete), f.verdict as i64,
                i64::try_from(f.turnaround_min).unwrap_or(i64::MAX), f.ts_ms, eligible
            ])?;
        if ins > 0 && f.verdict != ReviewVerdict::Recorded {
            let mut v = [0i64; METRICS];
            v[10] = i64::from(eligible);
            v[11] = i64::from(v[10] == 1 && f.verdict == ReviewVerdict::Accept);
            v[12] = i64::from(f.verdict == ReviewVerdict::Revise);
            let mut rsk = QuantileSketch::with_scale(SketchScale::CycleMinutes);
            rsk.observe(f.turnaround_min);
            let entry = self.daily.entry((day, d)).or_default();
            entry.add_values(&v);
            Rollup1dDelta::merge_sketch(&mut entry.rev, Some(rsk));
            let day_wm = i64::from(day);
            self.wm_1d = Some(self.wm_1d.map_or(day_wm, |cur| cur.max(day_wm)));
        }
        Ok(())
    }

    fn stage_pr_outcome(
        &mut self,
        tx: &Transaction<'_>,
        dims: &DimCache,
        staged: &mut DimCache,
        f: &PrOutcomeFact,
    ) -> Result<(), AnalyticsError> {
        if f.pr_number == 0 || f.closed_ms < 0 || f.opened_ms.is_some_and(|ms| ms < 0) {
            return Err(AnalyticsError::InvalidInput);
        }
        let pr = i64::try_from(f.pr_number).map_err(|_| AnalyticsError::InvalidInput)?;
        let day = day_utc_from_ms(f.closed_ms);
        let d = intern_daily_dims_cached(
            tx,
            dims,
            staged,
            [&f.repo, &f.wave, &f.author_provider, &f.author_model, &f.task_class],
        )?;
        let rework = i64::from(f.rework_commits_72h.unwrap_or_default());
        let reruns = i64::from(f.ci_reruns_passed.unwrap_or_default());
        let delay = i64::try_from(f.ci_flake_delay_ms.unwrap_or_default()).unwrap_or(i64::MAX);
        let ins = tx
            .prepare_cached(
                "INSERT OR IGNORE INTO pr_outcomes VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25)",
            )?
            .execute(params![
                d.0, pr, day, d.1, d.2, d.3, d.4, f.outcome as i64, f.opened_ms.unwrap_or_default(), f.ready_ms,
                f.first_review_ms, f.closed_ms, i64::from(f.review_rounds), i64::from(f.first_pass_accept),
                rework, i64::from(f.ci_runs_total), reruns, delay, i64::from(f.repair_attempts),
                f.tokens_processed, f.cost_micro_usd, i64::from(f.cost_complete),
                f.rework_commits_72h.is_some(), f.ci_reruns_passed.is_some(), f.ci_flake_delay_ms.is_some()
            ])?;
        if ins > 0 {
            let mut v = [0i64; METRICS];
            v[0] = i64::from(f.outcome == PrOutcomeKind::Merged);
            v[1] = i64::from(f.outcome == PrOutcomeKind::ClosedUnmerged);
            v[2] = f.tokens_processed;
            v[7] = f.cost_micro_usd;
            v[9] = if f.cost_complete { 0 } else { f.tokens_processed.max(0) };
            v[13] = rework;
            v[14] = i64::from(f.ci_runs_total);
            v[15] = reruns;
            v[16] = delay;
            v[INCOMPLETE_COST] = i64::from(!f.cost_complete);
            v[MISSING_REWORK] = i64::from(f.rework_commits_72h.is_none()) * v[0];
            v[MISSING_FLAKES] = i64::from(f.ci_reruns_passed.is_none()) * v[14];
            v[MISSING_DELAY] = i64::from(f.ci_flake_delay_ms.is_none()) * v[14];
            let (mut flk, mut cyc, mut rev) = (
                QuantileSketch::with_scale(SketchScale::WideLatencyMs),
                QuantileSketch::with_scale(SketchScale::CycleMinutes),
                QuantileSketch::with_scale(SketchScale::CycleMinutes),
            );
            if f.outcome == PrOutcomeKind::Merged
                && let Some(opened) = f.opened_ms
                && f.closed_ms >= opened
            {
                cyc.observe(((f.closed_ms - opened) / 60_000) as u64);
            }
            if f.ci_reruns_passed.is_some_and(|n| n > 0)
                && let Some(delay) = f.ci_flake_delay_ms
            {
                flk.observe(delay);
            }
            if let (Some(r), Some(fr)) = (f.ready_ms, f.first_review_ms)
                && fr >= r
            {
                rev.observe(((fr - r) / 60_000) as u64);
            }
            let entry = self.daily.entry((day, d)).or_default();
            entry.add_values(&v);
            Rollup1dDelta::merge_sketch(&mut entry.flk, Some(flk));
            Rollup1dDelta::merge_sketch(&mut entry.cyc, Some(cyc));
            Rollup1dDelta::merge_sketch(&mut entry.rev, Some(rev));
            let day_wm = i64::from(day);
            self.wm_1d = Some(self.wm_1d.map_or(day_wm, |cur| cur.max(day_wm)));
        }
        Ok(())
    }

    fn stage_host_sample(
        &mut self,
        tx: &Transaction<'_>,
        dims: &DimCache,
        staged: &mut DimCache,
        f: &HostSampleFact,
    ) -> Result<(), AnalyticsError> {
        if f.ts_ms < 0 || !f.ram_pct.is_finite() || !f.cpu_pct.is_finite() {
            return Err(AnalyticsError::InvalidInput);
        }
        let node = intern_dim_cached(tx, dims, staged, DimKind::Node, &f.node)?;
        let hour_ms = (f.ts_ms / BUCKET_1H_MS) * BUCKET_1H_MS;
        let ram_bp = (f.ram_pct.clamp(0.0, 100.0) * 100.0).round() as i64;
        let cpu_bp = (f.cpu_pct.clamp(0.0, 100.0) * 100.0).round() as i64;
        let breach = if f.guard_breached { HOST_SAMPLE_INTERVAL_SECS } else { 0 };
        let idle = if f.guard_breached && f.peer_idle == Some(true) {
            HOST_SAMPLE_INTERVAL_SECS
        } else {
            0
        };
        let entry = self.hosts.entry((hour_ms, node)).or_default();
        entry.samples = entry.samples.saturating_add(1);
        entry.sum_ram_bp = entry.sum_ram_bp.saturating_add(ram_bp);
        entry.sum_cpu_bp = entry.sum_cpu_bp.saturating_add(cpu_bp);
        entry.weight_bp = f.weight_bp.max(1);
        entry.heavy_jobs_cnt = entry.heavy_jobs_cnt.saturating_add(f.heavy_jobs_cnt.max(0));
        entry.guard_breach_s = entry.guard_breach_s.saturating_add(breach);
        entry.peer_idle_s = entry.peer_idle_s.saturating_add(idle);
        entry.peer_idle_samples = entry.peer_idle_samples.saturating_add(i64::from(f.peer_idle.is_some()));
        self.wm_1h = Some(self.wm_1h.map_or(hour_ms, |cur| cur.max(hour_ms)));
        Ok(())
    }

    fn flush(self, tx: &Transaction<'_>) -> Result<(), AnalyticsError> {
        if !self.op_5m.is_empty() {
            let mut sel = tx.prepare_cached(
                "SELECT hist_blob FROM rollup_5m WHERE bucket_ms=?1 AND op_kind=?2 AND provider_id=?3 AND model_id=?4 AND node_id=?5",
            )?;
            let mut ins = tx.prepare_cached(
                "INSERT INTO rollup_5m VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)
                 ON CONFLICT(bucket_ms,op_kind,provider_id,model_id,node_id) DO UPDATE SET
                 sample_count=sample_count+excluded.sample_count, error_count=error_count+excluded.error_count,
                 sum_ms=sum_ms+excluded.sum_ms, max_ms=MAX(max_ms,excluded.max_ms),
                 tokens_in=tokens_in+excluded.tokens_in, tokens_cached=tokens_cached+excluded.tokens_cached,
                 tokens_write=tokens_write+excluded.tokens_write, tokens_out=tokens_out+excluded.tokens_out,
                 cost_micro_usd=cost_micro_usd+excluded.cost_micro_usd,
                 priced_complete=MIN(priced_complete,excluded.priced_complete), hist_blob=?16",
            )?;
            for ((b5, op, prov, model, node), d) in self.op_5m {
                let existing: Option<Vec<u8>> = sel
                    .query_row(params![b5, op, prov, model, node], |r| r.get(0))
                    .optional()?;
                let blob = merge_sketch_into_blob(existing.as_deref(), &d.sketch);
                ins.execute(params![
                    b5, op, prov, model, node, d.sample_count, d.error_count, d.sum_ms, d.max_ms,
                    d.tokens_in, d.tokens_cached, d.tokens_write, d.tokens_out, d.cost_micro_usd,
                    d.priced_complete, blob
                ])?;
            }
        }
        if !self.op_1h.is_empty() {
            let mut sel = tx.prepare_cached(
                "SELECT hist_blob FROM rollup_1h WHERE bucket_ms=?1 AND op_kind=?2 AND provider_id=?3 \
                 AND model_id=?4 AND repo_id=?5 AND task_class_id=?6 AND node_id=?7",
            )?;
            let mut ins = tx.prepare_cached(
                "INSERT INTO rollup_1h VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)
                 ON CONFLICT(bucket_ms,op_kind,provider_id,model_id,repo_id,task_class_id,node_id) DO UPDATE SET
                 sample_count=sample_count+excluded.sample_count, error_count=error_count+excluded.error_count,
                 sum_ms=sum_ms+excluded.sum_ms, max_ms=MAX(max_ms,excluded.max_ms),
                 tokens_in=tokens_in+excluded.tokens_in, tokens_cached=tokens_cached+excluded.tokens_cached,
                 tokens_write=tokens_write+excluded.tokens_write, tokens_out=tokens_out+excluded.tokens_out,
                 cost_micro_usd=cost_micro_usd+excluded.cost_micro_usd,
                 cache_save_micro_usd=cache_save_micro_usd+excluded.cache_save_micro_usd,
                 priced_complete=MIN(priced_complete,excluded.priced_complete), hist_blob=?19",
            )?;
            for ((b1h, op, prov, model, repo, task, node), h) in self.op_1h {
                let d = h.base;
                let existing: Option<Vec<u8>> = sel
                    .query_row(params![b1h, op, prov, model, repo, task, node], |r| r.get(0))
                    .optional()?;
                let blob = merge_sketch_into_blob(existing.as_deref(), &d.sketch);
                ins.execute(params![
                    b1h, op, prov, model, repo, task, node, d.sample_count, d.error_count, d.sum_ms,
                    d.max_ms, d.tokens_in, d.tokens_cached, d.tokens_write, d.tokens_out,
                    d.cost_micro_usd, h.cache_save_micro_usd, d.priced_complete, blob
                ])?;
            }
        }
        if !self.daily.is_empty() {
            let mut sel = tx.prepare_cached(
                "SELECT ci_flake_hist_blob,cycle_hist_blob,review_hist_blob FROM rollup_1d \
                 WHERE day_utc=?1 AND repo_id=?2 AND wave_id=?3 AND provider_id=?4 AND model_id=?5 AND task_class_id=?6",
            )?;
            let mut ins = tx.prepare_cached(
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
            )?;
            for ((day, d), delta) in self.daily {
                let cur: Option<(Vec<u8>, Vec<u8>, Vec<u8>)> = sel
                    .query_row(params![day, d.0, d.1, d.2, d.3, d.4], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .optional()?;
                let mf = merge_opt_sketch(cur.as_ref().map(|c| c.0.as_slice()), delta.flk.as_ref(), SketchScale::WideLatencyMs);
                let mc = merge_opt_sketch(cur.as_ref().map(|c| c.1.as_slice()), delta.cyc.as_ref(), SketchScale::CycleMinutes);
                let mr = merge_opt_sketch(cur.as_ref().map(|c| c.2.as_slice()), delta.rev.as_ref(), SketchScale::CycleMinutes);
                let v = delta.values;
                ins.execute(params![
                    day, d.0, d.1, d.2, d.3, d.4, v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7], v[8],
                    v[9], v[10], v[11], v[12], v[13], v[14], v[15], v[16], mf, mc, mr,
                    v[INCOMPLETE_COST], v[MISSING_REWORK], v[MISSING_FLAKES], v[MISSING_DELAY]
                ])?;
            }
        }
        if !self.hosts.is_empty() {
            let mut ins = tx.prepare_cached(
                "INSERT INTO host_balance_1h VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
                 ON CONFLICT(hour_ms,node_id) DO UPDATE SET
                 samples=samples+excluded.samples, sum_ram_bp=sum_ram_bp+excluded.sum_ram_bp,
                 sum_cpu_bp=sum_cpu_bp+excluded.sum_cpu_bp, weight_bp=excluded.weight_bp,
                 heavy_jobs_cnt=heavy_jobs_cnt+excluded.heavy_jobs_cnt,
                 guard_breach_s=guard_breach_s+excluded.guard_breach_s,
                 peer_idle_s=peer_idle_s+excluded.peer_idle_s,
                 peer_idle_samples=peer_idle_samples+excluded.peer_idle_samples",
            )?;
            for ((hour_ms, node), h) in self.hosts {
                ins.execute(params![
                    hour_ms, node, h.samples, h.sum_ram_bp, h.sum_cpu_bp, h.weight_bp,
                    h.heavy_jobs_cnt, h.guard_breach_s, h.peer_idle_s, h.peer_idle_samples
                ])?;
            }
        }
        if let Some(v) = self.wm_5m {
            advance_watermark(tx, "5m", v)?;
        }
        if let Some(v) = self.wm_1h {
            advance_watermark(tx, "1h", v)?;
        }
        if let Some(v) = self.wm_1d {
            advance_watermark(tx, "1d", v)?;
        }
        Ok(())
    }
}
