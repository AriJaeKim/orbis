fn build_rollup(buckets: &[&Bucket]) -> Option<Rollup> {
    let mut total = Aggregate::default();
    let mut providers = BTreeMap::<&str, Aggregate>::new();
    let mut models = BTreeMap::<(&str, &str), Aggregate>::new();
    let mut days = BTreeMap::<String, Aggregate>::new();
    for bucket in buckets {
        total.add(bucket)?;
        let provider = bucket.provider.label();
        providers.entry(provider).or_default().add(bucket)?;
        models
            .entry((provider, model_label(&bucket.model)))
            .or_default()
            .add(bucket)?;
        if let Some(day) = bucket.day.as_deref().filter(|d| valid_day(d).is_some()) {
            days.entry(day.to_owned()).or_default().add(bucket)?;
        }
    }
    let cost_by_type = (!total.has_unpriced_bucket).then(|| total.cost_by_type_json());
    let priced_cost_by_type = total.has_priced_bucket.then(|| total.cost_by_type_json());
    let by_provider = providers
        .into_iter()
        .map(|(provider, aggregate)| {
            Some(json!({ "provider": provider, "totals": aggregate.finish()? }))
        })
        .collect::<Option<Vec<_>>>()?;
    let by_model = models
        .into_iter()
        .map(|((provider, model), aggregate)| {
            Some(json!({ "provider": provider, "model": model, "totals": aggregate.finish()? }))
        })
        .collect::<Option<Vec<_>>>()?;
    let daily = days
        .into_iter()
        .map(|(day, aggregate)| {
            let totals = aggregate.finish()?;
            Some(json!({
                "day": day,
                "processed_tokens": totals.processed_tokens,
                "cached_input_tokens": totals.tokens.cached_input_tokens,
                "uncached_input_tokens": totals.tokens.uncached_input_tokens,
                "cache_write_tokens": totals.tokens.cache_write_tokens,
                "output_tokens": totals.tokens.output_tokens,
                "reasoning_tokens": totals.tokens.reasoning_tokens,
                "cache_hit_pct": totals.cache_hit_pct,
                "cost_complete": totals.cost_complete,
                "unpriced_tokens": totals.unpriced_tokens,
                "unpriced_pct": totals.unpriced_pct,
                "total_cost_usd": totals.total_cost_usd,
                "cache_savings_usd": totals.cache_savings_usd,
                "priced_cost_usd": totals.priced_cost_usd,
                "priced_cache_savings_usd": totals.priced_cache_savings_usd,
                "net_cache_savings_usd": totals.net_cache_savings_usd,
                "records": totals.records,
            }))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Rollup {
        totals: total.finish()?,
        cost_by_type,
        priced_cost_by_type,
        by_provider,
        by_model,
        daily,
    })
}

fn rollup_value(r: &Rollup) -> Option<Value> {
    Some(json!({
        "totals": serde_json::to_value(&r.totals).ok()?,
        "cost_by_type": r.cost_by_type,
        "priced_cost_by_type": r.priced_cost_by_type,
        "by_provider": r.by_provider,
        "by_model": r.by_model,
        "daily": r.daily,
    }))
}

fn hour_of(bucket: &Bucket) -> Option<DateTime<Utc>> {
    bucket.hour_start.as_deref()?.parse().ok()
}

fn project(bytes: &[u8], rates: Option<&RateTable>) -> Option<Value> {
    let raw = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_SUMMARY_BYTES,
            max_depth: MAX_SUMMARY_DEPTH,
        },
    )
    .ok()?;
    let value = unwrap_summary_value(raw)?;
    // serde structs can also decode positional arrays. T3 carries named objects.
    for bucket in value.get("buckets")?.as_array()? {
        if !bucket.get("totals").is_some_and(Value::is_object)
            || bucket
                .get("categoryCostUsd")
                .is_some_and(|v| !v.is_null() && !v.is_object())
        {
            return None;
        }
    }
    let mut summary: UsageSummary = serde_json::from_value(value).ok()?;
    if !SUPPORTED_CONTRACT_VERSIONS.contains(&summary.contract_version)
        || summary.buckets.is_empty()
    {
        return None;
    }

    for bucket in &mut summary.buckets {
        bucket.fill_write_premium(rates);
        if let Some(rates) = rates {
            bucket.fill_missing_cost(rates);
        }
    }

    let all_refs: Vec<&Bucket> = summary.buckets.iter().collect();
    let all_rollup = build_rollup(&all_refs)?;
    let mut by_range = BTreeMap::new();
    by_range.insert("all", rollup_value(&all_rollup)?);
    let mut buckets_by_range = BTreeMap::new();
    buckets_by_range.insert("all", cost_ledger::histogram(&all_refs, false)?);

    let anchor = summary
        .buckets
        .iter()
        .filter_map(|b| b.day.as_deref().and_then(valid_day))
        .max();
    if let Some(anchor_day) = anchor {
        for (label, span_days) in [("3d", 2i64), ("7d", 6i64), ("30d", 29i64)] {
            let cutoff = anchor_day - Duration::days(span_days);
            let slice: Vec<&Bucket> = summary
                .buckets
                .iter()
                .filter(|b| {
                    b.day
                        .as_deref()
                        .and_then(valid_day)
                        .is_some_and(|d| d >= cutoff)
                })
                .collect();
            if !slice.is_empty() {
                let r = build_rollup(&slice)?;
                by_range.insert(label, rollup_value(&r)?);
                buckets_by_range.insert(label, cost_ledger::histogram(&slice, label == "3d")?);
            }
        }
    }

    // A rolling day needs hourly buckets; daily ones cannot say which hours.
    if summary.buckets.iter().all(|b| hour_of(b).is_some())
        && let Some(latest) = summary.buckets.iter().filter_map(hour_of).max()
    {
        let cutoff = latest - Duration::hours(23);
        let slice: Vec<&Bucket> = summary
            .buckets
            .iter()
            .filter(|b| hour_of(b).is_some_and(|at| at >= cutoff))
            .collect();
        let r = build_rollup(&slice)?;
        by_range.insert("24h", rollup_value(&r)?);
        buckets_by_range.insert("24h", cost_ledger::histogram(&slice, true)?);
    }

    let window = json!({
        "since_day": summary.since_day.as_deref().filter(|d| valid_day(d).is_some()),
        "until_day": summary.until_day.as_deref().filter(|d| valid_day(d).is_some()),
        "read_at": summary.read_at.as_deref().and_then(valid_timestamp),
    });

    serde_json::to_value(Payload {
        schema_version: SCHEMA_VERSION,
        available: true,
        window,
        totals: all_rollup.totals,
        cost_by_type: all_rollup.cost_by_type,
        priced_cost_by_type: all_rollup.priced_cost_by_type,
        by_provider: all_rollup.by_provider,
        by_model: all_rollup.by_model,
        daily: all_rollup.daily,
        by_range,
        buckets_by_range,
    })
    .ok()
}

