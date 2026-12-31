use super::*;
use crate::{
    estop,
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
    let project = pool.join("project");
    let mut git = fw_core::child_env::command("git", fw_core::child_env::Child::Tool);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        git.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    assert!(
        git.current_dir(&project)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    fs::write(project.join(".gitignore"), "/desktop/src-tauri/target/\n").unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(3600);
    for path in [target.join(".rustc_info.json"), target.clone()] {
        let mut options = fs::File::options();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
            };
            options
                .access_mode(FILE_WRITE_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        }
        #[cfg(not(windows))]
        options.read(true);
        options.open(path).unwrap().set_modified(old).unwrap();
    }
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
        json!({"enabled":true,"roots":[pool],"target_min_age_minutes":10,"low_disk_target_min_age_minutes":10}),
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
    send(
        dir,
        "PATCH",
        "config",
        json!({"low_disk_target_min_age_minutes":9}),
        true,
        400,
    );
    assert_eq!(status()["config"]["interval_minutes"], 60);
    let activity = Arc::<Activity>::default();
    for permit in [activity.verify("project").ok(), None] {
        let _permit = permit.unwrap_or_else(|| activity.remove("project").ok().unwrap());
        let req = Request {
            dry_run: false,
            scope: Scope::All,
            reason: "reserved".into(),
        };
        let report = execute(dir, &load(dir).unwrap(), req, None, &activity, || false)
            .ok()
            .unwrap();
        assert_eq!(report["skipped"][0]["reason"], "worktree reserved");
        assert!(target.exists());
    }
    let check_target = |paths: &Value| {
        let paths: Vec<std::path::PathBuf> = serde_json::from_value(paths.clone()).unwrap();
        assert_eq!(paths, std::slice::from_ref(&target));
    };
    let finish = |dry| {
        let receipt = run(dry, 200);
        assert_eq!(receipt["accepted"], true);
        assert!(receipt["run_id"].is_string());
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let report = status()["last_report"].take();
            if report["run_id"] == receipt["run_id"]
                && !storage::is_locked(&dir.join("build_hygiene.lock")).unwrap()
            {
                return report;
            }
            assert!(std::time::Instant::now() < deadline, "{report}");
            thread::sleep(Duration::from_millis(10));
        }
    };
    check_target(&finish(true)["candidates"]);
    assert!(target.exists());
    check_target(&finish(false)["removed_targets"]);
    assert!(!target.exists());
    assert_eq!(status()["last_report"]["reason"], "test");
    estop::engage(dir, None, Utc::now()).unwrap();
    run(false, 409);
    run(true, 409);
    tick(dir, &Arc::default(), &mut false, || estop::active(dir));
    assert_eq!(status()["last_report"]["reason"], "test");
    let other = tmp.path().join("available");
    fs::create_dir(&other).unwrap();
    send(
        dir,
        "PATCH",
        "config",
        json!({"roots":[pool,other]}),
        true,
        200,
    );
    fs::rename(&pool, tmp.path().join("offline")).unwrap();
    let offline = status();
    assert_eq!(offline["root_errors"][0]["path"], json!(pool));
    assert_eq!(offline["config"]["roots"], json!([pool, other]));
    assert_eq!(offline["last_report"]["reason"], "test");
    assert!(offline["disk_free_gb"].is_number());
    assert_eq!(offline["estop"], true);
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
    tick(dir, &Arc::default(), &mut low, || false);
    assert_eq!(last(dir)["reason"], "scheduled");
    low = false;
    tick(dir, &Arc::default(), &mut low, || false);
    assert_eq!(last(dir)["reason"], "low_disk");
    let before = last(dir);
    tick(dir, &Arc::default(), &mut low, || false);
    assert_eq!(last(dir), before);
}

#[test]
fn manual_sweep_returns_while_worker_owns_the_lock() {
    // Block only the worker, with a timeout so a regression cannot hang the suite.
    fn pause(dir: &Path) -> bool {
        if thread::current().name() == Some("hygiene-request") {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !dir.join("resume").exists() && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            return true;
        }
        false
    }
    let temp = TempDir::new("async-hygiene");
    let dir = temp.path();
    let body = r#"{"dry_run":true,"scope":"all","reason":"preview"}"#;
    let raw = format!(
        "POST /v1/hygiene/run HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let head = fw_http_proto::parse_head(raw.as_bytes()).ok().unwrap();
    let activity = Arc::default();
    let run = || {
        respond(
            Some(dir),
            &head,
            Some(&activity),
            StopSignals {
                estop: pause,
                shutdown: || false,
            },
        )
    };
    let receipt = run();
    assert_eq!(receipt.status, 200);
    assert_eq!(run().status, 409);
    assert!(last(dir).is_null());
    fs::write(dir.join("resume"), "").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while storage::is_locked(&dir.join("build_hygiene.lock")).unwrap() {
        assert!(std::time::Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    let receipt: Value = serde_json::from_slice(&receipt.body).unwrap();
    assert_eq!(last(dir)["run_id"], receipt["run_id"]);
    assert!(!last(dir)["error"].is_null());
}

#[test]
fn exhausted_sweeps_rotate_across_roots_without_advancing_completion() {
    let cfg = Config {
        roots: vec!["first".into(), "second".into(), "third".into()],
        ..Default::default()
    };
    let mut previous = json!({"last_full_sweep": 17});
    for expected in ["first", "second", "third", "first"] {
        let (rotated, start) = rotated_config(&cfg, &previous);
        assert_eq!(rotated.roots[0], Path::new(expected));
        let mut exhausted = json!({"budget_exhausted": true});
        record_progress(&mut exhausted, &previous, start, 3, true, 42);
        assert_eq!(exhausted["last_full_sweep"], 17);
        let mut preview = json!({"budget_exhausted": false});
        record_progress(&mut preview, &exhausted, start, 3, false, 43);
        assert_eq!(preview["next_root"], exhausted["next_root"]);
        previous = preview;
    }
    let mut complete = json!({"budget_exhausted": false});
    record_progress(&mut complete, &previous, 1, 3, true, 44);
    assert_eq!(complete["last_full_sweep"], 44);
    assert_eq!(complete["next_root"], 0);
}
