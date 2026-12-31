//! Read-only PreToolUse advisory for the scheduler's latest refill observation.

use crate::core_compat::json::{parse_strict, JsonLimits};
use crate::core_compat::storage::{read_bytes_bounded, ReadState, MCP_MAX_BYTES};
use crate::dispatch_gate_hook::EVENT;
use crate::team_gate::{CONFIG_FILE, DAEMON_DIR};
use fw_core::secrets::looks_like_raw_secret;
use fw_core::slot_refill::{
    plan_refills, RefillCandidate, RefillPlacement, SlotRefill, SlotRefillPolicy, SlotSnapshot,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fmt::Write as _;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const STATE_FILE: &str = "slot_refill.json";
const AUTO_POLICY_FILE: &str = "auto-policy.json";
const MAX_AGE_SECS: u64 = 60;
const MAX_ASSIGNMENTS: usize = 8;
const MAX_ID_BYTES: usize = 64;

#[derive(Deserialize)]
struct Observation {
    observed_at: u64,
    snapshot: SlotSnapshot,
    candidates: Vec<RefillCandidate>,
    /// Settings the daemon resolved for this tick.
    #[serde(default)]
    summary: Value,
}

fn read_json(root: &Path, path: &Path, missing: Option<Value>) -> Option<Value> {
    let (raw, state) = read_bytes_bounded(path, Some(root), MCP_MAX_BYTES);
    if matches!(state, ReadState::Missing) {
        return missing;
    }
    parse_strict(&raw?, JsonLimits::strict(MCP_MAX_BYTES, 128)).ok()
}

/// Both the daemon and the advisory must reject a malformed RAM ceiling. Only
/// absence of the entire section allows engine settings to use the defaults.
pub fn policy(config: &Value) -> Option<SlotRefillPolicy> {
    const RAM_RANGE: std::ops::RangeInclusive<f64> = 1.0..=100.0;
    let Some(section) = config.as_object()?.get("slot_refill") else {
        return Some(SlotRefillPolicy::default());
    };
    // Preserve the prior rejection of explicit null for this omit-if-None field.
    if section
        .as_object()?
        .get("max_open_prs")
        .is_some_and(Value::is_null)
    {
        return None;
    }
    let policy = SlotRefillPolicy::deserialize(section).ok()?;
    (RAM_RANGE.contains(&policy.max_ram_pct)
        && fw_core::resource_scaling::valid_gate_pct(policy.effective_max_cpu_pct()))
    .then_some(policy)
}

// The standalone hook reads the persisted file before ToggleStore's managed
// overlay. Apply locked parents before their individual fields, as the store does.
fn effective_policy(
    config: &Value,
    toggles: &Value,
    managed: Option<&fw_core::managed_policy::ManagedPolicy>,
) -> Option<SlotRefillPolicy> {
    let mut policy = policy(config)?;
    let mut engine = toggles.get("engine_settings").cloned();
    if let Some(managed) = managed {
        for (path, setting) in &managed.settings {
            if !setting.locked && !toggles.is_null() {
                continue;
            }
            if path == "toggles.engine_settings" {
                engine = Some(setting.value.clone());
            } else if let Some(key) = path.strip_prefix("toggles.engine_settings.") {
                let engine = engine.get_or_insert_with(|| {
                    json!({"slot_refill": SlotRefill::default(), "limits": {}})
                });
                let (parent, field) = match key.split_once('.') {
                    Some((group @ ("slot_refill" | "limits"), field)) => {
                        let section = engine.as_object_mut()?.entry(group).or_insert_with(|| {
                            if group == "slot_refill" { json!(SlotRefill::default()) } else { json!({}) }
                        });
                        (section, field)
                    }
                    None if matches!(key, "slot_refill" | "limits") => (engine, key),
                    _ => continue,
                };
                parent
                    .as_object_mut()?
                    .insert(field.into(), setting.value.clone());
            }
        }
    }
    if let Some(engine) = engine {
        let ui: SlotRefill = serde_json::from_value(engine.get("slot_refill")?.clone()).ok()?;
        ui.apply_to(&mut policy);
        if let Some(limit) = engine
            .pointer("/limits/max_concurrent_agents")
            .filter(|v| !v.is_null())
        {
            let limit = usize::try_from(limit.as_u64()?).ok()?;
            policy.max_active_streams = Some(
                policy
                    .max_active_streams
                    .map_or(limit, |max| max.min(limit)),
            );
        }
        if let Some(limit) = engine
            .pointer("/limits/max_open_prs")
            .filter(|v| !v.is_null())
        {
            let limit = u32::try_from(limit.as_u64()?).ok()?;
            policy.max_open_prs = Some(
                policy
                    .max_open_prs
                    .map_or(limit, |max| max.min(limit)),
            );
        }
    }
    Some(policy)
}

/// The refill calculation is independent of tool input. Only the reply
/// format depends on the host, after applying any output size limit.
pub fn host_reply(output: Value, stdin: impl std::io::Read) -> Value {
    let Ok(bytes) = crate::guards::bounded(stdin, crate::dispatch_gate_hook::STDIN_MAX) else {
        return output;
    };
    crate::event::prefix(&bytes).0.reply(output)
}

/// This module is registered only for PreToolUse.
pub fn advisory(skill_dir: &Path) -> Option<Value> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    advisory_at(skill_dir, now)
}

