use super::*;
use crate::auto_policy::{AUTO_POLICY_FILE_NAME, AutoPolicy, AutoPolicyStore};
use crate::runner::{SessionService, StubAgentRunner};
use crate::threads::ThreadStore;
use std::sync::Arc;
#[path = "slot_refill_burn_parallel_tests.rs"]
mod burn_parallel;

/// The shared fixture, held the way a refill tick takes it.
fn normal() -> Arc<Value> {
    super::normal().into()
}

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
    assert_eq!(runner.recorded_runs().len(), 2); // A third stream must be read-only.
    let s = summary(&dir);
    assert_eq!(s["dispatch_status"], "launched");
    assert_eq!(s["min_active_streams"], 2);
    assert_eq!(s["effective_slots"], 3);
    assert_eq!(s["effective_target_slots"], 3);
    assert_eq!(s["resource_headroom_slots"], 1);
    assert_eq!(s["active_slots"], 2);
    assert_eq!(s["open_slots"], 1);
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

    // The pool steps down to one slot, but 86% RAM cannot start a build.
    rt.sample_cpu = || Some(20.0);
    super::super::tick(&mut rt, &normal(), Some(epoch_now()), || Some(0), Some(&svc), || Some(86.0)).unwrap();
    assert!(runner.recorded_runs().is_empty());
    assert_eq!(summary(&dir)["dispatch_status"], "ram_guard");
    assert_eq!(summary(&dir)["min_active_streams"], 3);
    assert_eq!(summary(&dir)["effective_slots"], 1);
    assert_eq!(summary(&dir)["resource_headroom_slots"], 0);
}

fn published(dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap()
}

fn service(dir: &Path) -> (SessionService, Arc<StubAgentRunner>) {
    let runner = Arc::new(StubAgentRunner::new());
    (SessionService::new(ThreadStore::open(dir).unwrap(), runner.clone()), runner)
}

#[test]
fn slot_refill_tick_samples_cpu_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static CALLS: AtomicUsize = AtomicUsize::new(0);

    let root = crate::storage::tests::temp_root("refill-cpu-once");
    let dir = root.join("daemon");
    seed_repos(&dir, 5);
    configure_refill(&dir, 2, None, None, Some(90));
    let (svc, runner) = service(&dir);
    let mut rt = SlotRefillRuntime::new(AutoPolicyStore::new(&dir));
    // A second reading in the same tick would close the CPU gate.
    rt.sample_cpu = || Some(if CALLS.fetch_add(1, Ordering::SeqCst) == 0 { 25.0 } else { 99.0 });

    super::super::tick(&mut rt, &normal(), Some(epoch_now()), || Some(0), Some(&svc), || Some(55.8)).unwrap();
    // Launches reach the mid-tick recheck and the refresh, which must not sample again.
    assert_eq!(runner.recorded_runs().len(), 2);
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(published(&dir)["snapshot"]["current_cpu_pct"], 25.0);
}

#[test]
fn slot_refill_cpu_spike_mid_tick_refreshes_the_published_plan() {
    let root = crate::storage::tests::temp_root("refill-cpu-spike");
    let dir = root.join("daemon");
    seed_repos(&dir, 5);
    configure_refill(&dir, 2, None, None, Some(90));
    let (svc, runner) = service(&dir);
    let telemetry = Arc::new(crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(40.0, 25.0));
    let mut rt = SlotRefillRuntime::new(AutoPolicyStore::new(&dir));
    rt.telemetry = Some(telemetry.clone());
    rt.sample_cpu = || panic!("cached telemetry must be used without resetting the CPU baseline");

    // RAM and occupancy stay the same, so only the CPU change can trigger the refresh.
    let mut ram_reads = 0;
    super::super::tick(&mut rt, &normal(), Some(epoch_now()), || Some(0), Some(&svc), || {
        ram_reads += 1;
        if ram_reads == 2 {
            telemetry.set_host_sample_for_test(40.0, 97.0);
        }
        Some(40.0)
    })
    .unwrap();
    assert!(ram_reads >= 2);
    assert!(runner.recorded_runs().is_empty());
    let doc = published(&dir);
    assert_eq!(doc["snapshot"]["current_cpu_pct"], 97.0);
    assert_eq!(doc["summary"]["cpu_pct"], 97.0);
    assert_eq!(doc["summary"]["effective_slots"], 0);
    assert_eq!(doc["summary"]["dispatch_status"], "cpu_guard");
}

