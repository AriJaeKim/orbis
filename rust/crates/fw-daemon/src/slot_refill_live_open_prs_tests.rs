use super::*;

#[test]
fn slot_refill_open_prs_cap_fails_closed_on_unavailable_or_truncated_snapshot() {
    use crate::live_routes::{MergedPrsSnapshot, OpenPrsSnapshot, PrSnapshotBackend, PrSnapshots};
    use crate::runner::{SessionService, StubAgentRunner};
    use crate::threads::ThreadStore;
    use std::sync::Arc;

    struct StubPrBackend(OpenPrsSnapshot);
    impl PrSnapshotBackend for StubPrBackend {
        fn pr_snapshot(
            &self,
            _daemon_dir: Option<&Path>,
            _now: chrono::DateTime<chrono::Utc>,
            _force_refresh: bool,
        ) -> PrSnapshots {
            PrSnapshots {
                open_prs: self.0.clone(),
                merged_prs: MergedPrsSnapshot::unavailable(),
            }
        }
    }

    let root = crate::storage::tests::temp_root("refill-open-prs-cap");
    let dir = root.join("daemon");
    let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
    ledger
        .upsert(&crate::backlog::Entry {
            repo: "repo".into(),
            worktree: Some(checkout(&dir, "repo")),
            title: "task".into(),
            branch: Some("queue".into()),
            ..Default::default()
        })
        .unwrap();
    let patch = serde_json::from_value(json!({"engine_settings":{
        "disk_free_gb":50,"tailscale_enabled":false,"tailscale_hosts":"",
        "phone_https_bridge":false,"parallel_streams":null,
        "slot_refill":{"enabled":true,"min_active_streams":2},
        "limits":{"max_concurrent_agents":null,"max_open_prs":30,"max_backlog_items":null}
    }}))
    .unwrap();
    ToggleStore::new(&dir).apply_patch(&patch, 123).unwrap();

    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let store = crate::auto_policy::AutoPolicyStore::new(&dir);

    // 1. No PR snapshot backend configured -> unavailable -> fail closed.
    let mut rt = SlotRefillRuntime::new(store);
    assert_eq!(
        super::super::tick(&mut rt, &normal().into(), Some(epoch_now()), || Some(0), Some(&svc), || Some(40.)).unwrap(),
        Outcome::Published
    );
    assert_eq!(summary(&dir)["planned_refills"], 0);
    assert!(runner.recorded_runs().is_empty());

    // 2. Backend returns unavailable snapshot -> fail closed.
    rt.pr_snapshot = Some(Arc::new(StubPrBackend(OpenPrsSnapshot::unavailable())));
    assert_eq!(
        super::super::tick(&mut rt, &normal().into(), Some(epoch_now()), || Some(0), Some(&svc), || Some(40.)).unwrap(),
        Outcome::Published
    );
    assert_eq!(summary(&dir)["planned_refills"], 0);
    assert!(runner.recorded_runs().is_empty());

    // 3. Backend returns truncated (>64) snapshot where count != items.len() -> fail closed.
    rt.pr_snapshot = Some(Arc::new(StubPrBackend(OpenPrsSnapshot {
        ok: true,
        items: Vec::new(),
        count: Some(65),
        fetched_at: Some(chrono::Utc::now().to_rfc3339()),
    })));
    assert_eq!(
        super::super::tick(&mut rt, &normal().into(), Some(epoch_now()), || Some(0), Some(&svc), || Some(40.)).unwrap(),
        Outcome::Published
    );
    assert_eq!(summary(&dir)["planned_refills"], 0);
    assert!(runner.recorded_runs().is_empty());

    // 4. Fresh, non-truncated snapshot below cap -> refills proceed.
    rt.pr_snapshot = Some(Arc::new(StubPrBackend(OpenPrsSnapshot {
        ok: true,
        items: Vec::new(),
        count: Some(0),
        fetched_at: Some(chrono::Utc::now().to_rfc3339()),
    })));
    assert_eq!(
        super::super::tick(&mut rt, &normal().into(), Some(epoch_now()), || Some(0), Some(&svc), || Some(40.)).unwrap(),
        Outcome::Published
    );
    assert_eq!(summary(&dir)["launched"], 1);
    assert_eq!(runner.recorded_runs().len(), 1);
}

#[test]
fn effective_policy_combines_config_and_engine_max_open_prs() {
    let make_toggles = |max_open_prs: Option<u32>| -> ToggleState {
        let mut t = ToggleState::default();
        let engine = serde_json::from_value(json!({
            "disk_free_gb": 50,
            "tailscale_enabled": false,
            "tailscale_hosts": "",
            "phone_https_bridge": false,
            "parallel_streams": null,
            "slot_refill": {"enabled": true, "min_active_streams": 1},
            "limits": {
                "max_concurrent_agents": null,
                "max_open_prs": max_open_prs,
                "max_backlog_items": null
            }
        }))
        .unwrap();
        t.engine_settings = Some(engine);
        t
    };

    let dir = crate::storage::tests::temp_root("refill-open-prs-policy");
    let cfg_10 = json!({"slot_refill": {"max_open_prs": 10}});
    assert_eq!(effective_policy(&dir, &make_toggles(Some(5)), &cfg_10).unwrap().max_open_prs, Some(5));
    assert_eq!(effective_policy(&dir, &make_toggles(Some(20)), &cfg_10).unwrap().max_open_prs, Some(10));
    assert_eq!(effective_policy(&dir, &make_toggles(None), &cfg_10).unwrap().max_open_prs, Some(10));
    assert_eq!(effective_policy(&dir, &make_toggles(Some(7)), &json!({})).unwrap().max_open_prs, Some(7));
    assert_eq!(effective_policy(&dir, &make_toggles(None), &json!({})).unwrap().max_open_prs, None);
}
