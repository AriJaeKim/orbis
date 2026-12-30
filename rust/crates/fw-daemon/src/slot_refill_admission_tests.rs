use super::*;
use crate::runner::{AgentRunner, SessionService, StubAgentRunner, StubBehavior};
use crate::threads::ThreadStore;
use std::sync::Arc;

#[test]
fn never_hold_skips_only_meter_pacing_across_aliases() {
    use fw_contract::settings::ProviderPacingMode;
    let bypasses = ProviderPacingMode::ALL.iter().filter(|mode| mode.skips_meter_pacing());
    assert_eq!(bypasses.map(|mode| check_meter_bypass(mode.as_str())).count(), 3);
}

fn check_meter_bypass(mode: &str) {
    let bypass = json!({"provider_pacing_modes":{"openai":mode}});
    let mut paced = normal();
    paced["meters"]["codex"]["pacing_mode"] = json!("slow");
    assert_eq!(pacing_gate(&paced, &json!({}), "codex"), ProviderGateDecision::StepDown);
    assert_eq!(pacing_gate(&paced, &bypass, "codex"), ProviderGateDecision::Allow);
    paced["meters"]["codex"]["pacing_mode"] = json!("hold");
    assert_eq!(pacing_gate(&paced, &bypass, "codex"), ProviderGateDecision::Allow);
    paced["meters"]["codex"]["hold"] = json!(true);
    assert_eq!(pacing_gate(&paced, &bypass, "codex"), ProviderGateDecision::Hold);
    assert_eq!(pacing_gate(&json!({}), &bypass, "codex"), ProviderGateDecision::Hold);
    let mut capped = normal();
    capped["meters"]["codex"]["weekly"]["pct"] = json!(85.0);
    assert_eq!(pacing_gate(&capped, &bypass, "codex"), ProviderGateDecision::Hold);
    paced["meters"]["codex"]["hold"] = json!(false);
    paced["provider_pacing_modes"]["codex"] = json!("hold");
    assert_eq!(pacing_gate(&paced, &bypass, "codex"), ProviderGateDecision::Hold);
}

