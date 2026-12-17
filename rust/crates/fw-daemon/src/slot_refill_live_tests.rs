use super::*;

fn tick(
    dir: &Path,
    status: &Value,
    observed: Option<f64>,
    prompts: impl FnMut() -> Option<usize>,
    sessions: Option<&crate::runner::SessionService>,
    ram: impl FnMut() -> Option<f64>,
) -> io::Result<Outcome> {
    super::tick(&mut SlotRefillRuntime::new(crate::auto_policy::AutoPolicyStore::new(dir)), status, observed, prompts, sessions, ram)
}

#[path = "slot_refill_admission_tests.rs"]
mod admission;
#[path = "slot_refill_worktree_tests.rs"]
mod worktree;
fn normal() -> Value {
    json!({"provider_pacing_modes":{"codex":"normal"}, "meters":{"codex":{
        "as_of":chrono::Utc::now().to_rfc3339(), "ok":true,"stale":false,
        "five_hour":{"pct":20.0},"weekly":{"pct":35.0}
    }}})
}

#[test]
fn slot_refill_burn_floor_is_reserved_for_burn_candidates() {
    let t = ToggleState::default();
    let policy = SlotRefillPolicy {
        enabled: true, target_slots_per_pool: 1, burn_mode_floor: 2, ..Default::default()
    };
    let snapshot: SlotSnapshot = serde_json::from_value(json!({
        "active_slots_per_pool":{"local":0}, "active_slots_per_host":{"local":0},
        "active_heavy_local":0, "current_ram_pct":40, "provider_gates":{},
        "burn_mode_providers":["burn"], "active_conflict_keys":[]
    })).unwrap();
    let mut launched = Vec::new();
    for provider in ["normal", "normal", "burn"] {
        let cap = candidate_capacity(&t, &policy, &snapshot, provider);
        if crate::engine_limits_gate::admit_refill(&policy, cap, Some(launched.len()), Some(40.)).is_ok() {
            launched.push(provider);
        }
    }
    assert_eq!(launched, ["normal", "burn"]);
}

#[test]
fn slot_refill_evaluates_pinned_model_with_its_own_effort() {
    let dir = crate::storage::tests::temp_root("refill-pin").join("daemon");
    fs::create_dir_all(&dir).unwrap();
    set(&dir, true);
    let mut t = ToggleStore::new(&dir).load().unwrap();
    t.default_schedule_provider = Some("codex".into());
    let status = normal();
    for (model, expected) in [
        ("gpt-6.3-astra", Some(crate::dispatch_eval::EffortLevel::High)),
        ("claude-opus-5-5", None),
        ("unknown-model", None),
    ] {
        t.default_schedule_model = Some(model.into());
        let mut routes = Routes::new(&dir, &t, &status, None);
        let snapshot = local(&dir, &t, &json!({}), &status, Some(0), Some(40.), None, &mut routes).unwrap().snapshot;
        let provider = routes.select("id", "Improve documentation", String::new(), Default::default(), &snapshot);
        assert_eq!(provider.as_deref(), expected.map(|_| "codex"));
        assert_eq!(routes.selected.get("id").map(|r| (r.model.as_str(), r.effort)), expected.map(|e| (model, Some(e))));
    }
}

fn checkout(dir: &Path, name: &str) -> String {
    let root = dir.parent().unwrap().join(name);
    assert!(std::process::Command::new("git").args(["init", "-q"]).arg(&root).status().unwrap().success());
    root.to_string_lossy().into_owned()
}

