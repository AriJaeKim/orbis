use super::*;

fn window(observed_pct: Option<f64>, inflight_pct: f64, cap_pct: f64) -> BurnWindow {
    BurnWindow {
        observed_pct,
        inflight_pct,
        cap_pct,
    }
}

fn sample(now_s: f64, gap_pct: f64) -> SchmittSample {
    SchmittSample {
        now_s,
        observed_at_s: Some(now_s),
        reset_at_s: Some(NOW + 86_400.0),
        gap_pct: Some(gap_pct),
        tripped: false,
    }
}

fn engaged() -> SchmittLatch {
    let mut latch = SchmittLatch::default();
    assert!(latch.update(sample(NOW, -20.0)));
    latch
}

#[test]
fn smith_prediction_adds_inflight_caps_at_100_and_keeps_unknown() {
    assert_eq!(smith_effective_pct(Some(40.0), 0.0), Some(40.0));
    assert_eq!(smith_effective_pct(Some(40.0), 12.5), Some(52.5));
    assert_eq!(smith_effective_pct(Some(95.0), 30.0), Some(100.0));
    assert_eq!(smith_effective_pct(None, 5.0), None);
    for bad in [f64::NAN, f64::INFINITY, -1.0] {
        assert_eq!(smith_effective_pct(Some(bad), 0.0), None, "{bad}");
        assert_eq!(smith_effective_pct(Some(1.0), bad), None, "{bad}");
    }
}

#[test]
fn pipeline_headroom_is_finite_and_follows_the_tighter_window() {
    let weekly = window(Some(20.0), 0.0, 85.0);
    let five_hour = window(Some(70.0), 5.0, 85.0);
    assert_eq!(pipeline_headroom(&[weekly, five_hour]), Some(10));
    assert_eq!(
        pipeline_headroom(&[weekly, window(None, 0.0, 85.0)]),
        Some(65)
    );
    assert_eq!(pipeline_headroom(&[window(Some(84.0), 0.0, 85.0)]), Some(1));
    assert_eq!(
        pipeline_headroom(&[window(Some(84.5), 0.0, 85.0)]),
        Some(0),
        "half a point does not fit one more worker"
    );
    assert_eq!(pipeline_headroom(&[window(None, 0.0, 85.0)]), None);
    assert_eq!(pipeline_headroom(&[]), None);
}

#[test]
fn pipeline_headroom_is_zero_when_inflight_work_fills_a_window() {
    let open = window(Some(10.0), 0.0, 85.0);
    for full in [
        window(Some(80.0), 5.0, 85.0),
        window(Some(85.0), 0.0, 85.0),
        window(Some(10.0), f64::NAN, 85.0),
        window(Some(f64::NAN), 0.0, 85.0),
        window(Some(10.0), 0.0, f64::NAN),
    ] {
        assert!(full.is_full(), "{full:?}");
        assert_eq!(pipeline_headroom(&[open, full]), Some(0), "{full:?}");
    }
}

#[test]
fn pipeline_headroom_treats_a_non_finite_cap_as_full() {
    let open = window(Some(10.0), 0.0, 85.0);
    for cap in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        for observed in [Some(10.0), None] {
            let unbounded = window(observed, 0.0, cap);
            assert!(unbounded.is_full(), "{unbounded:?}");
            assert_eq!(pipeline_headroom(&[unbounded]), Some(0), "{unbounded:?}");
            assert_eq!(pipeline_headroom(&[open, unbounded]), Some(0));
        }
    }
}

#[test]
fn schmitt_engages_only_at_the_enter_gap() {
    let mut latch = SchmittLatch::default();
    assert!(!latch.update(sample(NOW, -9.9)));
    assert!(latch.update(sample(NOW + 1.0, -10.0)));
    assert!(
        latch.update(sample(NOW + 2.0, -7.0)),
        "inside the band stays engaged"
    );
}

#[test]
fn schmitt_exit_band_waits_for_the_dwell() {
    let mut latch = engaged();
    assert!(latch.update(sample(NOW + SCHMITT_MIN_DWELL_S - 1.0, -2.0)));
    assert!(!latch.update(sample(NOW + SCHMITT_MIN_DWELL_S, -2.0)));
    let mut latch = engaged();
    assert!(
        latch.update(sample(NOW + 10_000.0, SCHMITT_EXIT_GAP_PCT)),
        "the exit gap still holds"
    );
}

#[test]
fn schmitt_releases_at_once_on_pace_trip_or_unknown() {
    let tripped = SchmittSample {
        tripped: true,
        ..sample(NOW + 1.0, -30.0)
    };
    let unknown = SchmittSample {
        gap_pct: None,
        ..sample(NOW + 1.0, 0.0)
    };
    for reading in [sample(NOW + 1.0, SCHMITT_ON_PACE_GAP_PCT), tripped, unknown] {
        let mut latch = engaged();
        assert!(!latch.update(reading), "{reading:?}");
    }
}

#[test]
fn schmitt_cooldown_blocks_reentry_until_it_expires() {
    let mut latch = engaged();
    assert!(!latch.is_cooling(NOW), "an engaged latch is not cooling");
    assert!(!latch.update(sample(NOW + 1.0, 1.0)));
    assert!(latch.is_cooling(NOW + SCHMITT_COOLDOWN_S));
    assert!(!latch.is_cooling(NOW + 1.0 + SCHMITT_COOLDOWN_S));
    assert!(!latch.update(sample(NOW + SCHMITT_COOLDOWN_S, -30.0)));
    assert!(latch.update(sample(NOW + 1.0 + SCHMITT_COOLDOWN_S, -30.0)));
}

#[test]
fn schmitt_new_weekly_window_resets_and_jitter_does_not() {
    let mut latch = engaged();
    assert!(!latch.update(sample(NOW + 1.0, 1.0)));
    let later = |reset: f64| SchmittSample {
        reset_at_s: Some(reset),
        ..sample(NOW + 2.0, -30.0)
    };
    let jittered = latch.update(later(NOW + 86_400.0 + SCHMITT_RESET_JITTER_S));
    assert!(!jittered, "same window is still cooling down");
    assert!(latch.update(later(NOW + 8.0 * 86_400.0)));
}

#[test]
fn schmitt_ignores_replayed_older_readings() {
    let mut latch = engaged();
    let before = latch;
    assert!(
        latch.update(sample(NOW - 60.0, 5.0)),
        "a stale on-pace reading cannot release"
    );
    assert_eq!(latch, before);
    let tripped = SchmittSample {
        tripped: true,
        ..sample(NOW - 60.0, -30.0)
    };
    assert!(!latch.update(tripped));
    assert_eq!(latch, before);
}

#[test]
fn dhondt_shares_seats_by_weight_and_counts_held_workers() {
    let seats = |weights: [u64; 2], mut held: [u64; 2], n: usize| {
        for _ in 0..n {
            let second = dhondt_outranks(weights[1], held[1], weights[0], held[0]);
            held[usize::from(second)] += 1;
        }
        held
    };
    assert_eq!(seats([60, 20], [0, 0], 8), [6, 2]);
    assert_eq!(
        seats([60, 20], [6, 0], 2),
        [6, 2],
        "live workers count against a provider"
    );
    assert!(
        !dhondt_outranks(10, 0, 10, 0),
        "a full tie keeps the earlier provider"
    );
}

#[test]
fn dhondt_does_not_overflow_at_the_limits() {
    assert!(dhondt_outranks(u64::MAX, 0, u64::MAX, u64::MAX));
    assert!(!dhondt_outranks(u64::MAX, u64::MAX, u64::MAX, 0));
}
