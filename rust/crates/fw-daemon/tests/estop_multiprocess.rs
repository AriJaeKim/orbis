//! Multi-process integration test for Global ESTOP across directory replacement.
#![forbid(unsafe_code)]

use chrono::Utc;
use fw_daemon::{
    http::{BearerToken, Snapshot, route_with_live_services},
    live_routes::LiveServices,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn estop_request(live: &LiveServices, method: &str, body: &str) -> (u16, Value) {
    let raw = format!(
        "{method} /v1/estop HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let snap = Snapshot {
        status: &json!({}).into(),
        providers: &json!({}),
    };
    let resp = route_with_live_services(
        raw.as_bytes(),
        &snap,
        Some(live),
        Some(&BearerToken::new(TOKEN).unwrap()),
        Utc::now(),
    );
    let parsed: Value = serde_json::from_slice(&resp.body).unwrap();
    (resp.status, parsed)
}

struct OwnedTempDir(PathBuf);

impl OwnedTempDir {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!(
                "orbis-{prefix}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for OwnedTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn estop_multiprocess_child_clear() {
    let Ok(dir) = std::env::var("FW_TEST_ESTOP_CHILD_DIR") else {
        return;
    };
    let live = LiveServices::new().with_daemon_dir(Path::new(&dir));
    let (status, body) = estop_request(&live, "DELETE", "");
    assert_eq!(status, 200, "child DELETE failed: {body}");
    assert_eq!(
        body["active"], false,
        "child DELETE left ESTOP active: {body}"
    );
}

#[test]
fn estop_two_processes_resume_after_directory_replacement_and_clear() {
    let tmp = OwnedTempDir::new("estop-mp");
    let dir = tmp.path().join("daemon");
    let live = LiveServices::new().with_daemon_dir(&dir);

    // Process A engages ESTOP and holds the original directory handle in PAUSED.
    let (code, body) = estop_request(&live, "POST", r#"{"reason":"maintenance window"}"#);
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["active"], true);
    assert_eq!(body["reason"], "maintenance window");

    // External writer replaces the state directory while Process A is still running.
    fs::rename(&dir, tmp.path().join("daemon-old")).unwrap();
    fs::create_dir(&dir).unwrap();

    // Without an explicit DELETE, Process A MUST remain paused fail-closed.
    let (code, paused) = estop_request(&live, "GET", "");
    assert_eq!(code, 200, "{paused}");
    assert_eq!(paused["active"], true);

    // Independent OS Process B clears ESTOP on the replaced directory.
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "estop_multiprocess::estop_multiprocess_child_clear",
            "--nocapture",
        ])
        .env("FW_TEST_ESTOP_CHILD_DIR", &dir)
        .output()
        .expect("spawn child test process");
    assert!(
        child.status.success()
            && String::from_utf8_lossy(&child.stdout).contains("test result: ok. 1 passed"),
        "child clear process failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr),
    );

    // Process A (still holding its stale original handle) observes the shared
    // clear generation written by Process B and resumes cleanly.
    let (code, resumed) = estop_request(&live, "GET", "");
    assert_eq!(code, 200, "{resumed}");
    assert_eq!(resumed["active"], false);

    // Durable audit log on the replaced dir records Process B's clearance.
    let audit = fs::read_to_string(dir.join("estop-audit.jsonl")).unwrap();
    let entries: Vec<Value> = audit
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        entries
            .iter()
            .any(|e| e["action"] == "clear" && e["outcome"] == "ok" && e["active"] == false),
        "expected durable clear audit entry, got {entries:?}"
    );

    // Replacing a manually paused directory WITHOUT DELETE must still fail closed.
    fs::write(dir.join("ESTOP"), b"").unwrap();
    assert_eq!(estop_request(&live, "GET", "").1["active"], true);
    fs::rename(&dir, tmp.path().join("daemon-old-2")).unwrap();
    fs::create_dir(&dir).unwrap();
    assert_eq!(estop_request(&live, "GET", "").1["active"], true);
    assert_eq!(estop_request(&live, "DELETE", "").1["active"], false);
}
