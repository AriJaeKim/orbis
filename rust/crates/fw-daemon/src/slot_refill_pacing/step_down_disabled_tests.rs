use super::*;

struct ResetSlot;

impl Drop for ResetSlot {
    fn drop(&mut self) {
        with_slot(|slot, _| *slot = store::Slot::default());
    }
}

fn check_disabled_without_lock(path: &std::path::Path) {
    let _reset = ResetSlot;
    let bind = || {
        with_slot(|slot, _| {
            *slot = store::Slot::default();
            slot.path = Some(path.to_owned());
        })
    };
    let now = Utc::now();
    bind();
    let toggles = ToggleState::default();
    let status = claude_status(86.0);
    assert!(!holds(&status, Some(&toggles), "claude", now));
    assert!(!path.with_extension("lock").exists());
    bind();
    let mut choice = decision(&[(Claude, OPUS, High), (Codex, SOL, High)]);
    apply(
        &mut choice,
        &toggles,
        &crate::http::Snapshot {
            status: &status.into(),
            providers: &Value::Null,
        },
        &crate::auto_task_routing::default_rules()[0],
        &AutoRoutePolicy::default(),
        now,
    );
    assert!(!path.with_extension("lock").exists());
}

#[test]
fn step_down_disabled_holds_and_apply_skip_inactive_files() {
    let dir = crate::storage::tests::TempDir::new("fw-step-down-inactive");
    let path = dir.path().join(store::FILE_NAME);
    for (name, band) in [("claude", "normal"), ("antigravity", "hard_hold")] {
        let file = json!({"version": 1, "providers": { (name): {
            "used": band, "gap": "normal", "entered_at_ms": 1, "last_transition_ms": 1
        }}});
        std::fs::write(&path, file.to_string()).unwrap();
        check_disabled_without_lock(&path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), file.to_string());
    }
    std::fs::write(&path, "{").unwrap();
    check_disabled_without_lock(&path);
}

#[test]
fn step_down_disabled_holds_and_apply_skip_an_empty_store() {
    let dir = crate::storage::tests::TempDir::new("fw-step-down-disabled");
    let path = dir.path().join(store::FILE_NAME);
    check_disabled_without_lock(&path);
    assert!(!path.exists());
    // The same disabled gate must still clear a hold saved by another daemon.
    let _reset = ResetSlot;
    with_slot(|slot, _| slot.path = Some(path.clone()));
    assert_eq!(Process::start(&path).observe(86.0, 1), HardHold);
    assert!(!holds(
        &claude_status(86.0),
        Some(&ToggleState::default()),
        "claude",
        Utc::now()
    ));
    assert_eq!(Process::start(&path).observe(83.0, 2), ModelDowngrade);
}
