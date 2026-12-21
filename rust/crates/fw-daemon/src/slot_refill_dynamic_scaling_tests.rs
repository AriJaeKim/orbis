use super::*;
use crate::auto_policy::{AUTO_POLICY_FILE_NAME, AutoPolicy, AutoPolicyStore};
use crate::runner::{SessionService, StubAgentRunner};
use crate::threads::ThreadStore;
use std::sync::Arc;

fn seed_repos(dir: &Path, count: usize) {
    let mut ledger = crate::backlog::Ledger::open(dir).unwrap();
    for i in 0..count {
        let repo = format!("repo-{i}");
        ledger
            .upsert(&crate::backlog::Entry {
                repo: repo.clone(),
                worktree: Some(checkout(dir, &repo)),
                title: "Improve documentation".into(),
                branch: Some(format!("docs-{i}")),
                ..Default::default()
            })
            .unwrap();
    }
}

fn configure_refill(
    dir: &Path,
    min_active_streams: u32,
    max_active_streams: Option<u32>,
    max_concurrent_agents: Option<u32>,
    max_ram_pct: Option<u8>,
) {
    let patch = serde_json::from_value(json!({"engine_settings":{
        "disk_free_gb":50,"tailscale_enabled":false,"tailscale_hosts":"",
        "phone_https_bridge":false,"parallel_streams":null,
        "slot_refill":{
            "enabled":true,
            "min_active_streams":min_active_streams,
            "max_active_streams":max_active_streams,
            "max_ram_pct":max_ram_pct
        },
        "limits":{
            "max_concurrent_agents":max_concurrent_agents,
            "max_open_prs":null,
            "max_backlog_items":null
        }
    }}))
    .unwrap();
    ToggleStore::new(dir).apply_patch(&patch, 123).unwrap();
}

#[test]
fn slot_refill_scales_up_on_low_ram_and_cpu_and_exposes_effective_slots() {
    let root = crate::storage::tests::temp_root("refill-dyn-up");
    let dir = root.join("daemon");
    seed_repos(&dir, 5);
    configure_refill(&dir, 2, None, None, Some(90));

    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let mut rt = SlotRefillRuntime::new(AutoPolicyStore::new(&dir));
    rt.sample_cpu = || Some(25.0);

    // RAM 55.8% vs 90% (+1) and CPU 25% vs 85% (+3) -> effective_slots = 3 (base 2 + 1 headroom)
    assert_eq!(
        super::super::tick(&mut rt, &normal(), Some(epoch_now()), || Some(0), Some(&svc), || Some(55.8)).unwrap(),
        Outcome::Published
    );
    assert_eq!(runner.recorded_runs().len(), 3);
    let s = summary(&dir);
    assert_eq!(s["dispatch_status"], "launched");
    assert_eq!(s["min_active_streams"], 2);
    assert_eq!(s["effective_slots"], 3);
    assert_eq!(s["effective_target_slots"], 3);
    assert_eq!(s["resource_headroom_slots"], 1);
    assert_eq!(s["active_slots"], 3);
    assert_eq!(s["open_slots"], 0);
}

#[test]
fn slot_refill_dynamic_scaling_respects_hard_caps_and_auto_adjust_toggle() {
    let root = crate::storage::tests::temp_root("refill-dyn-caps");
    let dir = root.join("daemon");
    seed_repos(&dir, 5);
    // Explicit max_active_streams=2 must prevent scale-up even at 30% RAM / 20% CPU.
    configure_refill(&dir, 2, Some(2), None, Some(90));

    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let mut rt = SlotRefillRuntime::new(AutoPolicyStore::new(&dir));
    rt.sample_cpu = || Some(20.0);

    super::super::tick(&mut rt, &normal(), Some(epoch_now()), || Some(0), Some(&svc), || Some(30.0)).unwrap();
    assert_eq!(runner.recorded_runs().len(), 2);
    assert_eq!(summary(&dir)["effective_slots"], 2);
    assert_eq!(summary(&dir)["resource_headroom_slots"], 0);

    // Removing max_active_streams while auto_adjust_capabilities=false still holds at base 2.
    let root2 = crate::storage::tests::temp_root("refill-dyn-toggle");
    let dir2 = root2.join("daemon");
    seed_repos(&dir2, 5);
    configure_refill(&dir2, 2, None, None, Some(90));
    let auto_pol = AutoPolicy {
        auto_adjust_capabilities: false,
        ..AutoPolicy::default()
    };
    fs::write(dir2.join(AUTO_POLICY_FILE_NAME), serde_json::to_vec(&auto_pol).unwrap()).unwrap();

    let runner2 = Arc::new(StubAgentRunner::new());
    let svc2 = SessionService::new(ThreadStore::open(&dir2).unwrap(), runner2.clone());
    let mut rt2 = SlotRefillRuntime::new(AutoPolicyStore::new(&dir2));
    rt2.sample_cpu = || Some(20.0);
    super::super::tick(&mut rt2, &normal(), Some(epoch_now()), || Some(0), Some(&svc2), || Some(30.0)).unwrap();
    assert_eq!(runner2.recorded_runs().len(), 2);
    assert_eq!(summary(&dir2)["effective_slots"], 2);
    assert_eq!(summary(&dir2)["resource_headroom_slots"], 0);
}

#[test]
fn slot_refill_steps_down_near_ram_or_cpu_cap_and_guards_over_cpu() {
    let root = crate::storage::tests::temp_root("refill-dyn-pressure");
    let dir = root.join("daemon");
    seed_repos(&dir, 4);
    configure_refill(&dir, 3, None, None, Some(90));

    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let mut rt = SlotRefillRuntime::new(AutoPolicyStore::new(&dir));

    // CPU at gate (85%) -> cpu_guard, launches 0
    rt.sample_cpu = || Some(85.0);
    super::super::tick(&mut rt, &normal(), Some(epoch_now()), || Some(0), Some(&svc), || Some(30.0)).unwrap();
    assert_eq!(summary(&dir)["dispatch_status"], "cpu_guard");
    assert_eq!(summary(&dir)["effective_slots"], 0);
    assert!(runner.recorded_runs().is_empty());

    // RAM at 86% vs 90% (4% headroom) with base 3 -> steps down to 1 slot
    rt.sample_cpu = || Some(20.0);
    super::super::tick(&mut rt, &normal(), Some(epoch_now()), || Some(0), Some(&svc), || Some(86.0)).unwrap();
    assert_eq!(runner.recorded_runs().len(), 1);
    assert_eq!(summary(&dir)["min_active_streams"], 3);
    assert_eq!(summary(&dir)["effective_slots"], 1);
    assert_eq!(summary(&dir)["resource_headroom_slots"], 0);
}
