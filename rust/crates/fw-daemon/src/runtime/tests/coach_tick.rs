#![forbid(unsafe_code)]

use super::*;
use crate::runtime::coach::{
    AUTO_FILE, MANUAL_FILE,
    tests::{fixture, wait_for},
};

#[test]
fn coach_worker_starts_with_daemon_and_http_reports_busy_without_second_intake() {
    let install = crate::storage::tests::RedirectFixture::new("coach-runtime");
    let skill = install.target.clone();
    let dir = skill.join("daemon");
    fs::create_dir_all(&dir).unwrap();
    fixture(
        &skill,
        "while not (skill / 'release').exists(): time.sleep(0.02)\nreturn {'ran': True}",
    );
    let mut options = Options::for_daemon_dir(&dir).unwrap();
    // A registered service supplies the physical path while the default
    // installation is reached through a junction.
    options.coach_daemon_dir = Some(install.link.join("daemon"));
    options.http.enabled = true;
    with_live_daemon(&dir, options, |port, token| {
        wait_for(&skill.join("calls"));
        let (status, _, body) =
            raw_http_request(port, "POST", "/api/coach/tick", Some(token), Some(b"{}"));
        fs::write(skill.join("release"), "").unwrap();
        assert_eq!(status, 409, "{body}");
        assert!(body.contains("coach_busy"));
        wait_for(&dir.join(AUTO_FILE));
        let auto: Value = serde_json::from_slice(&fs::read(dir.join(AUTO_FILE)).unwrap()).unwrap();
        assert_eq!(auto["outcome"], "success");
        assert!(!dir.join(MANUAL_FILE).exists());
        let calls = fs::read_to_string(skill.join("calls")).unwrap();
        assert_eq!(calls.lines().collect::<Vec<_>>(), ["tick"]);
    });
}

#[test]
fn coach_non_primary_service_without_staging_flag_cannot_start_intake() {
    let skill = temp_root("coach-service");
    let primary = skill.join("daemon");
    let dir = primary.join(STAGING_STATE_SUBDIR);
    fixture(&skill, "return {'ran': True}");
    let mut options = Options::for_daemon_dir(&dir).unwrap();
    assert_eq!(options.environment, RuntimeEnvironment::Production);
    assert_eq!(
        options.coach_daemon_dir,
        fw_core::skill_dir::default_daemon_state_dir()
    );
    options.coach_daemon_dir = Some(primary);
    options.http.enabled = true;
    with_live_daemon(&dir, options, |port, token| {
        let (status, _, body) =
            raw_http_request(port, "POST", "/api/coach/tick", Some(token), Some(b"{}"));
        assert_eq!(status, 503, "{body}");
        assert!(body.contains("coach_unavailable"));
    });
    assert!(!skill.join("calls").exists());
    assert!(!dir.join(AUTO_FILE).exists());
    assert!(!dir.join(MANUAL_FILE).exists());
}

#[test]
fn coach_disabled_startup_does_not_run_intake() {
    let skill = temp_root("coach-disabled");
    let dir = skill.join("daemon");
    fixture(&skill, "return {'ran': True}");
    let config = skill.join("config.json");
    let mut cfg: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    cfg["workflow_rules"]["coach"]["loop"]["tick_enabled"] = json!(false);
    fs::write(config, cfg.to_string()).unwrap();
    let mut options = Options::for_daemon_dir(&dir).unwrap();
    assert!(options.coach_daemon_dir.is_none());
    options.http.enabled = true;
    with_live_daemon(&dir, options, |port, token| {
        let (status, _, body) =
            raw_http_request(port, "POST", "/v1/coach/tick", Some(token), Some(b"{}"));
        assert_eq!(status, 503, "{body}");
    });
    assert!(!skill.join("calls").exists());
    assert!(!dir.join(AUTO_FILE).exists());
    assert!(!dir.join(MANUAL_FILE).exists());
}
