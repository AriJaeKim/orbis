use super::*;

fn policy() -> SlotRefillPolicy {
    SlotRefillPolicy {
        enabled: true,
        ..SlotRefillPolicy::default()
    }
}

/// RAM 70 and CPU 60 sit between the step-down band and the first headroom step.
fn snapshot() -> SlotSnapshot {
    SlotSnapshot {
        active_slots_per_pool: BTreeMap::from([("writers".into(), 0), ("reviewers".into(), 0)]),
        active_slots_per_host: BTreeMap::new(),
        current_ram_pct: Some(70.0),
        current_cpu_pct: Some(60.0),
        active_heavy_local: 0,
        provider_gates: BTreeMap::from([
            ("codex".into(), ProviderGateDecision::Allow),
            ("claude".into(), ProviderGateDecision::Allow),
        ]),
        burn_mode_providers: BTreeSet::from(["codex".into()]),
        serial_providers: BTreeSet::new(),
        active_conflict_keys: BTreeSet::new(),
        open_prs_count: None,
    }
}

fn queue(provider: &str) -> Vec<RefillCandidate> {
    (1..=8)
        .map(|index| RefillCandidate {
            task_id: format!("{provider}-{index}"),
            priority: 10 - index,
            required_pool: "writers".into(),
            provider: provider.into(),
            is_heavy_local: true,
            remote_eligible: false,
            conflict_key: None,
        })
        .collect()
}

fn starts(policy: &SlotRefillPolicy, snapshot: &SlotSnapshot, queue: &[RefillCandidate]) -> usize {
    plan_refills(policy, snapshot, queue).assignments.len()
}

#[test]
fn burn_default_floor_plans_two_streams_in_one_pass() {
    let policy = policy();
    assert_eq!(policy.burn_mode_floor, DEFAULT_BURN_MODE_FLOOR_STREAMS);
    assert_eq!(starts(&policy, &snapshot(), &queue("codex")), 2);
    // A provider outside burn mode keeps the normal target of one.
    assert_eq!(starts(&policy, &snapshot(), &queue("claude")), 1);
    // Running work, including user prompts, counts against the same floor.
    let mut busy = snapshot();
    busy.active_slots_per_pool.insert("writers".into(), 1);
    assert_eq!(starts(&policy, &busy, &queue("codex")), 1);
}

#[test]
fn explicit_burn_floor_of_one_is_kept() {
    let mut policy: SlotRefillPolicy =
        serde_json::from_str(r#"{"enabled":true,"burn_mode_floor":1}"#).unwrap();
    assert_eq!(policy.burn_mode_floor, 1);
    assert_eq!(starts(&policy, &snapshot(), &queue("codex")), 1);
    SlotRefill::default().apply_to(&mut policy);
    assert_eq!(policy.burn_mode_floor, 1);
    let ui = SlotRefill {
        burn_min_streams: NonZeroU32::new(2),
        ..SlotRefill::default()
    };
    ui.apply_to(&mut policy);
    assert_eq!(policy.burn_mode_floor, 2);
}

#[test]
fn burn_min_streams_must_fit_the_stream_maximum() {
    let refill = |burn, max| SlotRefill {
        burn_min_streams: NonZeroU32::new(burn),
        max_active_streams: NonZeroU32::new(max),
        ..SlotRefill::default()
    };
    assert!(refill(3, 0).valid());
    assert!(refill(3, 3).valid());
    assert!(!refill(3, 2).valid());
    assert!(!refill(MAX_ENGINE_COUNT + 1, 0).valid());
    let unset = serde_json::to_value(SlotRefill::default()).unwrap();
    assert!(unset.get("burn_min_streams").is_none());
}

#[test]
fn burn_steps_down_to_one_near_ram_or_cpu_gate() {
    let policy = policy();
    for (ram, cpu, expected) in [
        (Some(70.0), Some(60.0), 2),
        (Some(86.0), Some(60.0), 1),
        (Some(70.0), Some(82.0), 1),
        (Some(90.0), Some(60.0), 0),
        (Some(70.0), Some(85.0), 0),
        (None, Some(60.0), 0),
    ] {
        let snapshot = SlotSnapshot {
            current_ram_pct: ram,
            current_cpu_pct: cpu,
            ..snapshot()
        };
        let planned = starts(&policy, &snapshot, &queue("codex"));
        assert_eq!(planned, expected, "RAM {ram:?} CPU {cpu:?}");
    }
}

#[test]
fn headroom_never_raises_heavy_jobs_past_the_shared_cap() {
    let heavy = |max_heavy_local, ram| {
        SlotRefillPolicy {
            max_heavy_local,
            ..policy()
        }
        .effective_max_heavy_local(Some(ram), Some(10.0))
        .effective_slots
    };
    assert_eq!(heavy(12, 10.0), MAX_SCALED_HEAVY_JOBS);
    assert_eq!(heavy(20, 10.0), 20);
    assert_eq!(heavy(2, 86.0), 1);
}

#[test]
fn serial_provider_needs_an_idle_host_and_gets_one_slot() {
    // Idle host readings would give a normal provider several slots.
    let mut serial = SlotSnapshot {
        current_ram_pct: Some(20.0),
        current_cpu_pct: Some(10.0),
        burn_mode_providers: BTreeSet::new(),
        serial_providers: BTreeSet::from(["codex".into()]),
        ..snapshot()
    };
    assert!(starts(&policy(), &serial, &queue("claude")) > 1);
    assert_eq!(starts(&policy(), &serial, &queue("codex")), 1);
    // Work in any pool keeps the host busy.
    serial
        .active_slots_per_pool
        .insert("reviewers".into(), 1);
    assert_eq!(starts(&policy(), &serial, &queue("codex")), 0);
    assert!(starts(&policy(), &serial, &queue("claude")) > 0);
}

#[test]
fn snapshot_without_serial_providers_deserializes() {
    let mut old = serde_json::to_value(snapshot()).unwrap();
    old.as_object_mut().unwrap().remove("serial_providers");
    let parsed: SlotSnapshot = serde_json::from_value(old).unwrap();
    assert_eq!(parsed, snapshot());
}