fn queued(dir: &Path) -> (crate::backlog::Ledger, Connection, String, String) {
    let mut ledger = crate::backlog::Ledger::open(dir).unwrap();
    let id = ledger
        .upsert(&crate::backlog::Entry {
            repo: "repo".into(),
            title: "Improve documentation".into(),
            worktree: Some(checkout(dir, "repo")),
            branch: Some("docs".into()),
            ..Default::default()
        })
        .unwrap();
    let db = Connection::open(dir.join("backlog.sqlite3")).unwrap();
    let rev = db
        .query_row(
            "SELECT updated_at FROM backlog_items WHERE id=?",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    (ledger, db, id, rev)
}

#[test]
fn slot_refill_estop_suppresses_advisory_until_clear() {
    let root = crate::storage::tests::TempDir::new("refill-estop");
    let dir = root.path().join("daemon");
    let _queue = queued(&dir);
    set(&dir, true);
    let publish = || {
        let outcome = tick(&dir, &normal(), Some(epoch_now()), || Some(1), None, || Some(40.)).unwrap();
        assert_eq!(outcome, Outcome::Published);
        fw_hooks::auto_refill::advisory(root.path())
    };
    assert!(publish().is_some());
    crate::estop::engage(&dir, None, chrono::Utc::now()).unwrap();
    assert!(publish().is_none());
    let file: Value = serde_json::from_slice(&std::fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap();
    assert_eq!(file["candidates"], json!([]));
    assert_eq!(file["summary"]["dispatch_status"], "estop_active");
    assert_eq!(file["summary"]["planned_refills"], 0);
    crate::estop::clear(&dir).unwrap();
    assert!(publish().is_some());
}

#[test]
fn slot_refill_counts_other_permits_acquired_after_claim() {
    let root = crate::storage::tests::TempDir::new("refill-permits");
    let dir = root.path().join("daemon");
    let (mut ledger, _db, id, rev) = queued(&dir);
    let runner = Arc::new(crate::subprocess_runner::SubprocessAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let before = svc.list_threads().unwrap();
    let mut competing = None;
    let mut samples = vec![];
    let result = ledger
        .refill(
            &mut crate::worktrees::RefillChecks::unverified(),
            &id,
            |load| {
                samples.push(load);
                if competing.is_none() {
                    competing = Some(runner.reserve_capacity().unwrap());
                    Ok(())
                } else {
                    Err("stream_limit")
                }
            },
            &svc,
            "codex",
            ("gpt-6.3-astra", None),
            &rev,
        )
        .unwrap();
    assert_eq!(samples, [0, 1]);
    assert_eq!(result, "stream_limit");
    assert_eq!(svc.list_threads().unwrap(), before);
    assert_eq!(runner.refill_occupancy(2, false), Some(3));
    drop(competing);
    assert_eq!(runner.active_delegate_count(), Some(0));
}

#[test]
fn slot_refill_preserves_persisted_parent_when_launch_query_fails() {
    let root = crate::storage::tests::TempDir::new("refill-query-failure");
    let dir = root.path().join("daemon");
    let (mut ledger, db, id, rev) = queued(&dir);
    let runner = Arc::new(StubAgentRunner::new());
    runner.set_behavior(StubBehavior::FailStart {
        message: "offline".into(),
    });
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner);
    let mut calls = 0;
    let result = ledger.refill(
        &mut crate::worktrees::RefillChecks::unverified(),
        &id,
        |_| {
            calls += 1;
            if calls == 2 {
                db.execute_batch("DROP TABLE refill_launching").unwrap();
            }
            Ok(())
        },
        &svc,
        "codex",
        ("gpt-6.3-astra", None),
        &rev,
    );
    assert!(result.is_err());
    let run_id: String = db
        .query_row(
            "SELECT run_id FROM refill_claims WHERE item_id=?",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    let run = svc.get_delegate(&run_id).unwrap();
    assert!(run.state.is_terminal());
    assert_eq!(
        svc.get_thread(&run.parent_thread_id).unwrap().title,
        format!("Backlog {id}")
    );
}

#[test]
fn slot_refill_new_meter_hold_during_planning_prevents_launch() {
    let root = crate::storage::tests::TempDir::new("refill-meter-update");
    let dir = root.path().join("daemon");
    let _queue = queued(&dir);
    set(&dir, true);
    let mut runtime = SlotRefillRuntime::new(crate::auto_policy::AutoPolicyStore::new(&dir));
    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let mut held = normal();
    held["meters"]["codex"]["hold"] = json!(true);
    let updates = runtime.meters.clone();
    let mut samples = 0;
    super::super::tick(&mut runtime, &normal(), Some(epoch_now()), || {
        samples += 1;
        if samples == 2 { updates.publish(&held, Some(epoch_now())); }
        Some(0)
    }, Some(&svc), || Some(40.)).unwrap();
    assert!(runner.recorded_runs().is_empty());
    assert_eq!(summary(&dir)["dispatch_status"], "provider_held");
}

#[test]
fn slot_refill_routes_before_git_and_shares_probe_limit_across_refresh() {
    let root = crate::storage::tests::TempDir::new("refill-probes");
    let dir = root.path().join("daemon");
    let (mut ledger, _db, _, _) = queued(&dir);
    for i in 0..12 {
        ledger
            .upsert(&crate::backlog::Entry {
                repo: format!("repo-{i}"),
                title: "Improve documentation".into(),
                worktree: Some(root.path().join("repo").to_string_lossy().into_owned()),
                branch: Some(format!("docs-{i}")),
                ..Default::default()
            })
            .unwrap();
    }
    set(&dir, true);
    let mut t = ToggleStore::new(&dir).load().unwrap();
    let status = normal();
    t.default_schedule_model = Some("unknown-model".into());
    let mut denied = Routes::new(&dir, &t, &status, None);
    let scan = |routes: &mut Routes| {
        local(&dir, &t, &json!({}), &status, Some(0), Some(40.), None, None, routes)
            .unwrap()
            .candidates
    };
    assert!(scan(&mut denied).is_empty());
    assert_eq!(denied.checks.remaining_probes(), 8);
    assert!(denied.deferred);
    let mut next = Routes::new(&dir, &t, &status, None);
    next.cursor = denied.cursor.take();
    assert_eq!(next.cursor.as_ref().unwrap().1, routing::CLASSIFICATIONS_PER_PHASE as i64);
    next.classifications = denied.classifications;
    assert!(scan(&mut next).is_empty());
    assert!(!next.deferred);
    assert!(next.cursor.is_none());
    // A full re-scan now fits only because both prior batches are cached.
    let mut warm = Routes::new(&dir, &t, &status, None);
    warm.classifications = next.classifications;
    assert!(scan(&mut warm).is_empty());
    assert!(!warm.deferred);
    let checks = denied.checks;
    t.default_schedule_model = None;
    let mut allowed = Routes::new(&dir, &t, &status, None);
    allowed.checks = checks;
    let first = local(
        &dir,
        &t,
        &json!({}),
        &status,
        Some(0),
        Some(40.),
        None,
        None,
        &mut allowed,
    )
    .unwrap();
    // Slow Git processes may exhaust the time budget before the count limit.
    let probes = 8 - allowed.checks.remaining_probes();
    assert!((1..=8).contains(&probes));
    assert!(first.candidates.len() <= probes);
    assert!(allowed.checks.exhausted());
    let next = local(
        &dir,
        &t,
        &json!({}),
        &status,
        Some(0),
        Some(40.),
        None,
        None,
        &mut allowed,
    )
    .unwrap();
    assert!(next.candidates.is_empty());
}

#[test]
fn slot_refill_checks_prepared_project_rules_against_startup_policy() {
    check_project_rules(false);
}

#[test]
fn slot_refill_rechecks_endpoint_after_project_rules_change_category() {
    check_project_rules(true);
}

fn check_project_rules(restrict_testing: bool) {
    use crate::auto_policy::{AUTO_POLICY_FILE_NAME, AutoPolicy, AutoPolicyStore};
    let root = crate::storage::tests::TempDir::new("refill-frozen-rules");
    let dir = root.path().join("daemon");
    let (_ledger, db, _, _) = queued(&dir);
    set(&dir, true);
    let mut policy = AutoPolicy::default();
    policy.high_risk_rules[0].patterns.push("specialreview".into());
    let file = dir.join(AUTO_POLICY_FILE_NAME);
    fs::write(&file, serde_json::to_vec(&policy).unwrap()).unwrap();
    let mut runtime = SlotRefillRuntime::new(AutoPolicyStore::new(&dir));
    policy = AutoPolicy::default();
    if restrict_testing {
        policy.categories.iter_mut()
            .find(|c| c.id == crate::auto_policy::CATEGORY_TESTING_VERIFICATION).unwrap()
            .allowed_providers = vec!["local".into()];
    }
    fs::write(&file, serde_json::to_vec(&policy).unwrap()).unwrap();

    let runner = Arc::new(StubAgentRunner::new());
    let mut svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let mut roots = crate::workspace_routes::WorkspaceRoots::new();
    roots.insert("repo", root.path().join("repo"));
    svc.project_rules = Some(crate::project_rules::Source(dir.clone(), roots));
    let before = svc.list_threads().unwrap();
    let rules = if restrict_testing {
        &["Run unit tests", "Use concise prose"][..]
    } else {
        &["specialreview", "Review authentication", "Use concise prose"][..]
    };
    for &rule in rules {
        fs::write(dir.join("projects.json"), json!([{
            "id":"demo","name":"Demo","workspace":"repo","rules":[{"enabled":true,"text":rule}]
        }]).to_string()).unwrap();
        super::super::tick(&mut runtime, &normal(), Some(epoch_now()), || Some(0), Some(&svc), || Some(40.)).unwrap();
        if rule != "Use concise prose" {
            assert!(runner.recorded_runs().is_empty());
            assert_eq!(svc.list_threads().unwrap(), before);
            assert_eq!(db.query_row("SELECT count(*) FROM refill_claims", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        }
    }
    assert_eq!(runner.recorded_runs().len(), 1);
}

#[test]
fn slot_refill_resumes_after_invalid_git_probe_budget() {
    let root = crate::storage::tests::TempDir::new("refill-cursor");
    let dir = root.path().join("daemon");
    let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
    for i in 0..8 {
        let path = root.path().join(format!("bad-{i}"));
        fs::create_dir_all(path.join(".git")).unwrap();
        ledger.upsert(&crate::backlog::Entry {
            repo: format!("bad-{i}"), title: "Improve documentation".into(),
            branch: Some("docs".into()), worktree: Some(path.to_string_lossy().into_owned()),
            ..Default::default()
        }).unwrap();
    }
    let (_, _, id, _) = queued(&dir);
    set(&dir, true);
    let mut runtime = SlotRefillRuntime::new(crate::auto_policy::AutoPolicyStore::new(&dir));
    for attempt in 0..9 {
        super::super::tick(&mut runtime, &normal(), Some(epoch_now()), || Some(0), None, || Some(40.)).unwrap();
        let result: Value = serde_json::from_slice(&fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap();
        if result["candidates"][0]["task_id"] == id {
            assert!(attempt > 0);
            return;
        }
    }
    panic!("valid checkout starved behind invalid Git roots");
}

#[test]
fn slot_refill_disabled_after_planning_releases_claim_without_failure() {
    for disable_auto in [false, true] {
        let root = crate::storage::tests::TempDir::new("refill-disabled");
        let dir = root.path().join("daemon");
        let (_ledger, db, id, _) = queued(&dir);
        set(&dir, true);
        let runner = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
        let before = svc.list_threads().unwrap();
        let mut samples = 0;
        tick(&dir, &normal(), Some(epoch_now()), || {
            samples += 1;
            if samples == 2 {
                if disable_auto {
                    let patch = serde_json::from_value(json!({
                        "auto_delegation":{"enabled":false,"mode":"off"}
                    })).unwrap();
                    ToggleStore::new(&dir).apply_patch(&patch, 456).unwrap();
                } else {
                    set(&dir, false);
                }
            }
            Some(0)
        }, Some(&svc), || Some(40.)).unwrap();
        let doc: Value = serde_json::from_slice(&fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap();
        assert_eq!(doc["summary"]["dispatch_status"], "refill_disabled");
        assert!(runner.recorded_runs().is_empty());
        assert_eq!(svc.list_threads().unwrap(), before);
        let state: (String, i64, i64) = db.query_row(
            "SELECT status, (SELECT count(*) FROM refill_claims),
             (SELECT count(*) FROM backlog_events WHERE event_kind='auto_refill_failed')
             FROM backlog_items WHERE id=?", [&id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        ).unwrap();
        assert_eq!(state, ("todo".into(), 0, 0));
    }
}

#[test]
fn slot_refill_full_pool_retries_p0_before_p1() {
    let root = crate::storage::tests::TempDir::new("refill-full");
    let dir = root.path().join("daemon");
    let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
    let path = checkout(&dir, "repo");
    let mut urgent = Vec::new();
    for i in 0..(MAX_SCAN_ROWS + 1) {
        let id = ledger.upsert(&crate::backlog::Entry {
            repo: format!("repo-{i}"), title: "Improve documentation".into(),
            priority: Some(if i < MAX_SCAN_ROWS { "P0" } else { "P1" }.into()),
            branch: Some(format!("docs-{i}")), worktree: Some(path.clone()),
            ..Default::default()
        }).unwrap();
        if i < MAX_SCAN_ROWS { urgent.push(format!("Backlog {id}")); }
    }
    set(&dir, true);
    let mut runtime = SlotRefillRuntime::new(crate::auto_policy::AutoPolicyStore::new(&dir));
    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    for active in [2, 1] {
        super::super::tick(&mut runtime, &normal(), Some(epoch_now()), || Some(active),
            Some(&svc), || Some(40.)).unwrap();
        if active == 2 {
            assert!(runner.recorded_runs().is_empty());
            assert!(runtime.cursor.is_none());
        }
    }
    let runs = runner.recorded_runs();
    assert_eq!(runs.len(), 1);
    let parent = svc.get_thread(&runs[0].parent_thread_id).unwrap();
    assert!(urgent.contains(&parent.title));
}

#[test]
fn slot_refill_reloads_policy_before_approving_prepared_prompt() {
    use crate::auto_policy::{AUTO_POLICY_FILE_NAME, AutoDelegateMode, AutoPolicy};
    for off in [true, false] {
        let root = crate::storage::tests::TempDir::new("refill-revoke");
        let dir = root.path().join("daemon");
        let (_ledger, db, _, _) = queued(&dir);
        set(&dir, true);
        let runner = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
        let mut samples = 0;
        tick(&dir, &normal(), Some(epoch_now()), || {
            samples += 1;
            if samples == 2 {
                let mut policy = AutoPolicy::default();
                if off {
                    policy.auto_delegate_mode = AutoDelegateMode::Off;
                } else {
                    for category in &mut policy.categories {
                        category.allowed_providers = vec!["local".into()];
                    }
                }
                fs::write(dir.join(AUTO_POLICY_FILE_NAME), serde_json::to_vec(&policy).unwrap()).unwrap();
            }
            Some(0)
        }, Some(&svc), || Some(40.)).unwrap();
        // 3 samples: initial tick, claim transaction, and creation-lock admission before approval.
        assert_eq!(samples, 3);
        assert!(runner.recorded_runs().is_empty());
        assert_eq!(db.query_row("SELECT count(*) FROM refill_claims", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }
}

#[test]
fn slot_refill_rechecks_locked_concurrency_and_ram_limits() {
    use crate::execution_journal::{Admission, Ticket, tests::t3_assignment, worker};
    for (expected, slow, journal) in [
        ("stream_limit", false, false), ("ram_guard", false, false),
        ("stream_limit", true, false), ("stream_limit", true, true),
        ("occupancy_unavailable", true, true),
    ] {
        let root = crate::storage::tests::TempDir::new("refill-tighten");
        let dir = root.path().join("daemon");
        let (_ledger, _, _, _) = queued(&dir);
        set(&dir, true);
        let store = ToggleStore::new(&dir);
        let mut engine = json!(store.load().unwrap().engine_settings);
        engine["limits"]["max_concurrent_agents"] = json!(2);
        let apply = |engine: &Value| {
            let patch = serde_json::from_value(json!({"engine_settings":engine})).unwrap();
            store.apply_patch(&patch, 456).unwrap();
        };
        apply(&engine);
        let runner = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
        let mut samples = 0;
        tick(&dir, &normal(), Some(epoch_now()), || {
            samples += 1;
            if samples == 2 {
                if slow {
                    let patch = serde_json::from_value(json!({"provider_pacing":{
                        "codex":{"mode":"never_hold_slow"}, "claude":{"mode":"never_hold_slow"},
                        "gemini":{"mode":"never_hold_slow"}
                    }})).unwrap();
                    store.apply_patch(&patch, 456).unwrap();
                } else if expected == "stream_limit" {
                    engine["limits"]["max_concurrent_agents"] = json!(1);
                } else {
                    engine["slot_refill"]["max_ram_pct"] = json!(35);
                }
                apply(&engine);
                if journal {
                    if expected == "stream_limit" {
                        let Admission::New(ticket) = Ticket::begin_submitted(
                            &dir, worker::SCOPE, "busy", &"review", "busy", None,
                        ).unwrap() else { panic!("expected new worker") };
                        assert!(ticket.assign(t3_assignment(false)).unwrap());
                    } else {
                        fs::write(dir.join("execution-journal.json"), b"{").unwrap();
                    }
                }
            }
            Some(usize::from(!journal))
        }, Some(&svc), || Some(40.)).unwrap();
        let doc: Value = serde_json::from_slice(&fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap();
        assert_eq!(doc["summary"]["dispatch_status"], expected);
        assert!(runner.recorded_runs().is_empty());
    }
}

#[test]
fn slot_refill_resumes_after_approval_held_project_batch() {
    let root = crate::storage::tests::TempDir::new("refill-held");
    let dir = root.path().join("daemon");
    let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
    let held = checkout(&dir, "held");
    for i in 0..8 {
        ledger.upsert(&crate::backlog::Entry {
            repo: format!("held-{i}"), title: "Improve documentation".into(),
            priority: Some("P0".into()), branch: Some(format!("docs-{i}")),
            worktree: Some(held.clone()), ..Default::default()
        }).unwrap();
    }
    let (_, db, id, _) = queued(&dir);
    set(&dir, true);
    let mut runtime = SlotRefillRuntime::new(crate::auto_policy::AutoPolicyStore::new(&dir));
    let runner = Arc::new(StubAgentRunner::new());
    let mut svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let mut roots = crate::workspace_routes::WorkspaceRoots::new();
    roots.insert("held", root.path().join("held"));
    svc.project_rules = Some(crate::project_rules::Source(dir.clone(), roots));
    fs::write(dir.join("projects.json"), json!([{
        "id":"held","name":"Held","workspace":"held",
        "rules":[{"enabled":true,"text":"Review authentication"}]
    }]).to_string()).unwrap();
    for _ in 0..9 {
        super::super::tick(&mut runtime, &normal(), Some(epoch_now()), || Some(1),
            Some(&svc), || Some(40.)).unwrap();
        if !runner.recorded_runs().is_empty() { break; }
    }
    let runs = runner.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(svc.get_thread(&runs[0].parent_thread_id).unwrap().title, format!("Backlog {id}"));
    assert_eq!(db.query_row("SELECT count(*) FROM backlog_events WHERE event_kind='auto_refill_failed'",
        [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[test]
fn slot_refill_configured_disable_overrides_healthy_meter() {
    let root = crate::storage::tests::TempDir::new("refill-registry");
    let dir = root.path().join("daemon");
    let _queued = queued(&dir);
    set(&dir, true);
    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    for enabled in [false, true] {
        let mut runtime = SlotRefillRuntime::with_providers(
            crate::auto_policy::AutoPolicyStore::new(&dir),
            json!({"codex":{"enabled":enabled}}),
        );
        runtime.repos = crate::worktrees::RefillRepos::unverified();
        runtime.sample_heavy = || Some(0);
        runtime.sample_cpu = || Some(20.);
        super::super::tick(&mut runtime, &normal(), Some(epoch_now()), || Some(0),
            Some(&svc), || Some(40.)).unwrap();
        assert_eq!(runner.recorded_runs().len(), usize::from(enabled));
    }
}

#[test]
fn slot_refill_rechecks_locked_provider_pacing() {
    for pacing in [json!({"mode":"hold"}), json!({"hard_cap_pct":30}), json!({"reserve_5h_pct":85})] {
        let root = crate::storage::tests::TempDir::new("refill-held-provider");
        let dir = root.path().join("daemon");
        let (_, db, _, _) = queued(&dir);
        set(&dir, true);
        let runner = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
        let mut samples = 0;
        tick(&dir, &normal(), Some(epoch_now()), || {
            samples += 1;
            if samples == 2 {
                let patch = serde_json::from_value(json!({"provider_pacing":{"codex":pacing}})).unwrap();
                ToggleStore::new(&dir).apply_patch(&patch, 456).unwrap();
            }
            Some(0)
        }, Some(&svc), || Some(40.)).unwrap();
        assert_eq!(summary(&dir)["dispatch_status"], "provider_held", "{pacing}");
        assert!(runner.recorded_runs().is_empty());
        assert_eq!(db.query_row("SELECT count(*) FROM refill_claims", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }
}

#[test]
fn slot_refill_resumes_after_missing_directories_without_git_probes() {
    let root = crate::storage::tests::TempDir::new("refill-row-limit");
    let dir = root.path().join("daemon");
    let (_, db, id, _) = queued(&dir);
    db.execute("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<?1)
        INSERT INTO backlog_items(repo,title,priority,status,worktree,created_at,updated_at)
        SELECT 'missing-'||i,title,'P0','todo',worktree||'/missing-'||i,created_at,updated_at
        FROM backlog_items,n WHERE id=?2", rusqlite::params![MAX_SCAN_ROWS as i64, id]).unwrap();
    set(&dir, true);
    let mut runtime = SlotRefillRuntime::new(crate::auto_policy::AutoPolicyStore::new(&dir));
    for first in [true, false] {
        super::super::tick(&mut runtime, &normal(), Some(epoch_now()), || Some(0),
            None, || Some(40.)).unwrap();
        let doc: Value = serde_json::from_slice(&fs::read(dir.join(OUTPUT_FILE)).unwrap()).unwrap();
        if first {
            assert_eq!(doc["candidates"], json!([]));
            assert_eq!(runtime.cursor, Some(("P0".into(), MAX_SCAN_ROWS as i64 + 1)));
        } else {
            assert_eq!(doc["candidates"][0]["task_id"], id);
            assert!(runtime.cursor.is_none());
        }
    }
}

#[test]
fn slot_refill_route_and_live_allow_gemini_helium_and_honor_disabled_ml_isolation() {
    let root = crate::storage::tests::TempDir::new("refill-ml-helium");
    let dir = root.path().join("daemon");
    fs::create_dir_all(&dir).unwrap();
    set(&dir, true);
    let ts = chrono::Utc::now().to_rfc3339();
    let status = json!({
        "provider_pacing_modes": {"claude": "normal", "antigravity": "normal"},
        "meters": {
            "claude": {"as_of": ts, "ok": true, "stale": false, "five_hour": {"pct": 5.0}, "seven_day": {"pct": 10.0}},
            "antigravity": {"as_of": ts, "ok": true, "stale": false, "five_hour": {"pct": 20.0}, "weekly": {"pct": 25.0}}
        }
    });

    // 1. slot_refill_route: gemini-helium allowed on ML work when isolated; claude blocked until toggle off.
    let mut t = ToggleStore::new(&dir).load().unwrap();
    t.default_schedule_provider = Some("antigravity".into());
    t.default_schedule_model = Some("gemini-helium".into());
    let mut routes = Routes::new(&dir, &t, &status, None);
    let snap = local(&dir, &t, &json!({}), &status, Some(0), Some(40.), None, None, &mut routes).unwrap().snapshot;
    let selected = routes.select("ml-1", "Tune Qwen RAG embeddings", String::new(), Default::default(), &snap, fw_core::elastic_pools::RefillMode::Always);
    assert_eq!(selected.as_deref(), Some("antigravity"));
    assert_eq!(routes.selected.get("ml-1").map(|r| r.model.as_str()), Some("gemini-helium"));

    t.default_schedule_provider = Some("claude".into());
    t.default_schedule_model = Some("claude-opus-5-5".into());
    let mut blocked_routes = Routes::new(&dir, &t, &status, None);
    assert_eq!(
        blocked_routes.select("ml-2", "Tune Qwen RAG embeddings", String::new(), Default::default(), &snap, fw_core::elastic_pools::RefillMode::Always),
        None
    );

    t.safety_guardrails.claude_ml_context_isolation = false;
    let mut unisolated_routes = Routes::new(&dir, &t, &status, None);
    let selected = unisolated_routes.select("ml-2", "Tune Qwen RAG embeddings", String::new(), Default::default(), &snap, fw_core::elastic_pools::RefillMode::Always);
    assert_eq!(selected.as_deref(), Some("claude"));
    assert_eq!(unisolated_routes.selected.get("ml-2").map(|r| r.model.as_str()), Some("claude-opus-5-5"));

    // 2. slot_refill_live: tick launches gemini-helium when isolated and claude when toggle is off.
    let mut ledger = crate::backlog::Ledger::open(&dir).unwrap();
    let wt1 = checkout(&dir, "ml-repo-1");
    ledger.upsert(&crate::backlog::Entry {
        repo: "ml-repo-1".into(),
        title: "Tune Qwen RAG embeddings".into(),
        worktree: Some(wt1),
        branch: Some("ml-1".into()),
        ..Default::default()
    }).unwrap();
    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let apply = |patch: Value, ts_ms: i64| {
        ToggleStore::new(&dir)
            .apply_patch(&serde_json::from_value(patch).unwrap(), ts_ms)
            .unwrap();
    };
    apply(json!({
        "default_schedule_provider": "antigravity",
        "default_schedule_model": "gemini-helium",
        "auto_delegation": {"enabled": true, "mode": "smart"},
        "safety_guardrails": {"claude_ml_context_isolation": true}
    }), 500);
    tick(&dir, &status, Some(epoch_now()), || Some(0), Some(&svc), || Some(40.)).unwrap();
    let runs = runner.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].provider.as_str(), "agy");
    assert_eq!(runs[0].model, "gemini-helium");
    runner.finish_success(&runs[0].run_id, "done").unwrap();

    let wt2 = checkout(&dir, "ml-repo-2");
    ledger.upsert(&crate::backlog::Entry {
        repo: "ml-repo-2".into(),
        title: "Tune Qwen RAG embeddings 2".into(),
        worktree: Some(wt2),
        branch: Some("ml-2".into()),
        ..Default::default()
    }).unwrap();
    apply(json!({
        "default_schedule_provider": "claude",
        "default_schedule_model": "claude-opus-5-5",
        "safety_guardrails": {"claude_ml_context_isolation": true}
    }), 501);
    tick(&dir, &status, Some(epoch_now()), || Some(0), Some(&svc), || Some(40.)).unwrap();
    assert_eq!(runner.recorded_runs().len(), 1, "claude must remain blocked while isolated");

    apply(json!({"safety_guardrails": {"claude_ml_context_isolation": false}}), 502);
    tick(&dir, &status, Some(epoch_now()), || Some(0), Some(&svc), || Some(40.)).unwrap();
    let runs = runner.recorded_runs();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].provider.as_str(), "claude");
    assert_eq!(runs[1].model, "claude-opus-5-5");
}

#[test]
fn slot_refill_ram_stop_precedes_disabled_and_missing_sample_returns() {
    for enabled in [false, true] {
        let root = crate::storage::tests::TempDir::new("refill-ram-stop");
        let dir = root.path().join("daemon");
        let _queue = queued(&dir);
        set(&dir, true);
        let runner = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
        let run = |at, ram| tick(&dir, &normal(), at, || Some(0), Some(&svc), || Some(ram)).unwrap();
        run(Some(epoch_now()), 40.);
        assert_eq!(runner.active_write_count(), Some(1));
        set(&dir, enabled);
        let at = (!enabled).then_some(epoch_now());
        assert_eq!(run(at, 90.), Outcome::Cleared);
        assert_eq!(runner.active_write_count(), Some(1));
        assert_eq!(run(at, 90.1), Outcome::Cleared);
        assert_eq!(runner.active_write_count(), Some(0));
    }
}

#[test]
fn slot_refill_heavy_recheck_rejects_missing_cpu() {
    let root = crate::storage::tests::TempDir::new("refill-no-cpu");
    let dir = root.path().join("daemon");
    let _queue = queued(&dir);
    set(&dir, true);
    let runner = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let mut rt = SlotRefillRuntime::new(crate::auto_policy::AutoPolicyStore::new(&dir));
    rt.sample_cpu = || None;
    super::super::tick(&mut rt, &normal(), Some(epoch_now()), || Some(0), Some(&svc), || Some(40.)).unwrap();
    assert!(runner.recorded_runs().is_empty());
    assert_eq!(summary(&dir)["dispatch_status"], "cpu_guard");
}

/// Refills one item under an optional managed limit. Returns the outcome, the parent's
/// saved ceiling with the worker's arguments, and whether the item can be retried.
fn refill_permission(
    title: &str, provider: &str, model: &str, limit: Option<&str>,
) -> (&'static str, Option<(String, Vec<String>)>, bool) {
    let root = crate::storage::tests::TempDir::new("refill-permission");
    let dir = root.path().join("daemon");
    let (mut ledger, db, id, rev) = queued(&dir);
    db.execute("UPDATE backlog_items SET title=? WHERE id=?", [title, id.as_str()]).unwrap();
    let runner = Arc::new(StubAgentRunner::new());
    let mut svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    svc.managed_policy_path = root.path().join("policy.json");
    if let Some(limit) = limit {
        let policy = json!({"schema_version":1,"organization":"Example","limits":{"max_runtime_mode":limit}});
        fs::write(&svc.managed_policy_path, policy.to_string()).unwrap();
    }
    let before = svc.list_threads().unwrap();
    let outcome = ledger.refill(&mut crate::worktrees::RefillChecks::unverified(), &id, |_| Ok(()), &svc, provider, (model, None), &rev).unwrap();
    let launched = runner.recorded_runs().pop().map(|run| {
        let ceiling = svc.thread_store().lock().unwrap().permission_ceiling(&run.parent_thread_id).unwrap();
        (ceiling, run.plan.args)
    });
    let released = svc.list_threads().unwrap() == before && db.query_row(
        "SELECT status='todo' AND NOT EXISTS(SELECT 1 FROM refill_claims) FROM backlog_items WHERE id=?",
        [&id], |r| r.get(0)).unwrap();
    (outcome, launched, released)
}

#[test]
fn slot_refill_permission_follows_task_kind_and_managed_limit() {
    const CODEX: (&str, &str) = ("codex", "gpt-6.3-astra");
    const CLAUDE: (&str, &str) = ("claude", "claude-opus-5-5");
    const AGY: (&str, &str) = ("antigravity", "gemini-4-neon");
    const WRITE: &str = "Improve documentation";
    let edits = Some("auto-accept-edits");
    for (title, limit, (provider, model), arg) in [
        (WRITE, None, CODEX, "workspace-write"),
        (WRITE, None, CLAUDE, "acceptEdits"),
        (WRITE, None, AGY, "accept-edits"),
        (WRITE, edits, CODEX, "workspace-write"),
        (WRITE, edits, CLAUDE, "acceptEdits"),
        (WRITE, edits, AGY, "accept-edits"),
        ("[read-only] Review documentation", None, CODEX, "read-only"),
        ("[read-only] Review documentation", None, CLAUDE, "plan"),
        ("[read-only] Review documentation", None, AGY, "plan"),
        // The first word does not decide access. Only the prefix does.
        ("[read-only] Investigate crash", None, CODEX, "read-only"),
        ("[read-only] Investigate crash", Some("approval-required"), CLAUDE, "plan"),
        ("[portable read-only] Summarize PR", None, CODEX, "read-only"),
        (" [Portable Read-Only] Summarize PR", None, AGY, "plan"),
    ] {
        let (outcome, launched, _) = refill_permission(title, provider, model, limit);
        assert_eq!(outcome, "launched", "{title} {provider} {limit:?}");
        let (saved, args) = launched.unwrap();
        let ceiling = if title == WRITE { "auto_accept_edits" } else { "supervised" };
        assert_eq!(saved, ceiling, "{title} {provider}");
        assert!(args.iter().any(|a| a == arg), "{title} {provider}: {args:?}");
    }
    // A stricter limit starts nothing and leaves no parent thread or claim.
    for (provider, model) in [CODEX, CLAUDE, AGY] {
        assert_eq!(refill_permission(WRITE, provider, model, Some("approval-required")),
            (crate::managed::MODE_DENIED, None, true), "{provider}");
    }
}
