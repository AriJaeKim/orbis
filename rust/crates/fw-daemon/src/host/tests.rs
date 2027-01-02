use super::*;

#[test]
fn classifies_threshold_boundaries() {
    assert_eq!(classify_used_percent(0.0), Some(MemoryPressure::Normal));
    assert_eq!(classify_used_percent(79.9), Some(MemoryPressure::Normal));
    assert_eq!(classify_used_percent(80.0), Some(MemoryPressure::Warning));
    assert_eq!(classify_used_percent(89.9), Some(MemoryPressure::Warning));
    assert_eq!(classify_used_percent(90.0), Some(MemoryPressure::Critical));
    assert_eq!(classify_used_percent(100.0), Some(MemoryPressure::Critical));
}

#[test]
fn out_of_range_percent_is_unknown() {
    for bad in [-0.1, 100.1, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(classify_used_percent(bad), None, "{bad}");
    }
}

#[test]
fn zero_total_or_impossible_available_fails_closed() {
    assert_eq!(snapshot_from_bytes(0, 0), None);
    assert_eq!(snapshot_from_bytes(0, 5), None);
    assert_eq!(snapshot_from_bytes(10, 11), None);
}

#[test]
fn snapshot_computes_used_percent_and_pressure() {
    let snap = snapshot_from_bytes(1000, 200).unwrap();
    assert_eq!(snap.used_percent, 80.0);
    assert_eq!(snap.pressure, MemoryPressure::Warning);
    let snap = snapshot_from_bytes(1000, 1000).unwrap();
    assert_eq!(snap.used_percent, 0.0);
    assert_eq!(snap.pressure, MemoryPressure::Normal);
    let snap = snapshot_from_bytes(1000, 0).unwrap();
    assert_eq!(snap.used_percent, 100.0);
    assert_eq!(snap.pressure, MemoryPressure::Critical);
}

#[test]
fn parses_valid_meminfo() {
    let text = "MemTotal:       16000000 kB\nMemFree:         1000000 kB\n\
                MemAvailable:    1200000 kB\nBuffers:          100 kB\n";
    let snap = parse_meminfo(text).unwrap();
    assert_eq!(snap.total_bytes, 16_000_000 * 1024);
    assert_eq!(snap.available_bytes, 1_200_000 * 1024);
    assert_eq!(snap.pressure, MemoryPressure::Critical);
}

#[test]
fn meminfo_without_mem_available_is_unknown() {
    assert_eq!(
        parse_meminfo("MemTotal: 16000000 kB\nMemFree: 1000000 kB\n"),
        None
    );
}

