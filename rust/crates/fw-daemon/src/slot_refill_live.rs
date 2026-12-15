//! Local observations use one shared pool because backlog rows have no provider affinity.
use super::*;
use crate::toggles::{ToggleState, ToggleStore};
use fw_core::slot_refill::{ProviderGateDecision, SlotRefillPolicy, plan_refills};
use rusqlite::{Connection, OpenFlags};

fn settings(dir: &Path) -> Option<(ToggleState, SlotRefillPolicy, Value)> {
    let t = ToggleStore::new(dir).load().ok()?;
    let root = dir.parent()?;
    verify_dir_no_reparse(root).ok()?;
    let limits = fw_core::json::Limits::default();
    let config = read(&root.join("config.json"), limits.max_bytes)
        .ok()
        .and_then(|b| fw_core::json::parse_strict(&b, limits).ok())
        .unwrap_or_default();
    let mut policy: SlotRefillPolicy =
        serde_json::from_value(config[CONFIG_KEY].clone()).unwrap_or_default();
    if let Some(engine) = &t.engine_settings {
        policy.enabled = engine.slot_refill.enabled;
        policy.target_slots_per_pool = engine.slot_refill.min_active_streams.get() as usize;
    }
    Some((t, policy, config))
}

pub(crate) fn enabled(dir: &Path) -> bool {
    settings(dir).is_some_and(|(_, p, _)| p.enabled)
}

pub(crate) fn prompt_count(web: Option<&crate::web_host_routes::WebHostConfig>) -> Option<usize> {
    web?.active_prompt_count()
}

