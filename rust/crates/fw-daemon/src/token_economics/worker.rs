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

        let source = pr_dir.get();
        let dir = source.map(|s| s.dir.as_path());
        let rate_generation = rate_path.as_deref().map(|path| {
            let database = dir.map(|dir| {
                let db = dir.join(rates::DATABASE);
                [probe_generation(&db), probe_generation(&db.with_extension("sqlite3-wal"))]
            });
            (probe_generation(path), database)
        });
        let rates_changed = rate_generation != last_rate_generation;
        if rates_changed {
            rates = rate_path.as_deref()
                .filter(|_| matches!(rate_generation, Some((FileGeneration::Present { .. }, _))))
                .and_then(|path| match rates::load(path, dir) {
                    Ok(table) => Some(table),
                    Err(err) => {
                        eprintln!("token economics rates unavailable: {err}");
                        None
                    }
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