#[test]
fn malformed_or_zero_meminfo_is_unknown() {
    for text in [
        "",
        "MemTotal: abc kB\nMemAvailable: 10 kB\n",
        "MemTotal: 100\nMemAvailable: 10\n",
        "MemTotal: 100 MB\nMemAvailable: 10 MB\n",
        "MemTotal: 0 kB\nMemAvailable: 0 kB\n",
        "MemTotal: 100 kB\nMemAvailable: 200 kB\n",
        "MemTotal: 18446744073709551615 kB\nMemAvailable: 1 kB\n",
        "MemTotalX: 100 kB\nMemAvailable: 10 kB\n",
    ] {
        assert_eq!(parse_meminfo(text), None, "{text:?}");
    }
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn live_sample_reports_plausible_memory() {
    let snap = sample_memory().expect("host memory must be readable on this platform");
    assert!(snap.total_bytes > 0);
    assert!(snap.available_bytes <= snap.total_bytes);
    assert!((0.0..=100.0).contains(&snap.used_percent));
    assert_eq!(classify_used_percent(snap.used_percent), Some(snap.pressure));
    let commit = sample_commit_memory().expect("commit memory must be readable on this platform");
    assert!(commit.limit_bytes > 0);
    assert!((0.0..=100.0).contains(&commit.used_percent));
}

#[test]
fn commit_memory_parsers_validate_and_clamp() {
    assert_eq!(commit_snapshot_from_bytes(0, 100), None);
    let c = commit_snapshot_from_bytes(1000, 400).unwrap();
    assert_eq!(c.used_bytes, 400);
    assert_eq!(c.limit_bytes, 1000);
    assert_eq!(c.used_percent, 40.0);

    let over = commit_snapshot_from_bytes(1000, 1500).unwrap();
    assert_eq!(over.used_percent, 100.0);

    let meminfo = "CommitLimit:    2000000 kB\nCommitted_AS:   1000000 kB\n";
    let parsed = parse_meminfo_commit(meminfo).unwrap();
    assert_eq!(parsed.limit_bytes, 2_000_000 * 1024);
    assert_eq!(parsed.used_bytes, 1_000_000 * 1024);
    assert_eq!(parsed.used_percent, 50.0);

    assert_eq!(parse_meminfo_commit("CommitLimit: 0 kB\nCommitted_AS: 10 kB\n"), None);
    assert_eq!(parse_meminfo_commit("CommitLimit: 100 kB\n"), None);
}

#[test]
fn cpu_delta_computes_percent_and_rejects_zero_or_invalid_deltas() {
    assert_eq!(
        cpu_used_percent_from_deltas(
            CpuTimes { idle: 100, total: 200 },
            CpuTimes { idle: 150, total: 400 },
        ),
        Some(75.0)
    );
    assert_eq!(
        cpu_used_percent_from_deltas(
            CpuTimes { idle: 100, total: 200 },
            CpuTimes { idle: 200, total: 300 },
        ),
        Some(0.0)
    );
    assert_eq!(
        cpu_used_percent_from_deltas(
            CpuTimes { idle: 100, total: 200 },
            CpuTimes { idle: 100, total: 300 },
        ),
        Some(100.0)
    );
    assert_eq!(
        cpu_used_percent_from_deltas(
            CpuTimes { idle: 100, total: 200 },
            CpuTimes { idle: 100, total: 200 },
        ),
        None
    );
    assert_eq!(
        cpu_used_percent_from_deltas(
            CpuTimes { idle: 100, total: 300 },
            CpuTimes { idle: 100, total: 200 },
        ),
        None
    );
    assert_eq!(
        cpu_used_percent_from_deltas(
            CpuTimes { idle: 100, total: 200 },
            CpuTimes { idle: 300, total: 300 },
        ),
        None
    );
}

#[test]
fn proc_stat_cpu_parser_handles_valid_and_malformed_lines() {
    let stat = "cpu  100 20 30 800 50 0 0 0 0 0\ncpu0 50 10 15 400 25 0 0 0 0 0\n";
    let parsed = parse_proc_stat_cpu(stat).unwrap();
    assert_eq!(parsed.idle, 850);
    assert_eq!(parsed.total, 1000);
    assert_eq!(parse_proc_stat_cpu("intr 1 2 3\n"), None);
    assert_eq!(parse_proc_stat_cpu("cpu  bad 1 2 3\n"), None);
}

#[test]
fn sample_cpu_expires_from_last_delta_and_invalidates_resets() {
    let mut state = CpuSampleState::default();
    let t0 = std::time::Instant::now();
    assert_eq!(sample_cpu_reading_at(&mut state, CpuTimes { idle: 100, total: 200 }, t0), None);
    let r0 = sample_cpu_reading_at(&mut state, CpuTimes { idle: 150, total: 400 }, t0).unwrap();
    assert_eq!((r0.0, r0.1), (75.0, t0));
    for secs in [5, 10] {
        let at = t0 + std::time::Duration::from_secs(secs);
        let r = sample_cpu_reading_at(&mut state, CpuTimes { idle: 150, total: 400 }, at).unwrap();
        assert_eq!((r.0, r.1), (75.0, t0));
    }
    assert_eq!(
        sample_cpu_reading_at(&mut state, CpuTimes { idle: 150, total: 400 }, t0 + CPU_SAMPLE_MAX_AGE),
        None
    );
    let t2 = t0 + std::time::Duration::from_secs(20);
    assert_eq!(
        sample_cpu_reading_at(&mut state, CpuTimes { idle: 200, total: 500 }, t2).map(|(p, _)| p),
        Some(50.0)
    );
    let t3 = t2 + std::time::Duration::from_secs(1);
    assert_eq!(sample_cpu_reading_at(&mut state, CpuTimes { idle: 10, total: 50 }, t3), None);
    let t4 = t3 + std::time::Duration::from_secs(1);
    assert_eq!(
        sample_cpu_reading_at(&mut state, CpuTimes { idle: 35, total: 100 }, t4),
        Some((50.0, t4))
    );
    let t5 = t4 + std::time::Duration::from_secs(1);
    assert_eq!(sample_cpu_reading_at(&mut state, CpuTimes { idle: 20, total: 150 }, t5), None);
    let t6 = t5 + std::time::Duration::from_secs(1);
    assert_eq!(sample_cpu_reading_at(&mut state, CpuTimes { idle: 20, total: 150 }, t6), None);
    let t7 = t6 + std::time::Duration::from_secs(1);
    assert_eq!(
        sample_cpu_reading_at(&mut state, CpuTimes { idle: 45, total: 200 }, t7),
        Some((50.0, t7))
    );
    let t8 = t7 + std::time::Duration::from_secs(1);
    assert_eq!(sample_cpu_reading_at(&mut state, CpuTimes { idle: 100, total: 210 }, t8), None);
    let t9 = t8 + std::time::Duration::from_secs(1);
    assert_eq!(sample_cpu_reading_at(&mut state, CpuTimes { idle: 100, total: 210 }, t9), None);
}

#[test]
fn probe_cpu_reading_preserves_original_observed_ms_and_classifies_stall_vs_error() {
    let mut state = CpuSampleState::default();
    let t0 = std::time::Instant::now();
    assert_eq!(
        probe_cpu_reading_at(&mut state, Some(CpuTimes { idle: 100, total: 200 }), t0, 1_000),
        CpuProbeOutcome::Baseline
    );
    let t1 = t0 + std::time::Duration::from_secs(5);
    assert_eq!(
        probe_cpu_reading_at(&mut state, Some(CpuTimes { idle: 150, total: 400 }), t1, 6_000),
        CpuProbeOutcome::Sample(CpuReading { pct: 75.0, sampled_at: t1, observed_at_ms: 6_000 })
    );
    let t2 = t1 + std::time::Duration::from_secs(5);
    assert_eq!(
        probe_cpu_reading_at(&mut state, Some(CpuTimes { idle: 150, total: 400 }), t2, 11_000),
        CpuProbeOutcome::Sample(CpuReading { pct: 75.0, sampled_at: t1, observed_at_ms: 6_000 })
    );
    let t3 = t1 + CPU_SAMPLE_MAX_AGE;
    assert_eq!(
        probe_cpu_reading_at(&mut state, Some(CpuTimes { idle: 150, total: 400 }), t3, 21_000),
        CpuProbeOutcome::Stalled
    );
    assert_eq!(
        probe_cpu_reading_at(&mut state, None, t3, 21_000),
        CpuProbeOutcome::Error
    );
}

#[test]
fn disk_snapshot_validates_bounds_and_live_sample_reads_primary_volume() {
    assert_eq!(disk_snapshot_from_bytes(0, 0), None);
    assert_eq!(disk_snapshot_from_bytes(0, 10), None);
    assert_eq!(disk_snapshot_from_bytes(100, 101), None);

    let snap = disk_snapshot_from_bytes(1000, 250).unwrap();
    assert_eq!(snap.total_bytes, 1000);
    assert_eq!(snap.free_bytes, 250);
    assert_eq!(snap.used_bytes, 750);
    assert_eq!(snap.used_pct, 75.0);

    let empty_path_snap = sample_disk(std::path::Path::new(""));
    assert_eq!(empty_path_snap, None);

    #[cfg(any(windows, unix))]
    {
        let root = if cfg!(windows) {
            std::path::Path::new("C:\\")
        } else {
            std::path::Path::new("/")
        };
        let live = sample_disk(root).expect("primary volume disk stats must be readable");
        assert!(live.total_bytes > 0);
        assert!(live.free_bytes <= live.total_bytes);
        assert_eq!(live.used_bytes + live.free_bytes, live.total_bytes);
        assert!((0.0..=100.0).contains(&live.used_pct));
    }
}