fn backlog(dir: &Path, provider: &str, input: &mut Input) -> Option<()> {
    use crate::storage::regular_exists_no_follow;
    let path = dir.join("backlog.sqlite3");
    if !regular_exists_no_follow(&path).ok()? {
        return Some(());
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        regular_exists_no_follow(&dir.join(format!("backlog.sqlite3{suffix}"))).ok()?;
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .ok()?;
    db.busy_timeout(std::time::Duration::from_millis(100))
        .ok()?;
    let tx = db.transaction().ok()?;
    let mut keys = tx.prepare("SELECT DISTINCT worktree FROM backlog_items WHERE status='in_progress' AND worktree IS NOT NULL LIMIT ?").ok()?;
    input.snapshot.active_conflict_keys = keys
        .query_map([(MAX_KEYS + 1) as i64], |r| r.get(0))
        .ok()?
        .collect::<rusqlite::Result<_>>()
        .ok()?;
    let mut rows = tx
        .prepare(
            "SELECT id,priority,worktree FROM backlog_items q
        WHERE status='todo' AND terminal_receipt_json IS NULL
        AND NOT EXISTS (SELECT 1 FROM backlog_items a
            WHERE a.status='in_progress' AND a.repo=q.repo COLLATE NOCASE)
        ORDER BY priority,seq LIMIT ?",
        )
        .ok()?;
    input.candidates = rows
        .query_map([MAX_CANDIDATES as i64], |row| {
            Ok(RefillCandidate {
                task_id: row.get(0)?,
                priority: match row.get::<_, String>(1)?.as_str() {
                    "P0" => 4,
                    "P1" => 3,
                    "P2" => 2,
                    _ => 1,
                },
                required_pool: "local".into(),
                provider: provider.into(),
                is_heavy_local: false,
                remote_eligible: false,
                conflict_key: row.get(2)?,
            })
        })
        .ok()?
        .collect::<rusqlite::Result<_>>()
        .ok()?;
    Some(())
}

fn local(
    dir: &Path,
    t: &ToggleState,
    config: &Value,
    status: &Value,
    active: Option<usize>,
    ram: Option<f64>,
) -> Option<Input> {
    let provider = t
        .default_schedule_provider
        .as_deref()
        .filter(|p| *p != "auto")
        .unwrap_or("codex");
    let mut modes = json!({"provider_pacing_modes":status["provider_pacing_modes"]});
    crate::runtime::overlay_persisted_pacing_modes(&mut modes, config, Some(t));
    let gate = match modes["provider_pacing_modes"][provider].as_str() {
        Some("hold") => ProviderGateDecision::Hold,
        Some("slow" | "step_down") => ProviderGateDecision::StepDown,
        _ => ProviderGateDecision::Allow,
    };
    let mut input = Input {
        snapshot: SlotSnapshot {
            active_slots_per_pool: active.map(|n| ("local".into(), n)).into_iter().collect(),
            active_slots_per_host: active.map(|n| ("local".into(), n)).into_iter().collect(),
            current_ram_pct: ram,
            active_heavy_local: active.unwrap_or_default(),
            provider_gates: [(provider.into(), gate)].into(),
            burn_mode_providers: t
                .providers
                .iter()
                .filter(|(_, v)| v.burn_mode)
                .map(|(k, _)| k.clone())
                .collect(),
            active_conflict_keys: Default::default(),
        },
        candidates: vec![],
    };
    if modes["provider_pacing_modes"][provider] == "burn" {
        input.snapshot.burn_mode_providers.insert(provider.into());
    }
    backlog(dir, provider, &mut input)?;
    Some(input)
}

pub(crate) fn tick(
    dir: &Path,
    status: &Value,
    prompts: Option<usize>,
    sessions: Option<&crate::runner::SessionService>,
    ram: impl FnOnce() -> Option<f64>,
) -> io::Result<Outcome> {
    let now = epoch_now();
    let Some((t, policy, config)) = settings(dir).filter(|(_, p, _)| p.enabled) else {
        clear(dir)?;
        return Ok(Outcome::Cleared);
    };
    let ram = ram();
    let active = prompts.and_then(|count| match sessions {
        Some(svc) => count.checked_add(svc.refill_delegate_count(None)?),
        None => Some(count),
    });
    let automatic = t
        .engine_settings
        .as_ref()
        .is_some_and(|e| e.slot_refill.enabled);
    let sample = (!automatic)
        .then(|| fresh_input(dir, now))
        .flatten()
        .and_then(|(raw, at)| Some((sanitize(raw)?, at, "external_input")))
        .or_else(|| {
            Some((
                sanitize(local(dir, &t, &config, status, active, ram)?)?,
                now,
                "daemon_live",
            ))
        });
    let Some(((snapshot, candidates), at, source)) = sample else {
        clear(dir)?;
        return Ok(Outcome::Cleared);
    };
    let counts = &snapshot.active_slots_per_pool;
    let active =
        (!counts.is_empty()).then(|| counts.values().copied().fold(0usize, usize::saturating_add));
    let target = policy.target_slots_per_pool;
    let assignments = plan_refills(&policy, &snapshot, &candidates).assignments;

    let cap = t
        .engine_settings
        .as_ref()
        .and_then(|e| e.limits.max_concurrent_agents)
        .map_or(target, |n| target.min(n.get() as usize));
    let planned = active.map_or(0, |n| assignments.len().min(cap.saturating_sub(n)));
    let mut launched = 0;
    let dispatch_status = match (automatic, sessions, active) {
        (false, _, _) => "advisory",
        (_, _, None) => "occupancy_unavailable",
        (_, None, _) => "executor_unavailable",
        _ if !ram.is_some_and(|r| (0.0..90.0).contains(&r)) => "ram_guard",
        (_, Some(svc), Some(n)) if n < cap && planned > 0 => {
            let mut outcome = "idle";
            if let Ok(mut db) = crate::backlog::Ledger::open(dir) {
                // A ledger conflict must not spend a slot. Check policy independently
                // in planner order, then let the transaction check earlier claims.
                let mut queue: Vec<_> = candidates.iter().collect();
                queue.sort_by_key(|c| (std::cmp::Reverse(c.priority), &c.task_id));
                for candidate in queue {
                    if launched >= cap - n {
                        break;
                    }
                    if plan_refills(&policy, &snapshot, std::slice::from_ref(candidate))
                        .assignments
                        .is_empty()
                    {
                        continue;
                    }
                    outcome = db
                        .refill(
                            &candidate.task_id,
                            cap.saturating_sub(prompts.unwrap_or_default()),
                            svc,
                            &candidate.provider,
                            t.default_schedule_model.as_deref().unwrap_or(
                                match candidate.provider.as_str() {
                                    "claude" => "sonnet",
                                    "gemini" => "gemini-2.5-pro",
                                    _ => "gpt-5.3-codex",
                                },
                            ),
                        )
                        .unwrap_or("ledger_error");
                    if outcome == "launched" {
                        launched += 1
                    } else if outcome != "conflict" {
                        break;
                    }
                }
                if launched > 0 && outcome == "conflict" {
                    "launched"
                } else {
                    outcome
                }
            } else {
                "ledger_error"
            }
        }
        _ => "idle",
    };
    let active = active.map(|n| n.saturating_add(launched));
    let candidates = if launched > 0 { vec![] } else { candidates };
    let summary = json!({"dispatch_status":dispatch_status,"launched":launched,"enabled":true,"min_active_streams":target,"active_slots":active,
        "open_slots":active.map(|n|cap.saturating_sub(n)),"planned_refills":planned,"source":source});
    let doc = json!({"observed_at":at.floor() as u64,"snapshot":snapshot,"candidates":candidates,"summary":summary});
    atomic(&dir.join(OUTPUT_FILE), &serde_json::to_vec(&doc)?, None)?;
    Ok(Outcome::Published)
}

pub(crate) fn summary(dir: &Path) -> Value {
    let policy = settings(dir).map(|(_, p, _)| p).unwrap_or_default();
    let target = policy.target_slots_per_pool;
    if policy.enabled
        && let Ok(bytes) = read(&dir.join(OUTPUT_FILE), MAX_INPUT_BYTES * 2)
        && let Ok(doc) = serde_json::from_slice::<Value>(&bytes)
        && let Some(at) = doc["observed_at"].as_f64()
        && (0.0..=MAX_INPUT_AGE_S).contains(&(epoch_now() - at))
        && doc["summary"]["min_active_streams"] == target
    {
        let s = &doc["summary"];
        return json!({
            "enabled": true, "min_active_streams": target,
            "dispatch_status":s["dispatch_status"],"launched":s["launched"].as_u64(),
            "active_slots": s["active_slots"].as_u64(),
            "open_slots": s["open_slots"].as_u64(),
            "planned_refills": s["planned_refills"].as_u64(),
            "source": if s["source"] == "external_input" {"external_input"} else {"daemon_live"}
        });
    }
    json!({"enabled":policy.enabled,"min_active_streams":target,"active_slots":null,"open_slots":null,
        "planned_refills":null,"source":if policy.enabled {"daemon_live"}else{"disabled"}})
}

#[cfg(test)]
mod tests {
    use super::*;
    fn set(dir: &Path, enabled: bool) {
        let patch = serde_json::from_value(json!({"engine_settings":{
            "disk_free_gb":50,"tailscale_enabled":false,"tailscale_hosts":"",
            "phone_https_bridge":false,"parallel_streams":null,
            "slot_refill":{"enabled":enabled,"min_active_streams":2},
            "limits":{"max_concurrent_agents":null,"max_open_prs":5,"max_backlog_items":null}
        }}))
        .unwrap();
        ToggleStore::new(dir).apply_patch(&patch, 123).unwrap();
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
            tick(&dir, &Value::Null, Some(prompts), Some(svc), || Some(40.)).unwrap()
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
        enqueue("blocked", "P0", "todo", Some("workspace/child"));
        let free = enqueue("free", "P1", "todo", None);
        set(&dir, true);
        let runner = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
        tick(&dir, &Value::Null, Some(1), Some(&svc), || Some(40.)).unwrap();
        let runs = runner.recorded_runs();
        assert_eq!(runs.len(), 1);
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
                title: "private title".into(),
                branch: Some("queue".into()),
                ..Default::default()
            })
            .unwrap();
        set(&dir, true);
        let run = |n, ram| tick(&dir, &json!({}), Some(n), None, || ram).unwrap();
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
        for mode in ["hold", "slow"] {
            let status = json!({"provider_pacing_modes":{"codex":mode}});
            tick(&dir, &status, Some(1), None, || Some(40.)).unwrap();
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
                title: "task".into(),
                branch: Some("queue".into()),
                ..Default::default()
            })
            .unwrap();
        set(&dir, true);

        let runner = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
        let run = |n, ram| tick(&dir, &Value::Null, n, Some(&svc), || Some(ram)).unwrap();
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
        tick(&dir, &Value::Null, prompt_count(None), None, || Some(40.)).unwrap();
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
                [other],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "todo"
        );
    }
}
