use serde_json::json;
use std::{
    fs,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub fn with_tick(check: impl FnOnce(&std::path::Path, i64)) {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let now = stamp.as_secs() as i64;
    let base = std::env::temp_dir();
    #[cfg(unix)]
    let base = base.canonicalize().unwrap();
    let root = base.join(format!(
        "pace-{}-{}",
        std::process::id(),
        stamp.as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    let dir = root.join("daemon");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("balance_input.json"), "{}").unwrap();
    let stop = AtomicBool::new(false);
    fw_daemon::runtime::run_with_poll(&dir, Duration::from_secs(30), &stop, || {
        stop.store(true, Ordering::Relaxed);
        Ok(json!({"error":"no current Claude usage reading","meters":{
            "claude":{"ok":false,"stale":true,"as_of":now-3600,
                "five_hour":{"pct":1,"resets_at_epoch":now+600},
                "seven_day":{"pct":16,"resets_at_epoch":now+86400}},
            "codex":{"ok":true,"stale":false,"as_of":now-20,"plan_type":"pro",
                "five_hour_applicable":false,
                "weekly":{"pct":37,"window_min":10080,"resets_at_epoch":now+302400}},
            "gemini":{"ok":true,"stale":false,"as_of":now-120,
                "primary":{"pct":3.13,"window_min":300,"resets_at_epoch":now+3600},
                "secondary":{"pct":19.62,"window_min":10080,"resets_at_epoch":now+86400}}
        }}))
    })
    .unwrap();
    assert!(dir.join("balance_input.json").is_file());
    check(&root, now + 1);
    fs::remove_dir_all(root).unwrap();
}