fn advisory_at(skill_dir: &Path, now: u64) -> Option<Value> {
    let path = skill_dir.join(DAEMON_DIR).join("toggles.json");
    let toggles = read_json(skill_dir, &path, Some(Value::Null))?;
    let config = read_json(skill_dir, &skill_dir.join(CONFIG_FILE), Some(json!({})))?;
    let managed = fw_core::managed_policy::read_system_managed_policy().ok()?;
    let mut policy = effective_policy(&config, &toggles, managed.as_ref())?;
    if !policy.enabled {
        return None;
    }
    let observation = read_json(
        skill_dir,
        &skill_dir.join(DAEMON_DIR).join(STATE_FILE),
        None,
    )?;
    let observation = serde_json::from_value::<Observation>(observation).ok()?;
    if now.checked_sub(observation.observed_at)? > MAX_AGE_SECS {
        return None;
    }
    // The published flag can be a minute old, so also read the current policy.
    // Only an explicit true in both allows advice above the base target.
    let auto_policy_path = skill_dir.join(DAEMON_DIR).join(AUTO_POLICY_FILE);
    policy.dynamic_scaling_enabled &= observation.summary["dynamic_scaling_enabled"] == true
        && read_json(skill_dir, &auto_policy_path, None)
            .is_some_and(|auto| auto["auto_adjust_capabilities"] == true);
    // A cached observation can predate a pause. Verify <skill>/daemon and never follow redirects.
    if crate::dispatch_gate_hook::estop_active(skill_dir) {
        return None;
    }
    render(&policy, observation)
}

// Only public labels belong in context. Reject paths, URLs, control characters
// and arbitrary prose, and keep the complete identifier for each displayed task.
fn public_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= MAX_ID_BYTES
        && label.as_bytes()[0].is_ascii_alphanumeric()
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        && !looks_like_raw_secret(label, false)
}