#[test]
fn slot_refill_config_opt_out_disables_scaling_with_auto_adjust_on() {
    let root = crate::storage::tests::temp_root("refill-dyn-config-off");
    let dir = root.join("daemon");
    seed_repos(&dir, 5);
    configure_refill(&dir, 2, None, None, Some(90));
    let auto = AutoPolicy { auto_adjust_capabilities: true, ..AutoPolicy::default() };
    let auto_path = dir.join(AUTO_POLICY_FILE_NAME);
    fs::write(&auto_path, serde_json::to_vec(&auto).unwrap()).unwrap();
    let toggles = ToggleStore::new(&dir).load().unwrap();
    let enabled = |config: Value| effective_policy(&dir, &toggles, &config).unwrap().dynamic_scaling_enabled;
    let off = json!({"slot_refill":{"dynamic_scaling_enabled":false}});
    assert!(enabled(json!({})));
    assert!(enabled(json!({"slot_refill":{"dynamic_scaling_enabled":true}})));
    assert!(!enabled(off.clone()));

    fs::write(root.join("config.json"), off.to_string()).unwrap();
    let (svc, runner) = service(&dir);
    let mut rt = SlotRefillRuntime::new(AutoPolicyStore::new(&dir));
    rt.sample_cpu = || Some(20.0);
    super::super::tick(&mut rt, &normal(), Some(epoch_now()), || Some(0), Some(&svc), || Some(30.0)).unwrap();
    assert_eq!(runner.recorded_runs().len(), 2);
    assert_eq!(summary(&dir)["effective_slots"], 2);
    assert_eq!(published(&dir)["summary"]["dynamic_scaling_enabled"], false);

    fs::write(&auto_path, "{").unwrap();
    assert!(!enabled(json!({})), "an unreadable Auto Mode policy must not allow scale-up");
}

#[test]
fn slot_refill_summary_drops_cached_plan_when_capacity_settings_change() {
    let root = crate::storage::tests::temp_root("refill-summary-cache");
    let dir = root.join("daemon");
    crate::backlog::Ledger::open(&dir).unwrap();
    configure_refill(&dir, 2, None, None, Some(90));
    let config = root.join("config.json");
    fs::write(&config, "{}").unwrap();
    let mut rt = SlotRefillRuntime::new(AutoPolicyStore::new(&dir));
    rt.sample_cpu = || Some(20.0);
    super::super::tick(&mut rt, &normal(), Some(epoch_now()), || Some(0), None, || Some(30.0)).unwrap();
    let cached = || !summary(&dir)["effective_slots"].is_null();
    assert!(cached());

    fs::write(&config, r#"{"slot_refill":{"max_cpu_pct":70.0}}"#).unwrap();
    assert!(!cached());
    assert_eq!(summary(&dir)["max_cpu_pct"], 70.0);
    fs::write(&config, "{}").unwrap();
    assert!(cached());

    let auto_path = dir.join(AUTO_POLICY_FILE_NAME);
    let auto = AutoPolicy { auto_adjust_capabilities: false, ..AutoPolicy::default() };
    fs::write(&auto_path, serde_json::to_vec(&auto).unwrap()).unwrap();
    assert!(!cached());
    fs::remove_file(&auto_path).unwrap();
    assert!(cached());

    configure_refill(&dir, 2, None, Some(1), Some(90));
    assert!(!cached());
}

#[test]
fn slot_refill_expired_cached_cpu_is_not_revived_by_delayed_refill() {
    let root = crate::storage::tests::temp_root("refill-expired-cpu");
    let dir = root.join("daemon");
    seed_repos(&dir, 1);
    configure_refill(&dir, 2, None, None, Some(90));
    let (svc, runner) = service(&dir);
    let telemetry = Arc::new(crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(40.0, 50.0));
    let mut rt = SlotRefillRuntime::new(AutoPolicyStore::new(&dir));
    rt.telemetry = Some(Arc::clone(&telemetry));
    // Fallback sample_cpu must NOT revive an expired telemetry CPU reading.
    rt.sample_cpu = || Some(25.0);

    let mut calls = 0;
    super::super::tick(
        &mut rt,
        &normal(),
        Some(epoch_now()),
        || {
            calls += 1;
            if calls == 1 {
                // Planning already read cpu=50.0; expire it before delayed admission recheck.
                telemetry.expire_cpu_sample_for_test();
            }
            Some(0)
        },
        Some(&svc),
        || Some(40.0),
    )
    .unwrap();
    assert!(calls >= 2);
    assert!(runner.recorded_runs().is_empty());
    let s = summary(&dir);
    assert_eq!(s["dispatch_status"], "cpu_guard");
    assert!(s["cpu_pct"].is_null(), "expected expired CPU to stay null, got {s}");
}
