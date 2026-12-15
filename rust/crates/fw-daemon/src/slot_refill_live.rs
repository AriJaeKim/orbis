//! Local observations use one shared pool because backlog rows have no provider affinity.
use super::*;
use crate::toggles::{ToggleState, ToggleStore};
use fw_core::slot_refill::{ProviderGateDecision, SlotRefillPolicy, plan_refills};
use rusqlite::{Connection, OpenFlags};

const LOCAL_POOL: &str = "local";

fn settings(dir: &Path) -> Option<(ToggleState, SlotRefillPolicy, Value)> {
    let t = ToggleStore::new(dir).load().ok()?;
    let root = dir.parent()?;
    verify_dir_no_reparse(root).ok()?;
    let limits = fw_core::json::Limits::default();
    let config = match read(&root.join("config.json"), limits.max_bytes) {
        Ok(bytes) => fw_core::json::parse_strict(&bytes, limits).ok()?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => json!({}),
        Err(_) => return None,
    };
    let mut policy = fw_hooks::auto_refill::policy(&config)?;
    if let Some(engine) = &t.engine_settings {
        engine.slot_refill.apply_to(&mut policy);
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
                required_pool: LOCAL_POOL.into(),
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

// A hold on any provider alias must also stop work assigned to its canonical name.
fn pacing_gate(status: &Value, modes: &Value, provider: &str) -> ProviderGateDecision {
    use crate::web_host_routes::{endpoint_is_held, provider_name_aliases};
    if endpoint_is_held(status, &Value::Null, None, provider)
        || endpoint_is_held(modes, &Value::Null, None, provider)
    {
        return ProviderGateDecision::Hold;
    }
    let mut decision = ProviderGateDecision::Hold;
    for name in std::iter::once(provider).chain(provider_name_aliases(provider).iter().copied()) {
        let meter = &status["meters"][name];
        // Persisted preferences may restrict live evidence, but cannot supply it.
        for mode in [
            &status["provider_pacing_modes"][name],
            &meter["pacing_mode"],
            &modes["provider_pacing_modes"][name],
        ] {
            if matches!(mode.as_str(), Some("slow" | "step_down")) {
                return ProviderGateDecision::StepDown;
            }
        }
        if meter["hold"] == false
            || [
                &status["provider_pacing_modes"][name],
                &meter["pacing_mode"],
            ]
            .iter()
            .any(|m| matches!(m.as_str(), Some("normal" | "burn" | "catch_up")))
        {
            decision = ProviderGateDecision::Allow;
        }
    }
    decision
}

fn refill_provider(t: &ToggleState) -> &str {
    t.default_schedule_provider
        .as_deref()
        .filter(|p| *p != "auto")
        .unwrap_or("codex")
}

fn local(
    dir: &Path,
    t: &ToggleState,
    config: &Value,
    status: &Value,
    active: Option<usize>,
    ram: Option<f64>,
) -> Option<Input> {
    let provider = refill_provider(t);
    let mut modes = json!({"provider_pacing_modes":status["provider_pacing_modes"]});
    crate::runtime::overlay_persisted_pacing_modes(&mut modes, config, Some(t));
    let mut gates = BTreeMap::new();
    for key in modes["provider_pacing_modes"]
        .as_object()
        .into_iter()
        .flat_map(|map| map.keys())
        .map(String::as_str)
        .chain(std::iter::once(provider))
    {
        gates.insert(key.to_owned(), pacing_gate(status, &modes, key));
    }
    let mut input = Input {
        snapshot: SlotSnapshot {
            active_slots_per_pool: active.map(|n| (LOCAL_POOL.into(), n)).into_iter().collect(),
            active_slots_per_host: active.map(|n| (LOCAL_POOL.into(), n)).into_iter().collect(),
            current_ram_pct: ram,
            active_heavy_local: active.unwrap_or_default(),
            provider_gates: gates,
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
    status_observed_at: Option<f64>,
    mut sample_prompts: impl FnMut() -> Option<usize>,
    sessions: Option<&crate::runner::SessionService>,
    mut sample_ram: impl FnMut() -> Option<f64>,
) -> io::Result<Outcome> {
    crate::execution_journal::reconcile(dir)?;
    if let Some(svc) = sessions {
        let store = svc.thread_store().lock().map_err(|_| io::Error::other("store poisoned"))?.clone();
        if crate::backlog::reconcile_refills(&store)?.interrupted {
            svc.recover_completions().map_err(io::Error::other)?;
        }
    }
    let now = epoch_now();
    let Some((t, policy, config)) = settings(dir).filter(|(_, p, _)| p.enabled) else {
        clear(dir)?;
        return Ok(Outcome::Cleared);
    };
    let mut ram = sample_ram();
    let active = sample_prompts().and_then(|count| match sessions {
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
            let at = status_observed_at?;
            if !status["error"].is_null() || !(0.0..=MAX_INPUT_AGE_S).contains(&(now - at)) {
                return None;
            }
            Some((
                sanitize(local(dir, &t, &config, status, active, ram)?)?,
                at,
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

    let burn_mode = snapshot.burn_mode_providers.contains(refill_provider(&t));
    let cap = crate::engine_limits_gate::refill_capacity(&t, &policy, automatic && burn_mode);
    let planned = active.map_or(0, |n| assignments.len().min(cap.saturating_sub(n)));
    let mut current = active;
    let mut launched = 0;
    let dispatch_status = match (automatic, sessions, active) {
        (false, _, _) => "advisory",
        (_, _, None) => "occupancy_unavailable",
        (_, None, _) => "executor_unavailable",
        _ if !policy.allows_ram(ram) => "ram_guard",
        (_, Some(svc), Some(n)) if n < cap && planned > 0 => {
            let mut outcome = "idle";
            if let Ok(mut db) = crate::backlog::Ledger::open(dir) {
                // A ledger conflict must not spend a slot. Check policy independently
                // in planner order, then let the transaction check earlier claims.
                let mut queue: Vec<_> = candidates.iter().collect();
                queue.sort_by_key(|c| (std::cmp::Reverse(c.priority), &c.task_id));
                for candidate in queue {
                    if launched >= planned {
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
                            |delegates| {
                                current = sample_prompts().and_then(|n| n.checked_add(delegates));
                                ram = sample_ram();
                                crate::engine_limits_gate::admit_refill(&policy, cap, current, ram)
                            },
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
                        launched += 1;
                        current = current.map(|n| n.saturating_add(1));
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
    let refresh =
        automatic && (launched > 0 || current != active || ram != snapshot.current_ram_pct);
    let active = current;
    // Re-read the queue after claims so the hook sees the new occupancy and
    // conflict keys, and only work that is still queued.
    let (snapshot, candidates) = if refresh {
        let Some(updated) = local(dir, &t, &config, status, active, ram).and_then(sanitize) else {
            clear(dir)?;
            return Ok(Outcome::Cleared);
        };
        updated
    } else {
        (snapshot, candidates)
    };
    let summary = json!({"dispatch_status":dispatch_status,"launched":launched,"enabled":true,"min_active_streams":target,"active_slots":active,
        "max_active_streams":policy.max_active_streams,"max_ram_pct":policy.max_ram_pct,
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
        && doc["summary"]["max_active_streams"] == json!(policy.max_active_streams)
        && doc["summary"]["max_ram_pct"].as_f64() == Some(policy.max_ram_pct)
    {
        let s = &doc["summary"];
        return json!({
            "enabled": true, "min_active_streams": target,
            "max_active_streams": policy.max_active_streams, "max_ram_pct": policy.max_ram_pct,
            "dispatch_status":s["dispatch_status"],"launched":s["launched"].as_u64(),
            "active_slots": s["active_slots"].as_u64(),
            "open_slots": s["open_slots"].as_u64(),
            "planned_refills": s["planned_refills"].as_u64(),
            "source": if s["source"] == "external_input" {"external_input"} else {"daemon_live"}
        });
    }
    json!({"enabled":policy.enabled,"min_active_streams":target,"active_slots":null,"open_slots":null,
        "max_active_streams":policy.max_active_streams,"max_ram_pct":policy.max_ram_pct,
        "planned_refills":null,"source":if policy.enabled {"daemon_live"}else{"disabled"}})
}

#[cfg(test)]
mod tests {
    use super::*;
    fn normal() -> Value {
        json!({"provider_pacing_modes":{"codex":"normal"}})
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
        enqueue("blocked", "P0", "todo", Some("workspace/child"));
        let free = enqueue("free", "P1", "todo", None);
        set(&dir, true);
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
        assert_eq!(published["candidates"][0]["task_id"], id);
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
        let status = json!({"provider_pacing_modes":{"codex":"burn"}});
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
