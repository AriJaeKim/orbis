use super::*;

#[test]
fn slot_refill_bad_config_clears_stale_plans_and_recovers() {
    let root = crate::storage::tests::temp_root("refill-config");
    let dir = root.join("daemon");
    crate::backlog::Ledger::open(&dir).unwrap();
    set(&dir, true);
    let config = root.join("config.json");
    let run = || {
        tick(
            &dir,
            &normal(),
            Some(epoch_now()),
            || Some(0),
            None,
            || Some(40.),
        )
    };
    assert_eq!(run().unwrap(), Outcome::Published);
    for bad in ["{", r#"{"slot_refill":{"enabled":"false"}}"#] {
        fs::write(&config, bad).unwrap();
        assert_eq!(summary(&dir)["source"], "config_error");
        assert!(summary(&dir)["enabled"].is_null());
        assert_eq!(run().unwrap(), Outcome::Cleared);
        assert!(!dir.join(OUTPUT_FILE).exists());
        fs::write(&config, "{}").unwrap();
        assert_eq!(run().unwrap(), Outcome::Published);
        assert_eq!(summary(&dir)["source"], "daemon_live");
    }
    set(&dir, false);
    assert_eq!(run().unwrap(), Outcome::Cleared);
    assert_eq!(summary(&dir)["source"], "disabled");
    assert_eq!(summary(&dir)["enabled"], false);
    fs::remove_file(&config).unwrap();
    fs::create_dir(&config).unwrap();
    assert_eq!(run().unwrap(), Outcome::Cleared);
    assert_eq!(summary(&dir)["dispatch_status"], "config_error");
}

#[test]
fn slot_refill_counts_local_job_roots_independently_of_cloud_streams() {
    use std::collections::HashMap;
    let mut rows = HashMap::from([
        (1, (None, jobs::heavy("codex", &["test".into()]))),
        (
            2,
            (None, jobs::heavy("ssh", &["cargo".into(), "build".into()])),
        ),
        (3, (None, jobs::heavy("cargo", &["metadata".into()]))),
    ]);
    assert_eq!(jobs::roots(&rows), Some(0));
    rows.insert(4, (Some(1), jobs::heavy("cargo", &["test".into()])));
    rows.insert(5, (Some(4), false));
    rows.insert(6, (Some(5), jobs::heavy("rustc", &[])));
    rows.insert(
        7,
        (None, jobs::heavy("python", &["tools/verify.py".into()])),
    );
    assert_eq!(jobs::roots(&rows), Some(2));
}

#[test]
fn slot_refill_unreadable_launcher_pressure_is_unknown() {
    for name in ["cargo", "python"] {
        assert_eq!(jobs::launcher_busy(name, &[]), None);
        assert_eq!(jobs::launcher_busy(name, &[name.into()]), Some(false));
    }
}

#[test]
fn slot_refill_python_distinguishes_interpreter_and_tool_flags() {
    let busy = |args: &[&str]| {
        jobs::heavy(
            "python",
            &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        )
    };
    assert!(busy(&["-m", "pytest", "-c", "pytest.ini"]));
    assert!(busy(&["-mpytest", "-c", "pytest.ini"]));
    assert!(!busy(&["-cpass", "train.py"]));
    assert!(busy(&["-I", "tools/verify.py", "-c"]));
    assert!(!busy(&["-I", "-c", "pytest"]));
}

#[test]
fn slot_refill_non_busy_parent_cycle_keeps_job_root() {
    let rows = std::collections::HashMap::from([
        (1, (Some(2), true)),
        (2, (Some(3), false)),
        (3, (Some(2), false)),
        (4, (Some(1), true)),
    ]);
    assert_eq!(jobs::roots(&rows), Some(1));
}

#[test]
fn slot_refill_busy_cycle_counts_once_and_excludes_descendants() {
    let mut rows = std::collections::HashMap::from([
        (1, (Some(2), true)),
        (2, (Some(3), true)),
        (3, (Some(2), true)),
    ]);
    assert_eq!(jobs::roots(&rows), Some(1));
    rows.insert(3, (Some(4), true));
    rows.insert(4, (Some(2), false));
    rows.insert(5, (None, true));
    assert_eq!(jobs::roots(&rows), Some(2));
}

#[test]
fn refill_resolves_snapshot_alias_holds_before_admission() {
    let status = json!({"provider_pacing_modes":{"antigravity":"hold"},
        "meters":{"gemini":{"ok":true,"primary":{"pct":1}}}});
    let gate = |t: &ToggleState| {
        pacing_gate_with_toggles(&status, &pacing_modes(&status, &Value::Null, t), Some(t), "gemini")
    };
    let mut t = ToggleState::default();
    assert_eq!(gate(&t), ProviderGateDecision::Hold);
    t.provider_pacing.entry("gemini".into()).or_default().mode = Some("normal".into());
    assert_eq!(gate(&t), ProviderGateDecision::Allow);
    t.provider_pacing.entry("antigravity".into()).or_default().mode = Some("hold".into());
    assert_eq!(gate(&t), ProviderGateDecision::Hold);
}

#[test]
fn slot_refill_invalid_external_cpu_clears_but_absent_or_null_is_unknown() {
    // None leaves the key out.
    let publish_cpu = |dir: &Path, cpu: Option<Value>| {
        let mut raw = json!({
            "observed_at": epoch_now(),
            "snapshot": {
                "active_slots_per_pool": {"writers": 1}, "active_slots_per_host": {},
                "current_ram_pct": 10.0, "active_heavy_local": 0,
                "provider_gates": {"codex": "allow"}, "burn_mode_providers": [],
                "active_conflict_keys": []
            },
            "candidates": []
        });
        if let Some(cpu) = cpu {
            raw["snapshot"]["current_cpu_pct"] = cpu;
        }
        fs::write(dir.join(INPUT_FILE), raw.to_string()).unwrap();
        publish_at(dir, epoch_now()).unwrap()
    };
    let dir = crate::storage::tests::temp_root("refill-external-cpu");
    let out = dir.join(OUTPUT_FILE);
    for (cpu, expected) in [
        (None, Value::Null),
        (Some(Value::Null), Value::Null),
        (Some(json!(0.0)), json!(0.0)),
        (Some(json!(100.0)), json!(100.0)),
    ] {
        assert_eq!(publish_cpu(&dir, cpu), Outcome::Published);
        let doc: Value = serde_json::from_slice(&fs::read(&out).unwrap()).unwrap();
        assert_eq!(doc["snapshot"]["current_cpu_pct"], expected);
    }
    for cpu in [json!("95"), json!(true), json!({"pct": 1}), json!(105.0), json!(-1.0)] {
        assert_eq!(publish_cpu(&dir, None), Outcome::Published);
        assert_eq!(publish_cpu(&dir, Some(cpu.clone())), Outcome::Cleared, "{cpu}");
        assert!(!out.exists(), "{cpu}");
    }

    // JSON has no NaN, so check the parsed form directly.
    publish_cpu(&dir, None);
    let (mut input, _) = fresh_input(&dir, epoch_now()).unwrap();
    input.snapshot.current_cpu_pct = Some(f64::NAN);
    assert!(sanitize(input).is_none());
}