#[test]
fn missing_gate_and_failed_or_stale_polls_do_not_grant_capacity() {
    let dir = crate::storage::tests::temp_root("refill-age").join("daemon");
    fs::create_dir_all(&dir).unwrap();
    set(&dir, true);
    assert_eq!(
        pacing_gate(&json!({}), &normal(), "codex"),
        ProviderGateDecision::Hold
    );
    let run =
        |status: &Value, at| tick(&dir, status, at, || Some(0), None, || Some(40.)).unwrap();
    let now = epoch_now();
    assert_eq!(run(&json!({}), Some(now)), Outcome::Published);
    let doc: Value = serde_json::from_slice(&fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap();
    assert_eq!(doc["snapshot"]["provider_gates"]["codex"], "hold");
    let measured = now - MAX_INPUT_AGE_S / 2.0;
    assert_eq!(run(&normal(), Some(measured)), Outcome::Published);
    let doc: Value = serde_json::from_slice(&fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap();
    assert_eq!(doc["observed_at"], measured.floor() as u64);
    let mut failed = normal();
    failed["error"] = json!("poll failed");
    for (status, at) in [
        (normal(), Some(now - MAX_INPUT_AGE_S - 1.0)),
        (failed, Some(now)),
        (normal(), None),
    ] {
        assert_eq!(run(&status, at), Outcome::Cleared);
        assert!(!dir.join(OUTPUT_FILE).exists());
    }
    fs::write(
        dir.parent().unwrap().join("config.json"),
        r#"{"slot_refill":{"max_ram_pct":"60"}}"#,
    )
    .unwrap();
    assert_eq!(run(&normal(), Some(now)), Outcome::Cleared);
}

fn set(dir: &Path, enabled: bool) {
    let patch = serde_json::from_value(json!({"engine_settings":{
        "disk_free_gb":50,"tailscale_enabled":false,"tailscale_hosts":"",
        "phone_https_bridge":false,"parallel_streams":null,
        "slot_refill":{"enabled":enabled,"min_active_streams":2},
        "limits":{"max_concurrent_agents":null,"max_open_prs":null,"max_backlog_items":null}
    }}))
    .unwrap();
    ToggleStore::new(dir).apply_patch(&patch, 123).unwrap();
}

#[test]
fn slot_refill_auto_uses_worker_model_and_respects_off_and_quota() {
    use crate::runner::{SessionService, StubAgentRunner};
    use crate::threads::ThreadStore;
    use std::sync::Arc;
    let dir = crate::storage::tests::temp_root("refill-auto").join("daemon");
    let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
    ledger.upsert(&crate::backlog::Entry {
        repo: "sample".into(), title: "Improve documentation".into(),
        worktree: Some(checkout(&dir, "sample")), branch: Some("docs".into()),
        ..Default::default()
    }).unwrap();
    set(&dir, true);
    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let run = |enabled, pct| {
        let patch = serde_json::from_value(json!({
            "default_schedule_provider":"auto",
            "auto_delegation":{"enabled":enabled, "mode":if enabled {"smart"} else {"off"}}
        })).unwrap();
        ToggleStore::new(&dir).apply_patch(&patch, 456).unwrap();
        let status = json!({"meters":{"claude":{"ok":true,"stale":false,
            "as_of":chrono::Utc::now().to_rfc3339(), "five_hour":{"pct":pct},"seven_day":{"pct":15.0}}}});
        tick(&dir, &status, Some(epoch_now()), || Some(0), Some(&svc), || Some(40.)).unwrap();
    };
    run(false, 5.0);
    run(true, 90.0);
    assert!(runner.recorded_runs().is_empty());
    run(true, 5.0);
    let runs = runner.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].provider.as_str(), "claude");
    assert!(runs[0].model.starts_with("claude-"));
    runner.finish_failure(&runs[0].run_id, "worker exited with code 1").unwrap();
    run(true, 5.0);
    run(true, 5.0);
    assert_eq!(runner.recorded_runs().len(), 1, "terminal failure must back off");
}

#[test]
fn slot_refill_shared_delegate_and_reset_item_still_consume_capacity() {
    use crate::runner::{SessionService, StubAgentRunner};
    use crate::threads::ThreadStore;
    use std::sync::Arc;
    let dir = crate::storage::tests::temp_root("refill-shared").join("daemon");
    let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
    let mut entry = crate::backlog::Entry {
        repo: "shared".into(),
        worktree: Some(checkout(&dir,"shared")),
        title: "task".into(),
        branch: Some("queue".into()),
        ..Default::default()
    };
    let id = ledger.upsert(&entry).unwrap();
    set(&dir, true);
    let service = |runner| SessionService::new(ThreadStore::open(&dir).unwrap(), runner);
    let dev_runner = Arc::new(StubAgentRunner::new());
    let dev = service(dev_runner.clone());
    let runner = Arc::new(StubAgentRunner::new());
    let primary = service(runner.clone());
    let run = |svc, prompts| {
        tick(
            &dir,
            &normal(),
            Some(epoch_now()),
            || Some(prompts),
            Some(svc),
            || Some(40.),
        )
        .unwrap()
    };
    run(&dev, 0);
    assert_eq!(dev_runner.recorded_runs().len(), 1);
    entry.status = Some("todo".into());
    assert_eq!(ledger.upsert(&entry).unwrap(), id);
    run(&primary, 1);
    assert_eq!(summary(&dir)["active_slots"], 2);
    assert_eq!(summary(&dir)["open_slots"], 0);
    run(&primary, 0);
    assert_eq!(summary(&dir)["open_slots"], 1);
    assert_eq!(summary(&dir)["launched"], 0);
    assert!(runner.recorded_runs().is_empty());
    run(&dev, 0);
    assert_eq!(summary(&dir)["active_slots"], 1);
    assert_eq!(dev_runner.recorded_runs().len(), 1);
}

