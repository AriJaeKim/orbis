use super::*;
use crate::storage::tests::TempDir;

#[test]
fn every_canonical_sqlite_store_has_an_owner_dispatcher() {
    let temp = TempDir::new("orbis-dbm-cov");
    let dir = temp.path();
    for spec in crate::store_registry::active_stores()
        .filter(|s| s.authority == crate::store_registry::Authority::CanonicalSqlite)
    {
        let found = dispatch_canonical_store(dir, spec.id);
        assert_eq!(found, Some(StoreOutcome::SkippedMissing), "no dispatcher for {}", spec.id);
    }
}

#[test]
fn analytics_maintenance_prunes_only_expired_rows() {
    use crate::analytics_sqlite::{AnalyticsStore, HostSampleFact};
    let dir = TempDir::new("analytics-retention");
    let store = AnalyticsStore::for_state_dir(dir.path());
    let now = chrono::Utc::now().timestamp_millis();
    for ts_ms in [0, now] {
        store.record_host_sample(&HostSampleFact {
            ts_ms, node: "test".into(), ram_pct: 20., cpu_pct: 25., weight_bp: 100,
            heavy_jobs_cnt: 0, guard_breached: false, peer_idle: false,
        }).unwrap();
    }
    assert!(matches!(dispatch_canonical_store(dir.path(), "analytics"), Some(StoreOutcome::Maintained(_))));
    let remaining = store.with_ro(|conn| Ok(conn.query_row(
        "SELECT count(*), min(hour_ms) FROM host_balance_1h", [],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
    )?)).unwrap().unwrap();
    assert_eq!(remaining.0, 1);
    assert!(remaining.1 > 0);
}
