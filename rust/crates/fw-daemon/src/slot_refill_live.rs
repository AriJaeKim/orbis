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

pub(crate) fn occupancy(
    web: Option<&crate::web_host_routes::WebHostConfig>,
    sessions: Option<&crate::runner::SessionService>,
    has_runner: bool,
) -> Option<usize> {
    let threads = web.map_or(Some(0), |w| w.active_prompt_count())?;
    let delegates = if has_runner {
        sessions?.active_delegate_count()?
    } else {
        0
    };
    threads.checked_add(delegates)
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
    let mut rows = tx.prepare("SELECT id,priority,worktree FROM backlog_items WHERE status='todo' ORDER BY priority,seq LIMIT ?").ok()?;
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
    active: Option<usize>,
    ram: impl FnOnce() -> Option<f64>,
) -> io::Result<Outcome> {
    let now = epoch_now();
    let Some((t, policy, config)) = settings(dir).filter(|(_, p, _)| p.enabled) else {
        clear(dir)?;
        return Ok(Outcome::Cleared);
    };
    let sample = fresh_input(dir, now)
        .and_then(|(raw, at)| Some((sanitize(raw)?, at, "external_input")))
        .or_else(|| {
            Some((
                sanitize(local(dir, &t, &config, status, active, ram())?)?,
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
    let planned = plan_refills(&policy, &snapshot, &candidates)
        .assignments
        .len();
    let summary = json!({"enabled":true,"min_active_streams":target,"active_slots":active,
        "open_slots":active.map(|n|target.saturating_sub(n)),"planned_refills":planned,"source":source});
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
        let set = |enabled| {
            let patch = serde_json::from_value(json!({"engine_settings":{
                "disk_free_gb":50,"tailscale_enabled":false,"tailscale_hosts":"",
                "phone_https_bridge":false,"parallel_streams":null,
                "slot_refill":{"enabled":enabled,"min_active_streams":2},
                "limits":{"max_concurrent_agents":null,"max_open_prs":5,"max_backlog_items":null}
            }}))
            .unwrap();
            ToggleStore::new(&dir).apply_patch(&patch, 123).unwrap();
        };
        set(true);
        let run = |n, ram| tick(&dir, &json!({}), Some(n), || ram).unwrap();
        assert_eq!(run(1, Some(40.)), Outcome::Published);
        let s = summary(&dir);
        assert_eq!(s["source"], "daemon_live");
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
            tick(&dir, &status, Some(1), || Some(40.)).unwrap();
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
        set(false);
        assert_eq!(run(1, None), Outcome::Cleared);
        assert!(!dir.join(OUTPUT_FILE).exists());
        assert_eq!(summary(&dir)["source"], "disabled");
    }
}