#[test]
fn slot_refill_skips_nested_workspace_conflict_for_last_slot() {
    use crate::runner::{SessionService, StubAgentRunner};
    use crate::threads::ThreadStore;
    use std::sync::Arc;
    let root = crate::storage::tests::temp_root("refill-nested");
    let dir = root.join("daemon");
    let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
    let mut enqueue = |repo: &str, priority: &str, status: &str, path: Option<&str>| {
        ledger
            .upsert(&crate::backlog::Entry {
                repo: repo.into(),
                title: repo.into(),
                branch: Some("queue".into()),
                priority: Some(priority.into()),
                status: Some(status.into()),
                worktree: path.map(|p| root.join(p).to_string_lossy().into_owned()),
                ..Default::default()
            })
            .unwrap()
    };
    enqueue("busy", "P0", "in_progress", Some("workspace"));
    enqueue("busy-alias", "P0", "in_progress", Some("Other-Checkout"));
    // The planner folds case on every platform. The claim also rejects nested paths.
    for i in 0..MAX_CANDIDATES {
        let path = if i % 2 == 0 { "workspace/child" } else { "other-checkout" };
        enqueue(&format!("blocked-{i}"), "P0", "todo", Some(path));
    }
    enqueue("absent", "P0", "todo", None);
    enqueue("missing", "P0", "todo", Some("missing"));
    fs::create_dir_all(root.join("plain")).unwrap();
    enqueue("plain", "P0", "todo", Some("plain"));
    checkout(&dir, "workspace/child");
    checkout(&dir, "other-checkout");
    checkout(&dir, "free");
    let free = enqueue("free", "P1", "todo", Some("free"));
    set(&dir, true);
    let t = ToggleStore::new(&dir).load().unwrap();
    let status = normal();
    let mut routes = Routes::new(&dir, &t, &status, None);
    let input = local(&dir, &t, &json!({}), &status, Some(1), Some(40.), None, &mut routes).unwrap();
    assert_eq!(input.candidates.len(), 1);
    assert_eq!(input.candidates[0].task_id, free);
    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    tick(
        &dir,
        &normal(),
        Some(epoch_now()),
        || Some(1),
        Some(&svc),
        || Some(40.),
    )
    .unwrap();
    let runs = runner.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(svc.list_threads().unwrap().iter().filter(|t| t.title.starts_with("Backlog ")).count(), 1);
    assert_eq!(
        svc.get_thread(&runs[0].parent_thread_id).unwrap().title,
        format!("Backlog {free}")
    );
}

