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
