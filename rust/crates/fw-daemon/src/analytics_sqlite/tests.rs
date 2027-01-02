use super::*;
use crate::storage::tests::TempDir;

#[test]
fn pragmas_strict_without_rowid_and_quick_check_hold() {
    let dir = TempDir::new("fw-analytics-pragmas");
    let store = AnalyticsStore::for_state_dir(dir.path());
    let conn = store.open_rw().unwrap();
    assert_eq!(conn.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0)).unwrap().to_ascii_lowercase(), "wal");
    assert_eq!(conn.query_row("PRAGMA secure_delete", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(conn.query_row("PRAGMA temp_store", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
    assert_eq!(conn.query_row("PRAGMA cache_size", [], |r| r.get::<_, i64>(0)).unwrap(), -1024);
    assert_eq!(conn.query_row("PRAGMA wal_autocheckpoint", [], |r| r.get::<_, i64>(0)).unwrap(), 1000);
    assert!(![PRAGMAS_RW, PRAGMAS_RO].iter().any(|sql| sql.contains("soft_heap_limit")));
    assert_eq!(conn.query_row("PRAGMA mmap_size", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    assert!(conn.execute("INSERT INTO rollup_watermark VALUES ('5m','bad')", []).is_err());
    drop(conn);
    assert!(store.quick_check().unwrap());
}

#[test]
fn empty_scorecard_returns_null_never_zero_for_all_six_kpis() {
    let dir = TempDir::new("fw-analytics-empty");
    let sc = AnalyticsStore::for_state_dir(dir.path()).query_scorecard(&ScorecardQuery {
        window_label: "30d".into(), start_day: 20261126, end_day: 20261225, repo: None, group_by: GroupBy::None,
    }).unwrap();
    assert!(sc.kpis.first_pass_accept_rate.is_none() && sc.kpis.rework_ratio.is_none());
    assert!(sc.kpis.tokens_per_merged_pr.is_none() && sc.kpis.usd_per_merged_pr.is_none());
    assert!(sc.kpis.cache_net_savings_usd.is_none() && sc.kpis.ci_flake_rate.is_none());
    assert!(sc.kpis.load_balance_jain_index.is_none());
}

#[test]
fn six_anti_vanity_kpis_and_retention_pruning_behave_accurately() {
    let dir = TempDir::new("fw-analytics-kpis");
    let store = AnalyticsStore::for_state_dir(dir.path());
    let day_ms = day_range_to_utc_ms(20261220, 20261220).unwrap().0 + 3_600_000;
    for (id, fam, v, t) in [("r1", "gemini", ReviewVerdict::Accept, 12), ("r2", "codex", ReviewVerdict::Revise, 20), ("rs", "claude", ReviewVerdict::Accept, 5)] {
        store.record_review_outcome(&ReviewOutcomeFact {
            review_id: id.into(), ts_ms: day_ms, repo: "orbis".into(), wave: "w3".into(),
            author_provider: "anthropic".into(), author_model: "claude-opus-5-6".into(),
            author_family: "claude".into(), reviewer_family: fam.into(), task_class: "rust".into(),
            round_num: 1, coverage_complete: true, verdict: v, turnaround_min: t,
        }).unwrap();
    }
    store.record_pr_outcome(&PrOutcomeFact {
        repo: "orbis".into(), pr_number: 101, wave: "w3".into(), author_provider: "anthropic".into(),
        author_model: "claude-opus-5-6".into(), task_class: "rust".into(), outcome: PrOutcomeKind::Merged,
        opened_ms: Some(day_ms - 3_600_000), ready_ms: Some(day_ms - 1_800_000), first_review_ms: Some(day_ms - 900_000),
        closed_ms: day_ms, review_rounds: 1, first_pass_accept: true, rework_commits_72h: Some(1),
        ci_runs_total: 4, ci_reruns_passed: Some(1), ci_flake_delay_ms: Some(90_000), repair_attempts: 1,
        tokens_processed: 100_000, cost_micro_usd: 1_500_000, cost_complete: true,
    }).unwrap();
    store.record_pr_outcome(&PrOutcomeFact {
        repo: "orbis".into(), pr_number: 102, wave: "w3".into(), author_provider: "anthropic".into(),
        author_model: "claude-opus-5-6".into(), task_class: "rust".into(), outcome: PrOutcomeKind::ClosedUnmerged,
        opened_ms: Some(day_ms - 1_200_000), ready_ms: None, first_review_ms: None, closed_ms: day_ms,
        review_rounds: 0, first_pass_accept: false, rework_commits_72h: Some(0), ci_runs_total: 1,
        ci_reruns_passed: Some(0), ci_flake_delay_ms: Some(0), repair_attempts: 0, tokens_processed: 50_000,
        cost_micro_usd: 500_000, cost_complete: true,
    }).unwrap();
    store.record_daily_usage(&DailyUsageFact {
        day_utc: 20261220, repo: "orbis".into(), wave: "w3".into(), provider: "anthropic".into(),
        model: "claude-opus-5-6".into(), task_class: "rust".into(), tokens_in: 10_000,
        tokens_cached: 5_000, tokens_write: 20_000, tokens_out: 2_000, tokens_reason: 0,
        cost_micro_usd: 250_000, cache_save_micro_usd: -1_250_000, unpriced_tokens: 0,
    }).unwrap();
    for node in ["node_1", "node_2"] {
        store.record_host_sample(&HostSampleFact {
            ts_ms: day_ms, node: node.into(), ram_pct: 50.0, cpu_pct: 50.0,
            weight_bp: 100, heavy_jobs_cnt: 1, guard_breached: false, peer_idle: Some(false),
        }).unwrap();
    }
    let sc = store.query_scorecard(&ScorecardQuery {
        window_label: "30d".into(), start_day: 20261201, end_day: 20261225,
        repo: Some("orbis".into()), group_by: GroupBy::Model,
    }).unwrap();
    assert!((sc.kpis.first_pass_accept_rate.unwrap() - 0.5).abs() < 1e-6);
    assert!((sc.kpis.rework_ratio.unwrap() - 2.0).abs() < 1e-6);
    assert!((sc.kpis.usd_per_merged_pr.unwrap() - 2.25).abs() < 1e-6);
    assert!((sc.kpis.cache_net_savings_usd.unwrap() + 1.25).abs() < 1e-6);
    assert!((sc.kpis.ci_flake_rate.unwrap() - 0.2).abs() < 1e-6);
    assert!((sc.kpis.load_balance_jain_index.unwrap() - 1.0).abs() < 1e-6);
    store.record_op_metric(&OpMetricFact {
        ci_run: None, ts_ms: day_ms - 10 * DAY_MS, op_kind: OpKind::ModelCall, provider: "anthropic".into(),
        model: "claude-opus-5-6".into(), repo: "orbis".into(), task_class: "rust".into(),
        node: "node_1".into(), duration_ms: 120, failed: false, tokens_in: 100, tokens_cached: 0,
        tokens_write: 0, tokens_out: 50, cost_micro_usd: 1000, cache_save_micro_usd: 0, priced_complete: true,
    }).unwrap();
    let pruned = store.prune_expired(day_ms).unwrap();
    assert_eq!((pruned.deleted_5m, pruned.deleted_1h), (1, 0));
}

/// 90 days of rollups with six merged PRs a day, and 30 days of hourly samples for two hosts.
fn ninety_day_store() -> (TempDir, AnalyticsStore, ScorecardQuery) {
    let dir = TempDir::new("fw-analytics-90d");
    let store = AnalyticsStore::for_state_dir(dir.path());
    let mut conn = store.open_rw().unwrap();
    let tx = conn.transaction().unwrap();
    let d = intern_daily_dims(&tx, "orbis", "v080", "anthropic", "claude-opus-5-6", "rust").unwrap();
    let (n1, n2) = (intern_dim(&tx, DimKind::Node, "node_1").unwrap(), intern_dim(&tx, DimKind::Node, "node_2").unwrap());
    let (mut flk, mut cyc) = (QuantileSketch::with_scale(SketchScale::WideLatencyMs), QuantileSketch::with_scale(SketchScale::CycleMinutes));
    flk.observe(45_000); cyc.observe(42);
    let (fb, cb) = (flk.to_bytes(), cyc.to_bytes());
    let start_day = 20260927;
    for off in 0..90 {
        let day = shift_day(start_day, off).unwrap();
        for m_off in 0..3 {
            tx.execute(
                "INSERT INTO rollup_1d VALUES (?1,?2,?3,?4,?5,?6,2,1,50000,40000,5000,10000,1000,\
                 1200000,300000,0,4,3,1,0,10,1,45000,?7,?8,?8,0,0,0,0)",
                params![day, d.0, d.1, d.2, d.3 + m_off, d.4, fb, cb],
            ).unwrap();
        }
    }
    let end_day = shift_day(start_day, 89).unwrap();
    let base_h = day_range_to_utc_ms(end_day, end_day).unwrap().0;
    for h in 0..(30 * 24) {
        let hm = base_h - h * BUCKET_1H_MS;
        tx.execute("INSERT INTO host_balance_1h VALUES (?1,?2,720,3600000,2160000,100,2,0,0,720)", params![hm, n1]).unwrap();
        tx.execute("INSERT INTO host_balance_1h VALUES (?1,?2,720,3240000,1800000,100,2,0,0,720)", params![hm, n2]).unwrap();
    }
    tx.commit().unwrap();
    drop(conn);
    let query = ScorecardQuery { window_label: "90d".into(), start_day, end_day, repo: None, group_by: GroupBy::Model };
    (dir, store, query)
}

#[test]
fn ninety_day_scorecard_has_zero_full_table_scans_and_stays_under_2mb() {
    let (_dir, store, query) = ninety_day_store();
    let plans = store.explain_scorecard_plans(&query).unwrap();
    assert!(!plans.is_empty());
    for p in &plans { assert!(!p.to_ascii_uppercase().contains("SCAN "), "full-table scan: {p}"); }
    assert_eq!(store.query_scorecard(&query).unwrap().data_completeness.merged_prs, 540);
    assert!(std::fs::metadata(store.db_path()).unwrap().len() < 2 * 1024 * 1024);
    assert!(store.quick_check().unwrap());
}

/// Wall-clock time depends on what else the host runs, so this is started by hand:
/// `cargo test -p fw-daemon --release ninety_day_scorecard_p95 -- --ignored`
#[test]
#[ignore = "wall-clock measurement; run alone on an idle host"]
fn ninety_day_scorecard_p95_under_15ms() {
    let (_dir, store, query) = ninety_day_store();
    store.query_scorecard(&query).unwrap();
    let mut us = Vec::with_capacity(25);
    for _ in 0..25 {
        let t0 = Instant::now();
        let sc = store.query_scorecard(&query).unwrap();
        us.push(t0.elapsed().as_micros());
        std::hint::black_box(sc);
    }
    us.sort_unstable();
    let p95_us = us[(95 * us.len()).div_ceil(100) - 1];
    assert!(p95_us < 15_000, "90-day p95 latency {p95_us} us >= 15_000 us");
}

#[test]
fn global_worker_shares_the_watcher_queue_and_unregisters_on_drop() {
    let dir = TempDir::new("analytics-global");
    let registration = AnalyticsWorker::start_global(dir.path());
    let watcher = AnalyticsWorker::for_watcher(dir.path());
    assert!(watcher.handle.is_none());
    drop(watcher);
    try_emit_global(AnalyticsEvent::HostSample(HostSampleFact {
        ts_ms: 100, node: "test".into(), ram_pct: 12., cpu_pct: 25., weight_bp: 100,
        heavy_jobs_cnt: 0, guard_breached: false, peer_idle: Some(false),
    }));
    drop(registration);
    assert!(GLOBAL_EMITTER.get().unwrap().read().unwrap().is_none());
    let store = AnalyticsStore::for_state_dir(dir.path());
    assert_eq!(store.with_ro(|db| Ok(db.query_row(
        "SELECT samples FROM host_balance_1h WHERE hour_ms=0", [], |r| r.get::<_, i64>(0)
    )?)).unwrap(), Some(1));
}

#[test]
fn legacy_daily_rows_keep_counts_without_inventing_coverage_before_or_after_upgrade() {
    let dir = TempDir::new("analytics-upgrade");
    let store = AnalyticsStore::for_state_dir(dir.path());
    let db = Connection::open(store.db_path()).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    let hour = day_range_to_utc_ms(20261225, 20261225).unwrap().0;
    db.execute("INSERT INTO host_balance_1h VALUES (?1,1,1,4000,5000,100,0,0,0)", [hour]).unwrap();
    db.execute_batch("INSERT INTO rollup_1d VALUES
        (20261225,1,1,1,1,1,1,0,0,0,0,0,0,0,0,0,0,0,0,0,1,0,0,x'',x'',x'')").unwrap();
    drop(db);
    for upgrade in [false, true] {
        if upgrade { drop(store.open_rw().unwrap()); }
        let sc = store.query_scorecard(&ScorecardQuery {
            window_label: "day".into(), start_day: 20261225, end_day: 20261225,
            repo: None, group_by: GroupBy::None,
        }).unwrap();
        assert_eq!(sc.data_completeness.merged_prs, 1);
        assert_eq!(sc.data_completeness.hosts_sampled, 1);
        assert_eq!(sc.kpis.guard_breach_asymmetry_pct, None);
        assert!(!sc.data_completeness.cost_complete);
        assert_eq!(sc.kpis.rework_ratio, None);
        assert_eq!(sc.kpis.ci_flake_rate, None);
        assert_eq!(sc.kpis.ci_flake_delay_ms_total, None);
    }
}

#[test]
fn zero_token_unpriced_merge_keeps_mixed_totals_and_group_cost_incomplete() {
    let dir = TempDir::new("analytics-mixed-pricing");
    let store = AnalyticsStore::for_state_dir(dir.path());
    let closed_ms = day_range_to_utc_ms(20261225, 20261225).unwrap().0;
    for (pr_number, priced) in [(1, true), (2, false)] {
        store.record_pr_outcome(&PrOutcomeFact {
            repo: "test".into(), pr_number, wave: "w".into(), author_provider: "p".into(),
            author_model: "m".into(), task_class: "pr".into(), outcome: PrOutcomeKind::Merged,
            opened_ms: None, ready_ms: None, first_review_ms: None, closed_ms,
            review_rounds: 0, first_pass_accept: false, rework_commits_72h: Some(0),
            ci_runs_total: 1, ci_reruns_passed: Some(0), ci_flake_delay_ms: Some(0),
            repair_attempts: 0, tokens_processed: if priced { 100 } else { 0 },
            cost_micro_usd: if priced { 500_000 } else { 0 }, cost_complete: priced,
        }).unwrap();
    }
    let sc = store.query_scorecard(&ScorecardQuery {
        window_label: "day".into(), start_day: 20261225, end_day: 20261225,
        repo: None, group_by: GroupBy::Model,
    }).unwrap();
    assert!(!sc.data_completeness.cost_complete);
    assert_eq!(sc.data_completeness.unpriced_tokens, 0);
    assert_eq!(sc.kpis.usd_per_merged_pr, None);
    assert_eq!(sc.breakdown[0].usd_per_merged_pr, None);
    assert_eq!(sc.kpis.priced_usd_per_merged_pr, Some(0.25));
    assert_eq!(sc.kpis.rework_ratio, Some(0.0));
    assert_eq!(sc.kpis.ci_flake_rate, Some(0.0));
    assert_eq!(sc.kpis.ci_flake_delay_ms_total, Some(0));
}

#[test]
fn persistent_writer_reuses_connection_and_reopens_on_error() {
    let dir = TempDir::new("analytics-persistent-writer");
    let store = AnalyticsStore::for_state_dir(dir.path());
    let mut slot: Option<Connection> = None;
    let fact = |ts_ms| HostSampleFact {
        ts_ms,
        node: "local".into(),
        ram_pct: 40.0,
        cpu_pct: 10.0,
        weight_bp: 100,
        heavy_jobs_cnt: 0,
        guard_breached: false,
        peer_idle: Some(false),
    };
    store.record_host_sample_on(&mut slot, &fact(1_000)).unwrap();
    let first_ptr = slot.as_ref().expect("persistent connection opened") as *const Connection as usize;
    store.record_host_sample_on(&mut slot, &fact(6_000)).unwrap();
    let second_ptr = slot.as_ref().expect("connection reused") as *const Connection as usize;
    assert_eq!(first_ptr, second_ptr);

    // Simulate a schema/connection error: slot must drop and recover cleanly once fixed.
    slot.as_ref()
        .unwrap()
        .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    assert!(store.record_host_sample_on(&mut slot, &fact(11_000)).is_err());
    assert!(slot.is_none(), "broken persistent connection must be cleared");

    // Restore valid schema version; next write reopens and commits cleanly.
    let repair = Connection::open(store.db_path()).unwrap();
    repair.pragma_update(None, "user_version", SCHEMA_VERSION).unwrap();
    drop(repair);
    store.record_host_sample_on(&mut slot, &fact(16_000)).unwrap();
    assert!(slot.is_some());
    drop(slot);
    assert!(store.quick_check().unwrap());
    let samples = store
        .with_ro(|db| {
            Ok(db.query_row("SELECT samples FROM host_balance_1h WHERE hour_ms=0", [], |r| {
                r.get::<_, i64>(0)
            })?)
        })
        .unwrap();
    assert_eq!(samples, Some(3));
}

#[test]
fn dim_cache_and_batched_sketch_merges_minimize_sql_and_stay_exact() {
    use rusqlite::trace::{TraceEvent, TraceEventCodes};

    let dir = TempDir::new("analytics-perf17-batch");
    let store = AnalyticsStore::for_state_dir(dir.path());
    let mut writer = WriterState {
        conn: Some(store.open_rw().unwrap()),
        dims: DimCache::default(),
    };
    let traced = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&traced);
    writer
        .conn
        .as_mut()
        .unwrap()
        .trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(move |ev: TraceEvent<'_>| {
                if let TraceEvent::Stmt(_, sql) = ev {
                    sink.lock().unwrap().push(sql.to_owned());
                }
            }),
        )
        .unwrap();

    let base_ms = day_range_to_utc_ms(20261220, 20261220).unwrap().0 + 60_000;
    let make_op = |dur, failed, priced| {
        Box::new(AnalyticsEvent::OpMetric(OpMetricFact {
            ci_run: None,
            ts_ms: base_ms,
            op_kind: OpKind::ModelCall,
            provider: "anthropic".into(),
            model: "claude-opus-5-6".into(),
            repo: "orbis".into(),
            task_class: "rust".into(),
            node: "node_1".into(),
            duration_ms: dur,
            failed,
            tokens_in: 10,
            tokens_cached: 5,
            tokens_write: 2,
            tokens_out: 3,
            cost_micro_usd: 100,
            cache_save_micro_usd: 40,
            priced_complete: priced,
        }))
    };

    // First batch populates dim_dict and writer.dims, and merges 5 facts into 1 bucket write.
    let batch1 = vec![
        make_op(10, false, true),
        make_op(20, true, true),
        make_op(30, false, false),
        make_op(40, false, true),
        make_op(500, false, true),
    ];
    store.apply_batch_on(&mut writer, &batch1).unwrap();
    {
        let sqls = traced.lock().unwrap();
        let select_5m = sqls.iter().filter(|s| s.contains("SELECT hist_blob FROM rollup_5m")).count();
        let insert_5m = sqls.iter().filter(|s| s.contains("INSERT INTO rollup_5m")).count();
        let select_1h = sqls.iter().filter(|s| s.contains("SELECT hist_blob FROM rollup_1h")).count();
        let insert_1h = sqls.iter().filter(|s| s.contains("INSERT INTO rollup_1h")).count();
        assert_eq!((select_5m, insert_5m, select_1h, insert_1h), (1, 1, 1, 1));
    }
    traced.lock().unwrap().clear();

    // Second batch hits writer.dims for all 5 dimensions (zero dim_dict queries).
    let batch2 = vec![
        make_op(15, false, true),
        Box::new(AnalyticsEvent::HostSample(HostSampleFact {
            ts_ms: base_ms,
            node: "node_1".into(),
            ram_pct: 50.0,
            cpu_pct: 25.0,
            weight_bp: 100,
            heavy_jobs_cnt: 1,
            guard_breached: true,
            peer_idle: Some(true),
        })),
        Box::new(AnalyticsEvent::HostSample(HostSampleFact {
            ts_ms: base_ms + 5_000,
            node: "node_1".into(),
            ram_pct: 70.0,
            cpu_pct: 35.0,
            weight_bp: 200,
            heavy_jobs_cnt: 2,
            guard_breached: false,
            peer_idle: None,
        })),
        // Invalid sibling must be skipped without aborting valid facts.
        Box::new(AnalyticsEvent::HostSample(HostSampleFact {
            ts_ms: -1,
            node: "bad".into(),
            ram_pct: 10.0,
            cpu_pct: 10.0,
            weight_bp: 1,
            heavy_jobs_cnt: 0,
            guard_breached: false,
            peer_idle: None,
        })),
    ];
    store.apply_batch_on(&mut writer, &batch2).unwrap();
    {
        let sqls = traced.lock().unwrap();
        let dim_queries = sqls.iter().filter(|s| s.contains("dim_dict")).count();
        assert_eq!(dim_queries, 0, "expected 0 dim_dict queries on warm cache, got {sqls:?}");
    }

    let (sample_count, error_count, sum_ms, max_ms, priced, blob): (i64, i64, i64, i64, i64, Vec<u8>) =
        writer
            .conn
            .as_ref()
            .unwrap()
            .query_row(
                "SELECT sample_count,error_count,sum_ms,max_ms,priced_complete,hist_blob FROM rollup_5m",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .unwrap();
    assert_eq!((sample_count, error_count, sum_ms, max_ms, priced), (6, 1, 615, 500, 0));
    let mut expected_sk = QuantileSketch::with_scale(SketchScale::WideLatencyMs);
    for d in [10, 20, 30, 40, 500, 15] {
        expected_sk.observe(d);
    }
    assert_eq!(blob, expected_sk.to_bytes());
    let sk = QuantileSketch::from_bytes(&blob).unwrap();
    assert!(sk.p95().unwrap() >= 40);

    let (host_samples, ram_sum, weight, breach, idle, idle_samples): (i64, i64, i64, i64, i64, i64) =
        writer
            .conn
            .as_ref()
            .unwrap()
            .query_row(
                "SELECT samples,sum_ram_bp,weight_bp,guard_breach_s,peer_idle_s,peer_idle_samples FROM host_balance_1h",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .unwrap();
    assert_eq!((host_samples, ram_sum, weight, breach, idle, idle_samples), (2, 12_000, 200, 5, 5, 1));
}

#[test]
fn dim_cache_clears_on_error_and_stays_bounded() {
    let mut cache = DimCache::default();
    for i in 0..(MAX_DIM_CACHE_ENTRIES + 10) {
        cache.insert(DimKind::Model, format!("m-{i}"), i as i64);
    }
    assert!(cache.len <= MAX_DIM_CACHE_ENTRIES);

    let dir = TempDir::new("analytics-perf17-rollback");
    let store = AnalyticsStore::for_state_dir(dir.path());
    let mut writer = WriterState::default();
    let sample = |ts_ms, node: &str| {
        vec![Box::new(AnalyticsEvent::HostSample(HostSampleFact {
            ts_ms,
            node: node.into(),
            ram_pct: 20.0,
            cpu_pct: 10.0,
            weight_bp: 100,
            heavy_jobs_cnt: 0,
            guard_breached: false,
            peer_idle: Some(false),
        }))]
    };
    store.apply_batch_on(&mut writer, &sample(1_000, "n1")).unwrap();
    assert_eq!(writer.dims.get(DimKind::Node, "n1"), Some(1));
    writer
        .conn
        .as_ref()
        .unwrap()
        .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    assert!(store.apply_batch_on(&mut writer, &sample(2_000, "n2")).is_err());
    assert!(writer.conn.is_none());
    assert_eq!(writer.dims.len, 0);
}

#[test]
fn invalid_ci_run_leaves_no_orphan_dims_and_scale_mismatch_keeps_incoming_sketch() {
    let mut existing = QuantileSketch::with_scale(SketchScale::CycleMinutes);
    existing.observe(10);
    let mut incoming = QuantileSketch::with_scale(SketchScale::WideLatencyMs);
    incoming.observe(500);
    let merged = merge_sketch_into_blob(Some(&existing.to_bytes()), &incoming);
    assert_eq!(merged, incoming.to_bytes());

    let dir = TempDir::new("analytics-invalid-ci-run");
    let store = AnalyticsStore::for_state_dir(dir.path());
    let mut writer = WriterState::default();
    let bad_op = vec![Box::new(AnalyticsEvent::OpMetric(OpMetricFact {
        ci_run: Some((0, "abc123".into())),
        ts_ms: 1_000,
        op_kind: OpKind::CiJob,
        provider: "orphan-prov".into(),
        model: "orphan-model".into(),
        repo: "orphan-repo".into(),
        task_class: "orphan-task".into(),
        node: "orphan-node".into(),
        duration_ms: 42,
        failed: false,
        tokens_in: 0,
        tokens_cached: 0,
        tokens_write: 0,
        tokens_out: 0,
        cost_micro_usd: 0,
        cache_save_micro_usd: 0,
        priced_complete: true,
    }))];
    store.apply_batch_on(&mut writer, &bad_op).unwrap();
    let dim_rows: i64 = writer
        .conn
        .as_ref()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM dim_dict", [], |r| r.get(0))
        .unwrap();
    assert_eq!(dim_rows, 0, "invalid ci_run must not insert orphan dim_dict rows");
    assert_eq!(writer.dims.len, 0);
}
