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
    tick(dir, &Arc::default(), &mut LowDiskState::default(), || {
        estop::active(dir)
    });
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
    let mut low = LowDiskState::default();
    tick(dir, &Arc::default(), &mut low, || false);
    assert_eq!(last(dir)["reason"], "scheduled");
    low.reset();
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
    let mut previous = json!({"last_full_sweep": 17, "last_attempt": 17});
    for expected in ["first", "second", "third", "first"] {
        let (rotated, start) = rotated_config(&cfg, &previous);
        assert_eq!(rotated.roots[0], Path::new(expected));
        let mut exhausted = json!({"budget_exhausted": true, "child_cursors": {"first": "child-a"}});
        record_progress(&mut exhausted, &previous, &cfg, start, Scope::All, true, 42);
        assert_eq!(exhausted["last_full_sweep"], 17);
        assert_eq!(exhausted["last_attempt"], 42);
        assert_eq!(exhausted["child_cursors"]["first"], "child-a");
        let mut preview = json!({"budget_exhausted": false, "child_cursors": {}});
        record_progress(&mut preview, &exhausted, &cfg, start, Scope::All, false, 43);
        assert_eq!(preview["next_root"], exhausted["next_root"]);
        assert_eq!(preview["last_attempt"], 42);
        assert_eq!(preview["child_cursors"], exhausted["child_cursors"]);
        previous = preview;
    }
    let mut complete = json!({"budget_exhausted": false, "child_cursors": {}});
    record_progress(&mut complete, &previous, &cfg, 1, Scope::All, true, 44);
    assert_eq!(complete["last_full_sweep"], 44);
    assert_eq!(complete["last_attempt"], 44);
    assert_eq!(complete["next_root"], 0);
    assert_eq!(complete["child_cursors"], json!({}));
}

