use super::*;

#[path = "../../../fw-hooks/src/tests/doctor_fixture.rs"]
#[allow(dead_code, reason = "shared fixture from fw-hooks: each crate uses a different subset")]
mod doctor_fixture;
use doctor_fixture::HookFixture;

fn no_env(_: &str) -> Option<OsString> {
    None
}

fn hosts(fx: &HookFixture) -> HookHosts<'static> {
    HookHosts { home: Some(fx.home.clone()), var: &no_env, t3_roots: vec![fx.t3_root.clone()] }
}

fn call(fx: &HookFixture, method: &str, body: &str) -> (u16, Value) {
    let response = respond_hooks_health(method, None, body.as_bytes(), Some(&fx.skill), &hosts(fx));
    (response.status, serde_json::from_slice(&response.body).unwrap())
}

fn snapshot(fx: &HookFixture) -> Vec<Vec<u8>> {
    [&fx.gemini_file, &fx.codex_file, &fx.claude_file, &fx.t3_file].map(|p| std::fs::read(p).unwrap()).to_vec()
}

#[test]
fn health_reports_every_planted_target_per_client() {
    let fx = HookFixture::new("fw-daemon-hooks-health");
    let (status, report) = call(&fx, "GET", "");
    assert_eq!(status, 200);
    assert_eq!(report["ok"], false);
    assert_eq!(report["status"], "broken");
    let clients = report["clients"].as_array().unwrap();
    assert_eq!(clients.len(), 4, "claude, codex, antigravity + one T3 provider home");
    assert!(clients.iter().all(|c| c["status"] == "broken"), "{clients:?}");
    assert!(clients.iter().any(|c| c["scope"] == "t3_provider"));
    let text = report["findings"].to_string().replace("\\\\", "/");
    for planted in fx.planted() {
        assert!(text.contains(&planted.replace('\\', "/")), "missing {planted}");
    }
    assert!(report["findings"].as_array().unwrap().iter().any(|f| f["field"] == "commandWindows"));
    fx.cleanup();
}

#[test]
fn repair_dry_run_writes_nothing_and_apply_heals_with_backups() {
    let fx = HookFixture::new("fw-daemon-hooks-repair");
    let before = snapshot(&fx);
    for body in ["", "{}", r#"{"apply":false}"#] {
        let (status, report) = call(&fx, "POST", body);
        assert_eq!(status, 200, "{body}");
        assert_eq!(report["applied"], false);
        assert!(!report["changes"].as_array().unwrap().is_empty());
        assert!(report["backups"].as_array().unwrap().is_empty());
        assert_eq!(snapshot(&fx), before, "dry run must not write");
    }
    {
        let _lock = crate::storage::lock_provider_files(&fx.home).unwrap();
        assert_eq!(call(&fx, "POST", r#"{"apply":true}"#).0, 409);
        assert_eq!(snapshot(&fx), before);
    }
    let (status, report) = call(&fx, "POST", r#"{"apply":true}"#);
    assert_eq!(status, 200);
    assert_eq!(report["applied"], true);
    assert_eq!(report["backups"].as_array().unwrap().len(), 4);
    assert_eq!(report["health"]["ok"], true, "{report}");
    assert_eq!(report["health"]["status"], "healthy");
    let codex = std::fs::read_to_string(&fx.codex_file).unwrap();
    assert!(codex.contains(&serde_json::to_string(&fx.user_command).unwrap()), "user hook preserved");
    let (_, after) = call(&fx, "GET", "");
    assert_eq!(after["ok"], true);
    fx.cleanup();
}

#[test]
fn repair_rejects_bad_requests_and_worktree_skill_dirs() {
    let fx = HookFixture::new("fw-daemon-hooks-repair-bad");
    let before = snapshot(&fx);
    for body in [r#"{"apply":"yes"}"#, r#"{"apply":true,"force":true}"#, "[true]", "{"] {
        assert_eq!(call(&fx, "POST", body).0, 400, "{body}");
    }
    let query = respond_hooks_health("GET", Some("x=1"), b"", Some(&fx.skill), &hosts(&fx));
    assert_eq!(query.status, 400);
    assert_eq!(respond_hooks_health("GET", None, b"", None, &hosts(&fx)).status, 503);
    let skill = fx.home.join("cuw-wt").join("skill");
    std::fs::create_dir_all(&skill).unwrap();
    let worktree = respond_hooks_health("POST", None, br#"{"apply":true}"#, Some(&skill), &hosts(&fx));
    assert_eq!(worktree.status, 409);
    assert_eq!(snapshot(&fx), before);
    fx.cleanup();
}