#[test]
fn slot_refill_toggle_drives_backlog_hook_and_clear() {
    let root = crate::storage::tests::temp_root("refill-live");
    let dir = root.join("daemon");
    let mut db = crate::backlog::Ledger::open(&dir).unwrap();
    let id = db
        .upsert(&crate::backlog::Entry {
            repo: "repo".into(),
            worktree: Some(checkout(&dir,"repo")),
            title: "private title".into(),
            branch: Some("queue".into()),
            ..Default::default()
        })
        .unwrap();
    set(&dir, true);
    let run =
        |n, ram| tick(&dir, &normal(), Some(epoch_now()), || Some(n), None, || ram).unwrap();
    assert_eq!(run(1, Some(40.)), Outcome::Published);
    let s = summary(&dir);
    assert_eq!(s["source"], "daemon_live");
    assert_eq!(s["dispatch_status"], "executor_unavailable");
    assert_eq!(s["active_slots"], 1);
    assert_eq!(s["open_slots"], 1);
    assert_eq!(s["planned_refills"], 1);
    assert!(
        fw_hooks::auto_refill::advisory(&root)
            .unwrap()
            .to_string()
            .contains(&id)
    );
    let status =
        json!({"provider_pacing_modes":{"openai":"slow","claude":"hold","gemini":"normal"}});
    tick(
        &dir,
        &status,
        Some(epoch_now()),
        || Some(1),
        None,
        || Some(42.5),
    )
    .unwrap();
    let published: Value =
        serde_json::from_slice(&fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap();
    let snapshot: SlotSnapshot = serde_json::from_value(published["snapshot"].clone()).unwrap();
    assert_eq!(snapshot.current_ram_pct, Some(42.5));
    assert_eq!(
        snapshot.provider_gates["codex"],
        ProviderGateDecision::StepDown
    );
    assert_eq!(
        snapshot.provider_gates["claude"],
        ProviderGateDecision::Hold
    );
    assert_eq!(
        snapshot.provider_gates["gemini"],
        ProviderGateDecision::Allow
    );
    assert_eq!(published["candidates"], json!([]), "no fresh eligible meter");
    assert!(fw_hooks::auto_refill::advisory(&root).is_none());
    let status = json!({"meters":{"openai":{"hold":true}}});
    tick(
        &dir,
        &status,
        Some(epoch_now()),
        || Some(1),
        None,
        || Some(40.),
    )
    .unwrap();
    assert_eq!(summary(&dir)["planned_refills"], 0);
    for mode in ["hold", "slow"] {
        let status = json!({"provider_pacing_modes":{"codex":mode}});
        tick(
            &dir,
            &status,
            Some(epoch_now()),
            || Some(1),
            None,
            || Some(40.),
        )
        .unwrap();
        assert_eq!(summary(&dir)["planned_refills"], 0);
    }
    for (n, ram) in [(2, Some(40.)), (1, None), (1, Some(95.))] {
        run(n, ram);
        assert_eq!(summary(&dir)["planned_refills"], 0);
    }
    fs::write(
        root.join("config.json"),
        r#"{"slot_refill":{"enabled":true}}"#,
    )
    .unwrap();
    set(&dir, false);
    assert_eq!(run(1, None), Outcome::Cleared);
    assert!(!dir.join(OUTPUT_FILE).exists());
    assert_eq!(summary(&dir)["source"], "disabled");
}

#[test]
fn slot_refill_dispatch_rechecks_normal_capacity_after_claim_sample() {
    use crate::runner::{SessionService, StubAgentRunner};
    use crate::threads::{MAIN_CONSOLE_THREAD_ID, NewDelegate, ThreadStore};
    use std::sync::Arc;

    let dir = crate::storage::tests::temp_root("refill-race").join("daemon");
    let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
    let id = ledger.upsert(&crate::backlog::Entry {
        repo: "repo".into(),
        worktree: Some(checkout(&dir, "repo")),
        title: "task".into(),
        branch: Some("queue".into()),
        ..Default::default()
    }).unwrap();
    set(&dir, true); // Two normal slots, one occupied by a prompt.
    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let peer = ThreadStore::open(&dir).unwrap();
    // A prompt takes the final slot after the claim, with no delegate change.
    for (last, expected) in [(Some(2), "stream_limit"), (None, "occupancy_unavailable")] {
        let mut samples = [Some(1), Some(1), last].into_iter();
        tick(&dir, &normal(), Some(epoch_now()), || {
            let n = samples.next().unwrap();
            if samples.len() == 0 {
                assert!(svc.thread_store().try_lock().is_err());
            }
            n
        }, Some(&svc), || Some(40.)).unwrap();
        assert_eq!(summary(&dir)["dispatch_status"], expected);
        assert!(runner.recorded_runs().is_empty());
        assert_eq!(svc.list_threads().unwrap().iter().filter(|t| t.title == format!("Backlog {id}")).count(), 0);
    }
    let mut samples = 0;
    tick(&dir, &normal(), Some(epoch_now()), || {
        samples += 1;
        if samples == 2 {
            // The claim has already counted delegates. A peer takes the last slot.
            peer.create_delegate(NewDelegate {
                id: Some("peer".into()),
                parent_thread_id: MAIN_CONSOLE_THREAD_ID.into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                worktree: None,
            }, chrono::Utc::now()).unwrap();
        }
        Some(1)
    }, Some(&svc), || Some(40.)).unwrap();
    assert!(peer.get_delegate("peer").is_ok());
    assert!(runner.recorded_runs().is_empty());
    assert_eq!(svc.refill_delegate_count(None), Some(1));
    let db = Connection::open(dir.join("backlog.sqlite3")).unwrap();
    let status: String = db.query_row("SELECT status FROM backlog_items WHERE id=?", [&id],
        |r| r.get(0)).unwrap();
    assert_eq!(status, "todo");
    assert!(svc.list_threads().unwrap().iter().all(|t| t.title != format!("Backlog {id}")));
}

#[test]
fn slot_refill_caps_burn_and_stops_claims_when_ram_rises() {
    use crate::runner::{SessionService, StubAgentRunner};
    use crate::threads::ThreadStore;
    use std::sync::Arc;
    let root = crate::storage::tests::temp_root("refill-ceilings");
    let dir = root.join("daemon");
    let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
    for repo in ["one", "two", "three"] {
        ledger
            .upsert(&crate::backlog::Entry {
                repo: repo.into(),
                worktree: Some(checkout(&dir,repo)),
                title: repo.into(),
                branch: Some("queue".into()),
                ..Default::default()
            })
            .unwrap();
    }
    fs::write(
        root.join("config.json"),
        r#"{"slot_refill":{"burn_mode_floor":4}}"#,
    )
    .unwrap();
    set(&dir, true);
    let store = ToggleStore::new(&dir);
    let mut engine = json!(store.load().unwrap().engine_settings);
    engine["slot_refill"] =
        json!({"enabled":true,"min_active_streams":1,"max_active_streams":2,"max_ram_pct":75});
    let patch = serde_json::from_value(json!({"engine_settings":engine})).unwrap();
    store.apply_patch(&patch, 456).unwrap();
    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let mut status = normal();
    status["provider_pacing_modes"]["codex"] = json!("burn");
    let run = |samples: &[f64]| {
        let mut samples = samples.iter().copied();
        tick(
            &dir,
            &status,
            Some(epoch_now()),
            || Some(0),
            Some(&svc),
            || samples.next(),
        )
        .unwrap();
        summary(&dir)
    };
    let mut prompts = [0, 2].into_iter();
    tick(
        &dir,
        &status,
        Some(epoch_now()),
        || prompts.next(),
        Some(&svc),
        || Some(74.0),
    )
    .unwrap();
    assert_eq!(summary(&dir)["dispatch_status"], "stream_limit");
    assert_eq!(summary(&dir)["active_slots"], 2);
    assert!(fw_hooks::auto_refill::advisory(&root).is_none());
    assert_eq!(run(&[75.0])["dispatch_status"], "ram_guard");
    assert_eq!(run(&[74.0])["dispatch_status"], "ram_guard");
    assert!(runner.recorded_runs().is_empty());
    let result = run(&[74.0, 74.0, 75.0]);
    assert_eq!(result["planned_refills"], 2);
    assert_eq!(result["launched"], 1);
    assert_eq!(result["dispatch_status"], "ram_guard");
    assert!(fw_hooks::auto_refill::advisory(&root).is_none());
    assert_eq!(run(&[74.0, 74.0])["launched"], 1);
    assert_eq!(run(&[74.0])["open_slots"], 0);
    assert_eq!(runner.recorded_runs().len(), 2);
    assert!(fw_hooks::auto_refill::advisory(&root).is_none());
}

#[test]
fn slot_refill_idle_daemon_claims_once_and_recovers_failed_start() {
    use crate::runner::{SessionService, StubAgentRunner, StubBehavior};
    use crate::threads::{DelegateState, ThreadStore};
    use std::sync::Arc;
    let root = crate::storage::tests::temp_root("refill-idle");
    let dir = root.join("daemon");
    let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
    let id = ledger
        .upsert(&crate::backlog::Entry {
            repo: "repo".into(),
            worktree: Some(checkout(&dir,"repo")),
            title: "task".into(),
            branch: Some("queue".into()),
            ..Default::default()
        })
        .unwrap();
    set(&dir, true);

    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let run = |n, ram| {
        tick(
            &dir,
            &normal(),
            Some(epoch_now()),
            || n,
            Some(&svc),
            || Some(ram),
        )
        .unwrap()
    };
    let db = Connection::open(dir.join("backlog.sqlite3")).unwrap();
    let status = || {
        db.query_row("SELECT status FROM backlog_items WHERE id=?", [&id], |r| {
            r.get::<_, String>(0)
        })
        .unwrap()
    };
    let events = |kind: &str| {
        db.query_row(
            "SELECT count(*) FROM backlog_events WHERE item_id=? AND event_kind=?",
            [&id, kind],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    tick(
        &dir,
        &normal(),
        Some(epoch_now()),
        || prompt_count(None),
        None,
        || Some(40.),
    )
    .unwrap();
    assert_eq!(summary(&dir)["dispatch_status"], "occupancy_unavailable");
    run(prompt_count(None), 40.);
    assert_eq!(summary(&dir)["launched"], 0);
    assert!(runner.recorded_runs().is_empty());
    assert!(summary(&dir)["active_slots"].is_null());
    assert_eq!(summary(&dir)["dispatch_status"], "occupancy_unavailable");
    run(Some(0), 90.);
    assert_eq!(events("auto_refill_claimed"), 0);
    assert!(runner.recorded_runs().is_empty());
    run(Some(0), 40.);
    assert_eq!(summary(&dir)["dispatch_status"], "launched");
    let published: Value =
        serde_json::from_slice(&fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap();
    assert_eq!(published["snapshot"]["active_slots_per_pool"]["local"], 1);
    assert_eq!(published["snapshot"]["active_slots_per_host"]["local"], 1);
    assert_eq!(published["candidates"], json!([]));
    assert_eq!(status(), "in_progress");
    assert_eq!(events("auto_refill_claimed"), 1);
    let runs = runner.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].state, DelegateState::Working);
    assert_eq!(
        svc.get_thread(&runs[0].parent_thread_id).unwrap().title,
        format!("Backlog {id}")
    );
    ledger
        .upsert(&crate::backlog::Entry {
            repo: "repo".into(),
            worktree: Some(checkout(&dir,"repo")),
            title: "conflict".into(),
            branch: Some("other".into()),
            ..Default::default()
        })
        .unwrap();
    run(Some(0), 40.);
    assert_eq!(runner.recorded_runs().len(), 1);
    assert_eq!(events("auto_refill_claimed"), 1);
    runner.set_behavior(StubBehavior::FailStart {
        message: "offline".into(),
    });
    let other = ledger
        .upsert(&crate::backlog::Entry {
            repo: "second".into(),
            worktree: Some(checkout(&dir,"second")),
            title: "failure".into(),
            branch: Some("other".into()),
            priority: Some("P0".into()),
            ..Default::default()
        })
        .unwrap();
    run(Some(0), 40.);
    assert_eq!(summary(&dir)["dispatch_status"], "launch_failed");
    assert_eq!(
        db.query_row(
            "SELECT status FROM backlog_items WHERE id=?",
            [&other],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "todo"
    );
    run(Some(0), 40.);
    let attempts: i64 = db.query_row(
        "SELECT count(*) FROM backlog_events WHERE item_id=? AND event_kind='auto_refill_claimed'",
        [&other], |r| r.get(0)
    ).unwrap();
    assert_eq!(attempts, 1, "failed startup must back off");
}

#[test]
fn slot_refill_allows_live_healthy_meter_and_enforces_caps_and_staleness() {
    use crate::runner::{SessionService, StubAgentRunner};
    use crate::threads::ThreadStore;
    use std::sync::Arc;

    let healthy = json!({
        "meters": {
            "codex": {
                "ok": true,
                "as_of": chrono::Utc::now().to_rfc3339(),
                "stale": false,
                "five_hour": {"pct": 20.0},
                "weekly": {"pct": 35.0}
            }
        }
    });
    assert_eq!(
        pacing_gate(&healthy, &json!({}), "codex"),
        ProviderGateDecision::Allow
    );

    // Stale, failed, or over-cap live meters must fail closed to Hold.
    for blocked in [
        json!({"meters": {"codex": {"ok": true, "stale": true, "weekly": {"pct": 10.0}}}}),
        json!({"meters": {"codex": {"ok": false, "stale": false, "weekly": {"pct": 10.0}}}}),
        json!({"meters": {"codex": {"ok": true, "stale": false, "weekly": {"pct": 85.0}}}}),
        json!({"meters": {"codex": {"ok": true, "stale": false, "five_hour": {"pct": 90.0}}}}),
    ] {
        assert_eq!(
            pacing_gate(&blocked, &json!({}), "codex"),
            ProviderGateDecision::Hold,
            "{blocked}"
        );
    }

    // Explicit hold or slow mode in persisted toggles overrides a healthy live meter.
    let mut held_toggles = ToggleState::default();
    held_toggles.provider_pacing.insert(
        "codex".into(),
        crate::toggles::ProviderPacingSettings {
            mode: Some("hold".into()),
            ..Default::default()
        },
    );
    assert_eq!(
        pacing_gate_with_toggles(&healthy, &json!({}), Some(&held_toggles), "codex"),
        ProviderGateDecision::Hold
    );
    let mut cap_toggles = ToggleState::default();
    cap_toggles.provider_pacing.insert(
        "codex".into(),
        crate::toggles::ProviderPacingSettings {
            hard_cap_pct: Some(30.0),
            ..Default::default()
        },
    );
    assert_eq!(
        pacing_gate_with_toggles(&healthy, &json!({}), Some(&cap_toggles), "codex"),
        ProviderGateDecision::Hold
    );
    assert_eq!(
        pacing_gate(
            &healthy,
            &json!({"provider_pacing_modes": {"codex": "slow"}}),
            "codex"
        ),
        ProviderGateDecision::StepDown
    );

    // End-to-end tick: real poll.rs meter payload refills backlog up to min_active_streams.
    let dir = crate::storage::tests::temp_root("refill-live-meter").join("daemon");
    let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
    for (repo, title) in [("repo-a", "task-a"), ("repo-b", "task-b")] {
        ledger
            .upsert(&crate::backlog::Entry {
                repo: repo.into(),
                worktree: Some(checkout(&dir,repo)),
                title: title.into(),
                branch: Some(format!("feat/{title}")),
                ..Default::default()
            })
            .unwrap();
    }
    set(&dir, true);
    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    assert_eq!(
        tick(&dir, &healthy, Some(epoch_now()), || Some(0), Some(&svc), || Some(40.0)).unwrap(),
        Outcome::Published
    );
    assert_eq!(runner.recorded_runs().len(), 2);
    let s = summary(&dir);
    assert_eq!(s["dispatch_status"], "launched");
    assert_eq!(s["launched"], 2);
    assert_eq!(s["active_slots"], 2);
    assert_eq!(s["open_slots"], 0);
}

#[test]
fn slot_refill_rejects_bad_telemetry_even_with_explicit_allow() {
    for mut meter in [
        json!({"primary":{"pct":99,"window_min":300}}),
        json!({"primary":{"pct":1}, "secondary":{"pct":100,"window_min":10080}}),
        json!({"stale":true, "weekly":{"pct":10}}),
        json!({"weekly":{"pct":85}}),
        json!({}),
        json!({"primary":{"pct":null}}),
        json!({"five_hour":{"pct":-1}, "weekly":{"pct":2}}),
        json!({"primary":{"pct":"NaN"}, "secondary":{"pct":0}}),
        json!({"primary":{"pct":1,"reset_passed":true},"secondary":{"pct":3}}),
        json!({"reset_invalid":true,"weekly":{"pct":1}}),
        json!({"seven_day":{"pct":1,"reset_invalid":true}}),
        json!({"limit_reached":"rate_limit_reached","weekly":{"pct":2}}),
    ] {
        meter["ok"] = json!(true);
        meter["hold"] = json!(false);
        meter["pacing_mode"] = json!("normal");
        let status = json!({"provider_pacing_modes":{"gemini":"normal"},"meters":{
            "gemini":{"ok":true,"primary":{"pct":0}}, "agy":meter
        }});
        for provider in ["gemini", "agy", "antigravity"] {
            assert_eq!(
                pacing_gate(&status, &json!({}), provider),
                ProviderGateDecision::Hold,
                "{status}"
            );
        }
    }
    for meter in [
        json!({"ok":true,"hold":false,"stale":true,"weekly":{"pct":1}}),
        json!({"ok":true,"hold":false,"weekly":{"pct":99}}),
    ] {
        let status = json!({"meters":{"codex":meter}});
        assert_eq!(pacing_gate(&status, &normal(), "codex"), ProviderGateDecision::Hold);
    }
    let bad = json!({"provider_pacing_modes":{"codex":"slow"},"meters":{"openai":{"ok":false,"hold":false}}});
    assert_eq!(
        pacing_gate(&bad, &normal(), "codex"),
        ProviderGateDecision::Hold
    );
}

#[test]
fn slot_refill_aggregates_alias_caps_and_reserves() {
    use crate::toggles::ProviderPacingSettings;
    let mut t = ToggleState::default();
    t.provider_pacing.insert(
        "gemini".into(),
        ProviderPacingSettings {
            hard_cap_pct: Some(99.0),
            reserve_5h_pct: Some(1.0),
            ..Default::default()
        },
    );
    let gate = |t: &ToggleState, mode: &str, minutes: u32, pct: f64| {
        let status = json!({"provider_pacing_modes":{"gemini":mode},"meters":{"antigravity":{
            "ok":true, "limit_reached":"none", "secondary":{"window_min":minutes,"pct":pct}
        }}});
        pacing_gate_with_toggles(&status, &status, Some(t), "gemini")
    };
    use ProviderGateDecision::{Allow, Hold};
    assert_eq!(gate(&t, "normal", 10080, 85.0), Hold);
    assert_eq!(gate(&t, "burn", 10080, 85.0), Allow);
    t.provider_pacing.insert(
        "agy".into(),
        ProviderPacingSettings {
            hard_cap_pct: Some(75.0),
            reserve_5h_pct: Some(40.0),
            ..Default::default()
        },
    );
    assert_eq!(gate(&t, "normal", 10080, 75.0), Hold);
    assert_eq!(gate(&t, "normal", 10080, 60.0), Allow);
    assert_eq!(gate(&t, "normal", 300, 60.0), Hold);
    assert_eq!(gate(&t, "normal", 300, 59.9), Allow);
    t.provider_pacing.get_mut("agy").unwrap().hard_cap_pct = Some(f64::NAN);
    assert_eq!(gate(&t, "normal", 300, 1.0), Hold);
}

#[test]
fn slot_refill_scans_past_ineligible_items_beyond_candidate_limit() {
    scan_past_limit(false);
}

#[test]
fn slot_refill_skips_invalid_checkouts_before_candidate_cap() {
    scan_past_limit(true);
}

fn scan_past_limit(invalid_checkout: bool) {
    let dir = crate::storage::tests::temp_root("refill-limit65").join("daemon");
    let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
    let wt = checkout(&dir, "repo");
    let now = chrono::Utc::now().to_rfc3339();
    for i in 0..MAX_CANDIDATES {
        let id = ledger.upsert(&crate::backlog::Entry {
            repo: format!("repo-{i}"),
            worktree: Some(if invalid_checkout { format!("{wt}/missing-{i}") } else { wt.clone() }),
            title: format!("backoff {i}"),
            branch: Some(format!("b-{i}")),
            ..Default::default()
        }).unwrap();
        if invalid_checkout {
            continue;
        }
        let db = Connection::open(dir.join("backlog.sqlite3")).unwrap();
        db.execute(
            "INSERT INTO backlog_events(item_id, at, event_kind, detail_json) VALUES (?, ?, 'auto_refill_failed', '{}')",
            rusqlite::params![id, now],
        ).unwrap();
    }
    let eligible = ledger.upsert(&crate::backlog::Entry {
        repo: "repo-eligible".into(),
        worktree: Some(wt),
        title: "item 65".into(),
        branch: Some("b-65".into()),
        ..Default::default()
    }).unwrap();
    set(&dir, true);
    let t = ToggleStore::new(&dir).load().unwrap();
    let status = normal();
    let mut routes = Routes::new(&dir, &t, &status, None);
    let input = local(&dir, &t, &json!({}), &status, Some(0), Some(40.), None, &mut routes).unwrap();
    assert_eq!(input.candidates.len(), 1);
    assert_eq!(input.candidates[0].task_id, eligible);
}

#[test]
fn slot_refill_canonical_provider_and_sql_failure_cleanup() {
    use crate::runner::{SessionService, StubAgentRunner};
    use crate::threads::ThreadStore;
    use std::sync::Arc;

    let dir = crate::storage::tests::temp_root("refill-provider").join("daemon");
    let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
    let id = ledger.upsert(&crate::backlog::Entry {
        repo: "repo".into(), title: "Improve documentation".into(),
        worktree: Some(checkout(&dir, "repo")), branch: Some("docs".into()),
        ..Default::default()
    }).unwrap();
    set(&dir, true);
    let db = Connection::open(dir.join("backlog.sqlite3")).unwrap();
    let rev: String = db.query_row("SELECT updated_at FROM backlog_items WHERE id=?", [&id],
        |r| r.get(0)).unwrap();
    let store = ThreadStore::open(&dir).unwrap();
    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(store, runner.clone());
    let before = svc.list_threads().unwrap();
    let t = ToggleStore::new(&dir).load().unwrap();
    let routes = Routes::new(&dir, &t, &Value::Null, Some(&svc));
    let model = ("gemini-4-neon", None);
    for provider in ["bonsai", "freehand", "unknown"] {
        assert!(!routes.available(provider));
        assert_eq!(ledger.refill(&mut Default::default(), &id, |_| panic!("unexpected admission"), &svc,
            provider, model, &rev).unwrap(), "conflict");
    }
    assert!(routes.available("antigravity"));
    db.execute_batch("CREATE TRIGGER fail_release BEFORE DELETE ON refill_claims
        BEGIN SELECT RAISE(ABORT, 'release failed'); END;").unwrap();
    let mut checks = 0;
    let result = ledger.refill(&mut Default::default(), &id, |_| {
        checks += 1;
        if checks == 1 { Ok(()) } else { Err("stream_limit") }
    }, &svc, "antigravity", model, &rev);
    assert_eq!(checks, 2);
    assert!(result.is_err(), "{result:?}");
    assert!(runner.recorded_runs().is_empty());
    assert_eq!(svc.list_threads().unwrap(), before);
    assert_eq!(db.query_row("SELECT count(*) FROM refill_claims", [], |r| r.get::<_, i64>(0)).unwrap(), 1);

    db.execute_batch("DROP TRIGGER fail_release; DELETE FROM refill_claims;").unwrap();
    db.execute("UPDATE backlog_items SET status='todo', updated_at=? WHERE id=?", [&rev, &id]).unwrap();
    assert_eq!(ledger.refill(&mut Default::default(), &id, |_| Ok(()), &svc, "antigravity", model, &rev).unwrap(), "launched");
    let runs = runner.recorded_runs();
    assert_eq!(runs[0].provider.as_str(), "agy");
    assert_eq!(svc.get_thread(&runs[0].parent_thread_id).unwrap().provider, "agy");
}

#[test]
fn slot_refill_cleans_only_proven_pre_persistence_failures() {
    use crate::runner::*;
    use crate::threads::ThreadStore;
    use std::sync::Arc;

    struct LostRecord(StubAgentRunner, std::path::PathBuf);
    impl AgentRunner for LostRecord {
        fn active_delegate_count(&self) -> Option<usize> {
            self.0.active_delegate_count()
        }

        fn start(
            &self,
            request: &RunRequest,
            plan: &CommandPlan,
            sink: Arc<dyn CompletionSink>,
        ) -> Result<RunHandle, RunnerError> {
            let handle = self.0.start(request, plan, sink)?;
            let path = self.1.join(format!("{}.json", request.run_id));
            fs::rename(&path, path.with_extension("lost")).unwrap();
            Ok(handle)
        }

        fn cancel(&self, id: &str) -> Result<CancelOutcome, RunnerError> {
            self.0.cancel(id)
        }
    }

    for before_write in [true, false] {
        let root = crate::storage::tests::TempDir::new("refill-persistence");
        let dir = root.path().join("daemon");
        let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
        let id = ledger.upsert(&crate::backlog::Entry {
            repo: "repo".into(), title: "Review docs".into(),
            worktree: Some(checkout(&dir, "repo")), branch: Some("docs".into()),
            ..Default::default()
        }).unwrap();
        let db = Connection::open(dir.join("backlog.sqlite3")).unwrap();
        let revision: String = db.query_row("SELECT updated_at FROM backlog_items WHERE id=?",
            [&id], |r| r.get(0)).unwrap();
        let runner = Arc::new(LostRecord(StubAgentRunner::new(), dir.join("sessions/delegates")));
        let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
        let initial = svc.list_threads().unwrap();
        let mut checks = 0;
        let outcome = ledger.refill(&mut Default::default(), &id, |_| {
            checks += 1;
            if before_write && checks == 2 {
                // Fail the parent reload inside create_delegate_locked with StoreError::Corrupt.
                let parent = fs::read_dir(dir.join("sessions/threads")).unwrap()
                    .map(|entry| entry.unwrap().path())
                    .find(|p| p.extension().is_some_and(|ext| ext == "json")
                        && fs::read_to_string(p).unwrap().contains(&format!("Backlog {id}")))
                    .unwrap();
                fs::write(parent, b"{").unwrap();
            }
            Ok(())
        }, &svc, "codex", ("gpt-6.3-astra", None), &revision).unwrap();
        assert_eq!(checks, 2);
        let (status, claims): (String, i64) = db.query_row(
            "SELECT status, (SELECT count(*) FROM refill_claims) FROM backlog_items WHERE id=?",
            [&id], |r| Ok((r.get(0)?, r.get(1)?)),
        ).unwrap();
        if before_write {
            assert_eq!((outcome, status.as_str(), claims), ("launch_failed", "todo", 0));
            assert!(runner.0.recorded_runs().is_empty());
            assert_eq!(svc.list_threads().unwrap(), initial);
        } else {
            assert_eq!((outcome, status.as_str(), claims), ("launch_uncertain", "in_progress", 1));
            let runs = runner.0.recorded_runs();
            assert_eq!(runs.len(), 1);
            assert_eq!(svc.get_thread(&runs[0].parent_thread_id).unwrap().title, format!("Backlog {id}"));
        }
    }
}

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
    let mut rt = SlotRefillRuntime::new(store.clone());
    assert_eq!(
        super::tick(&mut rt, &normal(), Some(epoch_now()), || Some(0), Some(&svc), || Some(40.)).unwrap(),
        Outcome::Published
    );
    assert_eq!(summary(&dir)["planned_refills"], 0);
    assert!(runner.recorded_runs().is_empty());

    // 2. Backend returns unavailable snapshot -> fail closed.
    rt.pr_snapshot = Some(Arc::new(StubPrBackend(OpenPrsSnapshot::unavailable())));
    assert_eq!(
        super::tick(&mut rt, &normal(), Some(epoch_now()), || Some(0), Some(&svc), || Some(40.)).unwrap(),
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
        super::tick(&mut rt, &normal(), Some(epoch_now()), || Some(0), Some(&svc), || Some(40.)).unwrap(),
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
        super::tick(&mut rt, &normal(), Some(epoch_now()), || Some(0), Some(&svc), || Some(40.)).unwrap(),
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

    let cfg_10 = json!({"slot_refill": {"max_open_prs": 10}});
    assert_eq!(effective_policy(&make_toggles(Some(5)), &cfg_10).unwrap().max_open_prs, Some(5));
    assert_eq!(effective_policy(&make_toggles(Some(20)), &cfg_10).unwrap().max_open_prs, Some(10));
    assert_eq!(effective_policy(&make_toggles(None), &cfg_10).unwrap().max_open_prs, Some(10));
    assert_eq!(effective_policy(&make_toggles(Some(7)), &json!({})).unwrap().max_open_prs, Some(7));
    assert_eq!(effective_policy(&make_toggles(None), &json!({})).unwrap().max_open_prs, None);
}