fn create_aged_target_project(pool: &Path, name: &str, extra_files: usize) -> std::path::PathBuf {
    let project = pool.join(name);
    let target = project.join("rust/target");
    fs::create_dir_all(target.join("debug")).unwrap();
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
    fs::write(project.join(".gitignore"), "/rust/target/\n").unwrap();
    fs::write(target.with_file_name("Cargo.toml"), "").unwrap();
    let lock = target.join("debug/.cargo-lock");
    fs::write(&lock, "").unwrap();
    let mut to_age = vec![lock, target.join("debug"), target.clone()];
    for i in 0..extra_files {
        let f = target.join(format!("debug/out-{i}"));
        fs::write(&f, "data").unwrap();
        to_age.push(f);
    }
    let old = std::time::SystemTime::now() - Duration::from_secs(3600);
    for path in to_age {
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
    target
}

#[test]
fn single_root_exhausted_sweep_advances_child_cursor_and_respects_attempt_backoff() {
    let tmp = TempDir::new("hygiene-cursor-backoff");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let pool = tmp.path().join("pool");
    fs::create_dir(&pool).unwrap();
    let huge = create_aged_target_project(&pool, "aaa-huge", 30);
    let small = create_aged_target_project(&pool, "zzz-small", 1);
    send(
        &dir,
        "PATCH",
        "config",
        json!({
            "enabled": true,
            "roots": [pool],
            "interval_minutes": 60,
            "target_min_age_minutes": 10,
            "low_disk_target_min_age_minutes": 10,
            "min_free_gb": 0
        }),
        true,
        200,
    );
    let limits = SweepLimits {
        max_entries: 20,
        max_duration: Duration::from_secs(15),
        ..Default::default()
    };
    let activity = Arc::default();
    let mut low = LowDiskState::default();
    let t0 = 1_700_000_000;
    let root_key = pool.to_string_lossy().into_owned();

    // First scheduled sweep exhausts on aaa-huge and persists child cursor + last_attempt.
    tick_at(&dir, &activity, &mut low, t0, limits, || false);
    let first = last(&dir);
    assert_eq!(first["budget_exhausted"], true, "{first}");
    assert_eq!(first["last_attempt"], t0);
    assert!(first["last_full_sweep"].is_null());
    assert_eq!(first["child_cursors"][&root_key], "aaa-huge");
    assert!(huge.exists() && small.exists());

    // 15 seconds later: must NOT re-run because interval_minutes backoff applies to last_attempt.
    let cfg = load(&dir).unwrap();
    assert_eq!(due(&cfg, &first, t0 + 15), Some(t0 + 3600));
    tick_at(&dir, &activity, &mut low, t0 + 15, limits, || false);
    assert_eq!(last(&dir), first, "backoff should prevent 15s spin re-runs");
    assert!(small.exists());

    // After interval_minutes elapses: resumes past aaa-huge, cleans zzz-small, completes full sweep.
    tick_at(&dir, &activity, &mut low, t0 + 3600, limits, || false);
    let second = last(&dir);
    assert_eq!(second["budget_exhausted"], false, "{second}");
    assert_eq!(second["last_full_sweep"], t0 + 3600);
    assert_eq!(second["last_attempt"], t0 + 3600);
    assert_eq!(second["child_cursors"], json!({}));
    assert!(huge.exists());
    assert!(!small.exists());
}

#[test]
fn low_disk_exhausted_targets_sweep_keeps_pressure_unhandled_and_advances_cursor() {
    let tmp = TempDir::new("hygiene-lowdisk-cursor");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let pool = tmp.path().join("pool");
    fs::create_dir(&pool).unwrap();
    let huge = create_aged_target_project(&pool, "aaa-huge", 30);
    let small = create_aged_target_project(&pool, "zzz-small", 1);
    send(
        &dir,
        "PATCH",
        "config",
        json!({
            "enabled": true,
            "roots": [pool],
            "interval_minutes": 60,
            "target_min_age_minutes": 10,
            "low_disk_target_min_age_minutes": 10,
            "min_free_gb": 10000000
        }),
        true,
        200,
    );
    let t0 = 1_700_000_000;
    let root_key = pool.to_string_lossy().into_owned();
    // Seed unfinished scheduled Scope::All progress so we can verify low-disk
    // Scope::Targets neither postpones last_attempt nor discards Scope::All cursors.
    save(
        &dir,
        REPORT,
        &json!({
            "finished_at": t0,
            "last_full_sweep": t0 - 3600,
            "last_attempt": t0,
            "next_root": 0,
            "child_cursors": { (&root_key): "/pending-wt" }
        }),
    )
    .unwrap();
    let limits = SweepLimits {
        max_entries: 20,
        max_duration: Duration::from_secs(15),
        ..Default::default()
    };
    let activity = Arc::default();
    let mut low = LowDiskState::default();

    // First low-disk Scope::Targets sweep exhausts on aaa-huge: low-disk state keeps
    // pressure unhandled and advances its own cursor without clobbering Scope::All progress.
    tick_at(&dir, &activity, &mut low, t0 + 10, limits, || false);
    let first = last(&dir);
    assert_eq!(first["reason"], "low_disk", "{first}");
    assert_eq!(first["budget_exhausted"], true);
    assert_eq!(low.child_cursors.get(&root_key).map(String::as_str), Some("aaa-huge"));
    assert_eq!(first["last_full_sweep"], t0 - 3600);
    assert_eq!(first["last_attempt"], t0, "low_disk must not postpone scheduled Scope::All");
    assert_eq!(first["child_cursors"][&root_key], "/pending-wt");
    assert!(!low.handled, "exhausted low-disk sweep must not mark pressure handled");
    assert!(small.exists());

    // Next tick resumes Scope::Targets past aaa-huge, removes zzz-small, and marks low-disk handled
    // while still preserving scheduled Scope::All progress.
    tick_at(&dir, &activity, &mut low, t0 + 25, limits, || false);
    let second = last(&dir);
    assert_eq!(second["reason"], "low_disk", "{second}");
    assert_eq!(second["budget_exhausted"], false);
    assert_eq!(second["last_full_sweep"], t0 - 3600);
    assert_eq!(second["last_attempt"], t0);
    assert_eq!(second["child_cursors"][&root_key], "/pending-wt");
    assert!(low.handled, "completed low-disk sweep should mark pressure handled");
    assert!(huge.exists());
    assert!(!small.exists());

    // Manual Scope::Targets sweep must also preserve scheduled Scope::All progress.
    let manual = execute_with(
        &dir,
        &load(&dir).unwrap(),
        Request {
            dry_run: false,
            scope: Scope::Targets,
            reason: "manual-targets".into(),
        },
        None,
        &activity,
        || t0 + 40,
        limits,
        None,
        || false,
    )
    .ok()
    .unwrap()
    .0;
    assert_eq!(manual["last_attempt"], t0);
    assert_eq!(manual["child_cursors"][&root_key], "/pending-wt");
}

#[test]
fn three_root_persistent_low_disk_continuation_completes_without_15s_spin() {
    let tmp = TempDir::new("hygiene-lowdisk-3roots");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let pool_a = tmp.path().join("pool-a");
    let pool_b = tmp.path().join("pool-b");
    let pool_c = tmp.path().join("pool-c");
    for pool in [&pool_a, &pool_b, &pool_c] {
        fs::create_dir(pool).unwrap();
    }
    // Every root has an exhausting child plus a small cleanable target; completing one root
    // consumes enough of max_entries=20 that the next root exhausts mid-way, which previously
    // wrapped back around to already-completed roots and spun every 15s forever.
    let huge_a = create_aged_target_project(&pool_a, "aaa-huge", 30);
    let small_a = create_aged_target_project(&pool_a, "zzz-small", 1);
    let huge_b = create_aged_target_project(&pool_b, "aaa-huge", 30);
    let small_b = create_aged_target_project(&pool_b, "zzz-small", 1);
    let huge_c = create_aged_target_project(&pool_c, "aaa-huge", 30);
    let small_c = create_aged_target_project(&pool_c, "zzz-small", 1);
    send(
        &dir,
        "PATCH",
        "config",
        json!({
            "enabled": true,
            "roots": [pool_a, pool_b, pool_c],
            "interval_minutes": 60,
            "target_min_age_minutes": 10,
            "low_disk_target_min_age_minutes": 10,
            "min_free_gb": 10000000
        }),
        true,
        200,
    );
    let t0 = 1_700_000_000;
    let key_a = pool_a.to_string_lossy().into_owned();
    save(
        &dir,
        REPORT,
        &json!({
            "finished_at": t0,
            "last_full_sweep": t0,
            "last_attempt": t0,
            "next_root": 2,
            "child_cursors": { (&key_a): "/keep-wt" }
        }),
    )
    .unwrap();
    let limits = SweepLimits {
        max_entries: 20,
        max_duration: Duration::from_secs(15),
        ..Default::default()
    };
    let activity = Arc::default();
    let mut low = LowDiskState::default();

    let mut runs = 0usize;
    for step in 1..=10 {
        let before = last(&dir);
        tick_at(&dir, &activity, &mut low, t0 + step * 15, limits, || false);
        let after = last(&dir);
        if after != before {
            runs += 1;
            assert_eq!(after["reason"], "low_disk", "{after}");
            assert_eq!(after["last_attempt"], t0);
            assert_eq!(after["next_root"], 2);
            assert_eq!(after["child_cursors"][&key_a], "/keep-wt");
        }
    }
    assert!(low.handled, "3-root low-disk cycle must finish and stop spinning");
    assert!(runs <= 7, "expected bounded low-disk ticks across 3 roots, got {runs}");
    assert!(!small_a.exists() && !small_b.exists() && !small_c.exists());
    assert!(huge_a.exists() && huge_b.exists() && huge_c.exists());

    // Subsequent 15s ticks under persistent low disk must not run again.
    let settled = last(&dir);
    tick_at(&dir, &activity, &mut low, t0 + 180, limits, || false);
    tick_at(&dir, &activity, &mut low, t0 + 195, limits, || false);
    assert_eq!(last(&dir), settled, "persistent low disk must not spin every 15s after cycle");
}

#[test]
fn finished_at_is_captured_after_sweep_completes() {
    let tmp = TempDir::new("hygiene-finished-at");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let pool = tmp.path().join("pool");
    fs::create_dir(&pool).unwrap();
    create_aged_target_project(&pool, "project", 1);
    send(
        &dir,
        "PATCH",
        "config",
        json!({"enabled": true, "roots": [pool], "target_min_age_minutes": 10, "low_disk_target_min_age_minutes": 10}),
        true,
        200,
    );
    let activity = Arc::default();
    let cfg = load(&dir).unwrap();
    let sweep_ran = std::cell::Cell::new(false);
    let (report, _) = execute_with(
        &dir,
        &cfg,
        Request {
            dry_run: true,
            scope: Scope::Targets,
            reason: "clock-check".into(),
        },
        None,
        &activity,
        || {
            assert!(sweep_ran.get(), "finished_at clock must be invoked after sweep runs");
            1_700_000_123
        },
        SweepLimits::default(),
        None,
        || {
            sweep_ran.set(true);
            false
        },
    )
    .ok()
    .unwrap();
    assert_eq!(report["finished_at"], 1_700_000_123);
}

#[test]
fn failed_manual_run_preserves_rotation_and_child_cursors() {
    fn fail_on_worker(_dir: &Path) -> bool {
        thread::current().name() == Some("hygiene-request")
    }
    let tmp = TempDir::new("hygiene-fail-preserve");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let pool_a = tmp.path().join("pool-a");
    let pool_b = tmp.path().join("pool-b");
    fs::create_dir(&pool_a).unwrap();
    fs::create_dir(&pool_b).unwrap();
    send(
        &dir,
        "PATCH",
        "config",
        json!({"enabled": true, "roots": [pool_a, pool_b]}),
        true,
        200,
    );
    let key_a = pool_a.to_string_lossy().into_owned();
    save(
        &dir,
        REPORT,
        &json!({
            "finished_at": 100,
            "last_full_sweep": 100,
            "last_attempt": 200,
            "next_root": 1,
            "child_cursors": { (&key_a): "aaa-huge" }
        }),
    )
    .unwrap();
    let body = r#"{"dry_run":true,"scope":"all","reason":"preview"}"#;
    let raw = format!(
        "POST /v1/hygiene/run HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let head = fw_http_proto::parse_head(raw.as_bytes()).ok().unwrap();
    let activity = Arc::default();
    let receipt = respond(
        Some(&dir),
        &head,
        Some(&activity),
        StopSignals {
            estop: fail_on_worker,
            shutdown: || false,
        },
    );
    assert_eq!(receipt.status, 200);
    let receipt: Value = serde_json::from_slice(&receipt.body).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let report = last(&dir);
        if report["run_id"] == receipt["run_id"]
            && !storage::is_locked(&dir.join("build_hygiene.lock")).unwrap()
        {
            assert!(!report["error"].is_null());
            assert_eq!(report["last_full_sweep"], 100);
            assert_eq!(report["last_attempt"], 200);
            assert_eq!(report["next_root"], 1);
            assert_eq!(report["child_cursors"][&key_a], "aaa-huge");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{report}");
        thread::sleep(Duration::from_millis(5));
    }
}