pub(crate) type SummaryReader = Box<dyn Fn(&Path) -> io::Result<Vec<u8>> + Send + Sync>;

pub(crate) fn unavailable_value() -> Value {
    json!({ "schema_version": SCHEMA_VERSION, "available": false, "cache_hit_pct": null })
}

#[cfg(test)]
pub(crate) fn read_summary(path: Option<&Path>) -> Value {
    path.and_then(|path| storage::read(path, MAX_SUMMARY_BYTES).ok())
        .and_then(|bytes| project(&bytes, None))
        .unwrap_or_else(unavailable_value)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FileGeneration {
    Missing,
    Invalid,
    Present {
        len: u64,
        modified: Option<SystemTime>,
        #[cfg(unix)]
        dev: u64,
        #[cfg(unix)]
        ino: u64,
        #[cfg(unix)]
        ctime: i64,
        #[cfg(unix)]
        ctime_nsec: i64,
        #[cfg(windows)]
        attributes: u32,
        #[cfg(windows)]
        last_write_time: u64,
        #[cfg(windows)]
        creation_time: u64,
    },
}

fn probe_generation(path: &Path) -> FileGeneration {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return FileGeneration::Missing,
        Err(_) => return FileGeneration::Invalid,
    };
    if storage::is_reparse_or_symlink(&meta) || !meta.is_file() {
        return FileGeneration::Invalid;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileGeneration::Present {
            len: meta.len(),
            modified: meta.modified().ok(),
            dev: meta.dev(),
            ino: meta.ino(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        FileGeneration::Present {
            len: meta.len(),
            modified: meta.modified().ok(),
            attributes: meta.file_attributes(),
            last_write_time: meta.last_write_time(),
            creation_time: meta.creation_time(),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        FileGeneration::Present {
            len: meta.len(),
            modified: meta.modified().ok(),
        }
    }
}

struct WorkerState {
    refresh_requested: bool,
    in_flight: bool,
    shutdown: bool,
}

struct WorkerSync {
    state: Mutex<WorkerState>,
    cvar: Condvar,
}

struct AttributionSource {
    dir: PathBuf,
    snapshot: crate::ports::merged::CachedMergedPrs,
}

/// Coalescing background cache for `/v1/token-economics`.
///
/// Only the sanitized, projected `Arc<Value>` is published to HTTP readers;
/// raw summary bytes and deserialized structs never leave the background worker.
pub(crate) struct TokenEconomicsCache {
    published: Arc<RwLock<Arc<Value>>>,
    sync: Option<Arc<WorkerSync>>,
    worker: Option<JoinHandle<()>>,
    pr_dir: Arc<OnceLock<AttributionSource>>,
    /// Limits how often the heartbeat wakes the worker.
    gate: Mutex<heartbeat_gate::ProbeGate>,
}

impl TokenEconomicsCache {
    pub(crate) fn spawn(path: Option<PathBuf>, rate_path: Option<PathBuf>) -> Self {
        Self::spawn_with_reader(
            path,
            rate_path,
            Box::new(|p| storage::read(p, MAX_SUMMARY_BYTES)),
        )
    }

    pub(crate) fn spawn_with_reader(
        path: Option<PathBuf>,
        rate_path: Option<PathBuf>,
        reader: SummaryReader,
    ) -> Self {
        let published = Arc::new(RwLock::new(Arc::new(unavailable_value())));
        let pr_dir = Arc::new(OnceLock::new());
        let Some(path) = path else {
            return Self {
                published,
                sync: None,
                worker: None,
                pr_dir,
                gate: Mutex::default(),
            };
        };

        let gate = Mutex::new(heartbeat_gate::ProbeGate::new(
            std::iter::once(path.as_path()).chain(rate_path.as_deref()),
        ));
        let sync = Arc::new(WorkerSync {
            state: Mutex::new(WorkerState {
                refresh_requested: true,
                in_flight: false,
                shutdown: false,
            }),
            cvar: Condvar::new(),
        });
        let worker_published = Arc::clone(&published);
        let worker_sync = Arc::clone(&sync);
        let worker_pr_dir = Arc::clone(&pr_dir);
        let handle = thread::Builder::new()
            .name("fw-token-econ".into())
            .spawn(move || {
                run_worker(
                    path,
                    rate_path,
                    reader,
                    worker_published,
                    worker_sync,
                    worker_pr_dir,
                );
            })
            .ok();

        if handle.is_none() {
            return Self {
                published,
                sync: None,
                worker: None,
                pr_dir,
                gate,
            };
        }

        Self {
            published,
            sync: Some(sync),
            worker: handle,
            pr_dir,
            gate,
        }
    }

    /// Attach cost-per-merged-PR and Colab CU attribution from the daemon state
    /// directory. The first directory wins.
    pub(crate) fn set_pr_dir(&self, dir: &Path, snapshot: crate::ports::merged::CachedMergedPrs) {
        ledger_scan_cache::install(dir);
        if self
            .pr_dir
            .set(AttributionSource {
                dir: dir.to_path_buf(),
                snapshot,
            })
            .is_ok()
        {
            self.trigger_refresh();
        }
    }

    pub(crate) fn snapshot(&self) -> Arc<Value> {
        Arc::clone(
            &self
                .published
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// The heartbeat's refresh: at most once per cadence unless a watched input changed.
    /// Returns whether it asked the worker to probe.
    pub(crate) fn heartbeat_refresh(&self, now: std::time::Instant) -> bool {
        let noisy = self.pr_dir.get().map(|source| source.dir.as_path());
        let due = self
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .due(now, noisy);
        if due {
            self.trigger_refresh();
        }
        due
    }

    /// Asks the worker to probe now. On-demand requests use this and are never delayed.
    pub(crate) fn trigger_refresh(&self) {
        let Some(sync) = &self.sync else {
            return;
        };
        let mut state = sync
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.shutdown && !state.refresh_requested {
            state.refresh_requested = true;
            sync.cvar.notify_all();
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_for_idle(&self) {
        let Some(sync) = &self.sync else {
            return;
        };
        let mut state = sync
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !state.shutdown && (state.refresh_requested || state.in_flight) {
            state = sync
                .cvar
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

impl Drop for TokenEconomicsCache {
    fn drop(&mut self) {
        if let Some(sync) = &self.sync {
            let mut state = sync
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.shutdown = true;
            sync.cvar.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}
