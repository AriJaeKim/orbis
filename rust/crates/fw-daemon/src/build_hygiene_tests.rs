use super::*;
use crate::{
    http::{BearerToken, Snapshot, route_with_live_services},
    live_routes::LiveServices,
    storage::tests::TempDir,
};
use std::fs;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn send(dir: &Path, method: &str, route: &str, body: Value, auth: bool, status: u16) -> Value {
    let services = LiveServices::new().with_daemon_dir(dir);
    let token = BearerToken::new(TOKEN).unwrap();
    let header = if auth {
        format!("Authorization: Bearer {TOKEN}\r\n")
    } else {
        String::new()
    };
    let payload = if body.is_null() {
        String::new()
    } else {
        let b = body.to_string();
        format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}",
            b.len()
        )
    };
    let raw = format!(
        "{method} /v1/hygiene/{route} HTTP/1.1\r\nHost: 127.0.0.1\r\n{header}{}",
        if payload.is_empty() { "\r\n" } else { &payload }
    );
    let snap = Snapshot {
        status: &json!({}),
        providers: &json!({}),
    };
    let res = route_with_live_services(
        raw.as_bytes(),
        &snap,
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(res.status, status, "{}", String::from_utf8_lossy(&res.body));
    serde_json::from_slice(&res.body).unwrap()
}

#[test]
fn hygiene_routes_persist_preview_apply_and_stop() {
    let tmp = TempDir::new("hygiene-api");
    // Keep the daemon's sibling ESTOP latch and lock inside the fixture.
    let dir = &tmp.path().join("daemon");
    fs::create_dir(dir).unwrap();
    let pool = tmp.path().join("pool");
    let target = pool.join("project").join("desktop/src-tauri/target");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.with_file_name("Cargo.toml"), "").unwrap();
    fs::write(target.join(".rustc_info.json"), "{}").unwrap();
    for (method, path) in [("GET", "status"), ("PATCH", "config"), ("POST", "run")] {
        send(dir, method, path, Value::Null, false, 401);
    }
    let status = || send(dir, "GET", "status", Value::Null, true, 200);
    assert_eq!(status()["config"]["enabled"], false);
    let run = |dry: bool, code| {
        send(
            dir,
            "POST",
            "run",
            json!({"scope":"targets","dry_run":dry,"reason":"test"}),
            true,
            code,
        )
    };
    run(false, 409);
    send(
        dir,
        "PATCH",
        "config",
        json!({"enabled":true,"roots":[pool],"target_min_age_minutes":0,"low_disk_target_min_age_minutes":0}),
        true,
        200,
    );
    send(
        dir,
        "PATCH",
        "config",
        json!({"interval_minutes":0}),
        true,
        400,
    );
    assert_eq!(status()["config"]["interval_minutes"], 60);
    assert_eq!(run(true, 200)["candidates"], json!([target]));
    assert!(target.exists());
    assert_eq!(run(false, 200)["removed_targets"], json!([target]));
    assert!(!target.exists());
    assert_eq!(status()["last_report"]["reason"], "test");
    estop::engage(dir, None, Utc::now()).unwrap();
    run(false, 409);
    run(true, 409);
    tick(dir, &mut false, || false);
    assert_eq!(status()["last_report"]["reason"], "test");
    estop::clear(dir).unwrap();
}

#[test]
fn hygiene_pressure_crossing_bypasses_schedule_once() {
    let tmp = TempDir::new("hygiene-worker");
    let dir = tmp.path();
    let pool = dir.join("pool");
    fs::create_dir(&pool).unwrap();
    send(
        dir,
        "PATCH",
        "config",
        json!({"enabled":true,"roots":[pool],"min_free_gb":10000000}),
        true,
        200,
    );
    let mut low = false;
    tick(dir, &mut low, || false);
    assert_eq!(last(dir)["reason"], "scheduled");
    low = false;
    tick(dir, &mut low, || false);
    assert_eq!(last(dir)["reason"], "low_disk");
    let before = last(dir);
    tick(dir, &mut low, || false);
    assert_eq!(last(dir), before);
}
