use super::*;
use crate::storage::tests::TempDir;

fn utc(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339)
        .unwrap()
        .with_timezone(&Utc)
}

#[test]
fn budget_snapshot_overflowing_spend_fails_closed_without_collapsing_to_zero() {
    let dir = TempDir::new("colab-overflow-snapshot");
    let a = dir.path().join("a.json");
    let b = dir.path().join("b.json");
    fs::write(&a, r#"{"period_id":"2026-12","spent":1e308,"active":null}"#).unwrap();
    fs::write(&b, r#"{"period_id":"2026-12","spent":1e308,"active":null}"#).unwrap();

    let now = utc("2026-12-07T23:26:00Z");
    let snap = read_budget_snapshot(&[a.as_path(), b.as_path()], &period_id_utc(now));
    assert!(snap.used_cu.is_finite() && snap.used_cu > 0.0);
    assert!(!snap.coverage_complete);
    assert_eq!(snap.sources_included.len(), 1);
    assert_eq!(snap.sources_missing_or_unreadable.len(), 1);

    let report = evaluate_colab_pacing_snapshot(&snap, &ColabPacingConfig::default(), now);
    assert_eq!(report.pace_level, ColabPaceLevel::AtCap);
    assert!(!report.dispatch_recommended);
    assert_eq!(report.available_headroom_cu, None);
    assert!(report.used_cu > 0.0);
}

#[test]
fn evaluate_from_paths_overflowing_spend_saturates_and_holds_dispatch() {
    let dir = TempDir::new("colab-overflow-legacy");
    let a = dir.path().join("a.json");
    let b = dir.path().join("b.json");
    fs::write(&a, r#"{"spent":1e308,"active":null}"#).unwrap();
    fs::write(&b, r#"{"spent":1e308,"active":null}"#).unwrap();

    let now = utc("2026-12-07T23:26:00Z");
    let report = evaluate_colab_pacing_from_paths(Some(&[a, b]), now);
    assert_eq!(report.used_cu, f64::MAX);
    assert!(!report.commitment_coverage_complete);
    assert_eq!(report.pace_level, ColabPaceLevel::AtCap);
    assert!(!report.dispatch_recommended);
}

#[test]
fn budget_snapshot_rejects_negative_spend_malformed_periods_and_empty_paths() {
    let dir = TempDir::new("colab-invalid-ledgers");
    let empty = read_budget_snapshot(&[], "2026-12");
    assert!(!empty.coverage_complete);
    assert_eq!(empty.used_cu, 0.0);

    let cases = [
        ("neg.json", r#"{"period_id":"2026-12","spent":-0.01,"active":null}"#),
        ("m00.json", r#"{"period_id":"2026-00","spent":1.0,"active":null}"#),
        ("m13.json", r#"{"period_id":"2026-13","spent":1.0,"active":null}"#),
        ("short_m.json", r#"{"period_id":"2026-1","spent":1.0,"active":null}"#),
        ("short_y.json", r#"{"period_id":"26-12","spent":1.0,"active":null}"#),
        ("bad_json.json", r#"{"period_id":"2026-12","spent":1e999,"active":null}"#),
    ];
    let mut paths = Vec::new();
    for (name, body) in cases {
        let p = dir.path().join(name);
        fs::write(&p, body).unwrap();
        paths.push(p);
    }
    let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
    let snap = read_budget_snapshot(&refs, "2026-12");
    assert_eq!(snap.used_cu, 0.0);
    assert!(!snap.coverage_complete);
    assert!(snap.sources_included.is_empty());
    assert_eq!(snap.sources_missing_or_unreadable.len(), cases.len());
}

#[test]
fn monthly_cap_reached_handles_non_finite_and_zero_banked_fail_closed() {
    for bad_banked in [0.0, -10.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(monthly_cap_reached(0.0, 0.0, bad_banked), "{bad_banked}");
    }
    assert!(!monthly_cap_reached(97.99, 0.0, 100.0));
    assert!(monthly_cap_reached(97.99, 0.01, 100.0));
    assert!(monthly_cap_reached(f64::MAX, 0.0, f64::MAX));
    assert!(monthly_cap_reached(1e308, 1e308, 100.0));
}
