fn run_worker(
    path: PathBuf,
    rate_path: Option<PathBuf>,
    reader: SummaryReader,
    published: Arc<RwLock<Arc<Value>>>,
    sync: Arc<WorkerSync>,
    pr_dir: Arc<OnceLock<AttributionSource>>,
) {
    let mut last_attribution = None;
    let mut projected = unavailable_value();
    let mut last_generation = None;
    let mut last_rate_generation = None;
    let mut rates = None;
    loop {
        {
            let mut state = sync
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while !state.shutdown && !state.refresh_requested {
                state = sync
                    .cvar
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if state.shutdown {
                break;
            }
            state.refresh_requested = false;
            state.in_flight = true;
        }

        let rate_generation = rate_path.as_deref().map(probe_generation);
        let rates_changed = rate_generation != last_rate_generation;
        if rates_changed {
            rates = rate_path
                .as_deref()
                .filter(|_| matches!(rate_generation, Some(FileGeneration::Present { .. })))
                .and_then(|path| storage::read(path, MAX_RATE_BYTES).ok())
                .and_then(|bytes| {
                    parse_strict(
                        &bytes,
                        Limits {
                            max_bytes: MAX_RATE_BYTES,
                            max_depth: MAX_SUMMARY_DEPTH,
                        },
                    )
                    .ok()
                })
                .map(|document| {
                    let table_doc = document
                        .get("document")
                        .filter(|v| v.is_object())
                        .unwrap_or(&document);
                    RateTable::parse(table_doc)
                });
            last_rate_generation = rate_generation;
        }

        let generation = probe_generation(&path);
        let summary_changed = rates_changed || last_generation.as_ref() != Some(&generation);
        if summary_changed {
            projected = match &generation {
                FileGeneration::Present { .. } => reader(&path)
                    .ok()
                    .and_then(|bytes| project(&bytes, rates.as_ref()))
                    .unwrap_or_else(unavailable_value),
                FileGeneration::Missing | FileGeneration::Invalid => unavailable_value(),
            };
            last_generation = Some(generation);
        }

        let source = pr_dir.get();
        let attribution = source.map(|source| cost_ledger::Attribution::probe(&source.dir));
        if summary_changed || attribution != last_attribution {
            let mut value = projected.clone();
            if let (Some(attribution), Some(source)) = (&attribution, source) {
                attribution.attach(&mut value, source.snapshot);
            }
            *published
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(value);
            last_attribution = attribution;
        }

        let mut state = sync
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.in_flight = false;
        sync.cvar.notify_all();
    }
}