fn render(policy: &SlotRefillPolicy, observation: Observation) -> Option<Value> {
    let plan = plan_refills(policy, &observation.snapshot, &observation.candidates);
    let mut context = String::new();
    for assignment in plan
        .assignments
        .iter()
        .filter(|assignment| {
            public_label(&assignment.task_id)
                && public_label(&assignment.pool)
                && match &assignment.placement {
                    RefillPlacement::Local => true,
                    RefillPlacement::Remote { host } => public_label(host),
                }
        })
        .take(MAX_ASSIGNMENTS)
    {
        let _ = write!(
            context,
            "\n- {} → {} (",
            assignment.task_id, assignment.pool
        );
        match &assignment.placement {
            RefillPlacement::Local => context.push_str("local)"),
            RefillPlacement::Remote { host } => {
                let _ = write!(context, "remote: {host})");
            }
        }
    }
    if context.is_empty() {
        return None;
    }
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": EVENT,
            "additionalContext": format!("Fleet Watch refill suggestions. Recheck admission before dispatch.{context}")
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fw_core::slot_refill::ProviderGateDecision;

    #[test]
    fn strict_policy_preserves_optional_field_rules() {
        for section in [
            json!({"extra": true}),
            json!({"max_open_prs": null}),
            json!([]),
        ] {
            assert!(super::policy(&json!({"slot_refill": section})).is_none());
        }
        let section = json!({"max_open_prs": 2, "max_active_streams": null});
        assert_eq!(
            super::policy(&json!({"slot_refill": section}))
                .unwrap()
                .max_open_prs,
            Some(2)
        );
    }

    fn policy() -> SlotRefillPolicy {
        SlotRefillPolicy {
            enabled: true,
            burn_mode_floor: 3,
            ..SlotRefillPolicy::default()
        }
    }

    fn observation() -> Observation {
        Observation {
            observed_at: 0,
            snapshot: SlotSnapshot {
                active_slots_per_pool: [("writers".into(), 2)].into(),
                active_slots_per_host: Default::default(),
                current_ram_pct: Some(50.0),
                current_cpu_pct: None,
                active_heavy_local: 0,
                provider_gates: [("codex".into(), ProviderGateDecision::Allow)].into(),
                burn_mode_providers: ["codex".into()].into(),
                serial_providers: Default::default(),
                active_conflict_keys: Default::default(),
                open_prs_count: None,
            },
            candidates: vec![RefillCandidate {
                task_id: "build-42".into(),
                priority: 1,
                required_pool: "writers".into(),
                provider: "codex".into(),
                is_heavy_local: false,
                remote_eligible: false,
                conflict_key: Some("C:/private/worktree".into()),
            }],
            summary: Value::Null,
        }
    }

    #[test]
    fn engine_limits_override_config_and_gate_burn_mode_advice() {
        let config = json!({"slot_refill":{"burn_mode_floor":3,"max_ram_pct":40}});
        let mut toggles = json!({"engine_settings":{"slot_refill":{
            "enabled":true,"min_active_streams":2,"max_active_streams":3,"max_ram_pct":61
        }}});
        let advise = |t: &Value| render(&effective_policy(&config, t, None)?, observation());
        assert!(advise(&toggles).is_some());
        let managed = fw_core::managed_policy::ManagedPolicy::parse(
            r#"{
            "schema_version":1,"organization":"Org","settings":{
                "toggles.engine_settings.slot_refill.max_ram_pct":{"locked":true,"value":50}
            }}"#,
        )
        .unwrap();
        assert!(render(
            &effective_policy(&config, &toggles, Some(&managed)).unwrap(),
            observation()
        )
        .is_none());
        for (field, value) in [
            ("max_active_streams", json!(2)),
            ("max_active_streams", json!(1)),
            ("max_ram_pct", json!(50)),
            ("max_ram_pct", json!(96)),
            ("max_ram_pct", json!("80")),
        ] {
            let mut updated = toggles.clone();
            updated["engine_settings"]["slot_refill"][field] = value;
            assert!(advise(&updated).is_none());
        }
        toggles["engine_settings"]["slot_refill"]["max_active_streams"] = Value::Null;
        assert!(advise(&toggles).is_some());
        toggles["engine_settings"]["limits"] = json!({"max_concurrent_agents":2});
        assert!(advise(&toggles).is_none());
    }

    #[test]
    fn locked_refill_fields_work_without_persisted_engine_settings() {
        let managed = fw_core::managed_policy::ManagedPolicy::parse(
            r#"{"schema_version":1,"organization":"Org","settings":{
                "toggles.engine_settings.slot_refill.enabled":{"locked":true,"value":true},
                "toggles.engine_settings.slot_refill.max_ram_pct":{"locked":true,"value":70}
            }}"#,
        ).unwrap();
        for toggles in [Value::Null, json!({}), json!({"engine_settings":{"limits":{}}})] {
            let policy = effective_policy(&json!({}), &toggles, Some(&managed)).unwrap();
            assert!(policy.enabled);
            assert_eq!(policy.target_slots_per_pool, 1);
            assert_eq!(policy.max_ram_pct, 70.0);
        }
    }

    #[test]
    fn disabled_policy_is_silent() {
        assert!(render(&SlotRefillPolicy::default(), observation()).is_none());
    }

    #[test]
    fn below_burn_floor_emits_only_pre_tool_context() {
        assert_eq!(
            render(&policy(), observation()),
            Some(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "additionalContext": "Fleet Watch refill suggestions. Recheck admission before dispatch.\n- build-42 → writers (local)"
                }
            }))
        );
        let mut state = observation();
        state
            .snapshot
            .active_slots_per_pool
            .insert("writers".into(), 3);
        assert!(render(&policy(), state).is_none());
    }

    #[test]
    fn unknown_or_high_ram_is_silent() {
        for ram in [None, Some(90.1)] {
            let mut state = observation();
            state.snapshot.current_ram_pct = ram;
            assert!(render(&policy(), state).is_none());
        }
    }

    #[test]
    fn held_and_stepping_down_providers_are_silent() {
        for gate in [ProviderGateDecision::Hold, ProviderGateDecision::StepDown] {
            let mut state = observation();
            state.snapshot.provider_gates.insert("codex".into(), gate);
            assert!(render(&policy(), state).is_none());
        }
    }

    #[test]
    fn heavy_candidate_can_be_recommended_for_a_remote_host() {
        let mut policy = policy();
        policy.remote_hosts.insert("worker-1".into(), 1);
        let mut state = observation();
        state.snapshot.active_heavy_local = policy.max_heavy_local;
        state
            .snapshot
            .active_slots_per_host
            .insert("worker-1".into(), 0);
        state.candidates[0].is_heavy_local = true;
        state.candidates[0].remote_eligible = true;
        let output = render(&policy, state).unwrap();
        assert!(output["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .ends_with("build-42 → writers (remote: worker-1)"));
    }

    #[test]
    fn advisory_caps_assignments_and_omits_unsafe_labels() {
        let mut policy = policy();
        policy.burn_mode_floor = 20;
        let mut state = observation();
        state.candidates[0].task_id = "../private".into();
        state.candidates[0].priority = 100;
        let template = state.candidates[0].clone();
        state.candidates.push(RefillCandidate {
            task_id: format!("ghp_{}", "a".repeat(24)),
            priority: 99,
            conflict_key: None,
            ..template.clone()
        });
        state
            .candidates
            .extend((0..10).map(|index| RefillCandidate {
                task_id: format!("work-{index}"),
                priority: -index,
                conflict_key: None,
                ..template.clone()
            }));
        let output = render(&policy, state).unwrap();
        let context = output["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert_eq!(context.lines().count(), 1 + MAX_ASSIGNMENTS);
        assert!(!context.contains("private"));
        assert!(context.ends_with("work-7 → writers (local)"));
    }

    #[test]
    fn advice_uses_the_published_serial_and_burn_providers() {
        let policy = SlotRefillPolicy { enabled: true, ..SlotRefillPolicy::default() };
        let lines = |burn: &[&str], serial: &[&str], active: usize| {
            let mut state = observation();
            state.snapshot.active_slots_per_pool = [("writers".into(), active)].into();
            state.snapshot.burn_mode_providers = burn.iter().map(|p| p.to_string()).collect();
            state.snapshot.serial_providers = serial.iter().map(|p| p.to_string()).collect();
            let candidate = state.candidates.remove(0);
            state.candidates = (1..=4)
                .map(|n| RefillCandidate { task_id: format!("work-{n}"), conflict_key: None, ..candidate.clone() })
                .collect();
            let plan = plan_refills(&policy, &state.snapshot, &state.candidates).assignments.len();
            let shown = render(&policy, state).map_or(0, |v| {
                v["hookSpecificOutput"]["additionalContext"].as_str().unwrap().lines().count() - 1
            });
            assert_eq!(shown, plan);
            shown
        };
        assert_eq!(lines(&[], &[], 0), 1);
        assert_eq!(lines(&["codex"], &[], 0), 2);
        assert_eq!(lines(&[], &["codex"], 0), 1);
        assert_eq!(lines(&[], &["codex"], 1), 0);
        assert_eq!(lines(&["codex"], &["codex"], 0), 1, "serial wins");
    }

    #[test]
    fn advice_above_base_needs_config_published_flag_and_auto_policy() {
        let base = std::env::temp_dir().join(format!(
            "fw-auto-refill-scale-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        let daemon = base.join(DAEMON_DIR);
        std::fs::create_dir_all(&daemon).unwrap();
        let now: u64 = 1_750_000_000;
        let on = r#"{"auto_adjust_capabilities":true}"#;
        // One stream is active at a base of one, so any advice comes from scale-up.
        let advises = |config: Option<bool>, published: Value, auto_policy: Option<&str>| {
            let mut section = json!({"enabled": true});
            if let Some(flag) = config {
                section["dynamic_scaling_enabled"] = json!(flag);
            }
            let config = json!({"slot_refill": section});
            std::fs::write(base.join(CONFIG_FILE), config.to_string()).unwrap();
            let doc = json!({
                "observed_at": now,
                "snapshot": {
                    "active_slots_per_pool": {"writers": 1}, "active_slots_per_host": {},
                    "current_ram_pct": 20.0, "current_cpu_pct": 10.0, "active_heavy_local": 0,
                    "provider_gates": {"codex": "allow"}, "burn_mode_providers": [],
                    "active_conflict_keys": []
                },
                "candidates": [{
                    "task_id": "build-42", "priority": 1, "required_pool": "writers",
                    "provider": "codex", "is_heavy_local": false, "remote_eligible": false,
                    "conflict_key": null
                }],
                "summary": published
            });
            std::fs::write(daemon.join(STATE_FILE), doc.to_string()).unwrap();
            let path = daemon.join(AUTO_POLICY_FILE);
            let _ = std::fs::remove_file(&path);
            if let Some(raw) = auto_policy {
                std::fs::write(&path, raw).unwrap();
            }
            advisory_at(&base, now).is_some()
        };
        let published = |flag: bool| json!({"dynamic_scaling_enabled": flag});
        assert!(advises(None, published(true), Some(on)));
        assert!(!advises(Some(false), published(true), Some(on)));
        assert!(!advises(None, published(false), Some(on)));
        for summary in [Value::Null, json!({}), json!({"dynamic_scaling_enabled": "true"})] {
            assert!(!advises(None, summary, Some(on)));
        }
        for raw in [
            None,
            Some("{"),
            Some("{}"),
            Some(r#"{"auto_adjust_capabilities":false}"#),
            Some(r#"{"auto_adjust_capabilities":"true"}"#),
        ] {
            assert!(!advises(None, published(true), raw), "{raw:?}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn advisory_honors_carried_observed_at_and_rejects_stale_missing_or_future() {
        let base = std::env::temp_dir().join(format!(
            "fw-auto-refill-age-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let daemon = base.join(DAEMON_DIR);
        std::fs::create_dir_all(&daemon).unwrap();
        std::fs::write(
            base.join(CONFIG_FILE),
            r#"{"slot_refill":{"enabled":true,"burn_mode_floor":3}}"#,
        )
        .unwrap();
        let state_path = daemon.join(STATE_FILE);
        let now: u64 = 1_750_000_000;

        let make_doc = |observed_at: Option<Value>| {
            let mut doc = json!({
                "snapshot": {
                    "active_slots_per_pool": {"writers": 2},
                    "active_slots_per_host": {},
                    "current_ram_pct": 50.0,
                    "active_heavy_local": 0,
                    "provider_gates": {"codex": "allow"},
                    "burn_mode_providers": ["codex"],
                    "active_conflict_keys": []
                },
                "candidates": [{
                    "task_id": "build-42",
                    "priority": 1,
                    "required_pool": "writers",
                    "provider": "codex",
                    "is_heavy_local": false,
                    "remote_eligible": false,
                    "conflict_key": null
                }]
            });
            if let Some(ts) = observed_at {
                doc["observed_at"] = ts;
            }
            doc
        };

        // Fresh sample: candidate outcome preserved.
        let sample_ts = now - 15;
        std::fs::write(&state_path, make_doc(Some(json!(sample_ts))).to_string()).unwrap();
        let out = advisory_at(&base, now).expect("fresh sample advises");
        assert!(out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("build-42 → writers (local)"));

        // A pause takes effect without waiting for the next publication.
        let sentinel = daemon.join("ESTOP");
        std::fs::write(&sentinel, []).unwrap();
        assert!(advisory_at(&base, now).is_none());
        std::fs::remove_file(&sentinel).unwrap();
        assert!(advisory_at(&base, now).is_some());
        std::fs::create_dir(&sentinel).unwrap();
        assert!(advisory_at(&base, now).is_none());
        std::fs::remove_dir(&sentinel).unwrap();
        let latch = fw_core::storage::estop_latch_path(&daemon).unwrap();
        std::fs::write(&latch, []).unwrap();
        assert!(advisory_at(&base, now).is_none());
        std::fs::remove_file(latch).unwrap();

        // Rewriting the same sample later does not extend its observed_at lifetime past 60s.
        std::fs::write(&state_path, make_doc(Some(json!(sample_ts))).to_string()).unwrap();
        assert!(advisory_at(&base, sample_ts + MAX_AGE_SECS + 1).is_none());

        // Rewritten 180-second-old sample (fresh file mtime, stale observed_at): zero suggestions.
        std::fs::write(&state_path, make_doc(Some(json!(now - 180))).to_string()).unwrap();
        assert!(advisory_at(&base, now).is_none());

        // Missing observed_at: zero suggestions.
        std::fs::write(&state_path, make_doc(None).to_string()).unwrap();
        assert!(advisory_at(&base, now).is_none());

        // Future-skewed observed_at: zero suggestions.
        for future in [now + 1, now + 10] {
            std::fs::write(&state_path, make_doc(Some(json!(future))).to_string()).unwrap();
            assert!(advisory_at(&base, now).is_none());
        }

        // Redirected <skill>/daemon symlink/junction fails closed even with a fresh sample.
        let decoy = base.join("decoy-daemon");
        std::fs::create_dir_all(&decoy).unwrap();
        std::fs::write(decoy.join(STATE_FILE), make_doc(Some(json!(sample_ts))).to_string()).unwrap();
        std::fs::remove_dir_all(&daemon).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&decoy, &daemon).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let status = std::process::Command::new("cmd")
                .creation_flags(0x08000000)
                .args(["/C", "mklink", "/J"])
                .arg(&daemon)
                .arg(&decoy)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
        }
        assert!(advisory_at(&base, now).is_none(), "redirected daemon dir must suppress advice");
        #[cfg(windows)]
        let _ = std::fs::remove_dir(&daemon);
        #[cfg(unix)]
        let _ = std::fs::remove_file(&daemon);

        let _ = std::fs::remove_dir_all(&base);
    }
}
