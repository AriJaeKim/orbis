#![forbid(unsafe_code)]

use super::*;
use crate::storage::tests::temp_root;
use std::fs;

const TEST_DEADLINE: Duration = Duration::from_secs(10);
const TEST_POLL: Duration = Duration::from_millis(20);

fn config() -> Value {
    json!({
        "coach_tools_dir": "fake tools",
        "workflow_rules":{"coach":{"mode":"on","intake":{"mode":"on"},
            "loop":{"tick_enabled":true, "refresh_enabled":true, "dispatch_enabled":true}}}
    })
}

pub(crate) fn fixture(root: &Path, body: &str) {
    let tools = root.join("fake tools");
    fs::create_dir_all(&tools).unwrap();
    fs::write(root.join("config.json"), config().to_string()).unwrap();
    let script = format!(
        r#"import sys, time
def tick_outcome(doc=None, error=None):
    if error:
        return 'retry'
    return 'success' if doc.get('ran') else 'skipped'
def tick(skill):
    assert sys.flags.isolated and sys.dont_write_bytecode
    with (skill / 'calls').open('a') as out:
        out.write('tick\n')
    {}
"#,
        body.replace('\n', "\n    ")
    );
    fs::write(tools.join("coach_intake.py"), script).unwrap();
}

pub(crate) fn wait_for(path: &Path) {
    let start = Instant::now();
    while !path.is_file() {
        assert!(start.elapsed() < TEST_DEADLINE, "missing {path:?}");
        thread::sleep(TEST_POLL);
    }
}

fn snapshot(root: &Path, file: &str) -> Value {
    serde_json::from_slice(&fs::read(root.join(file)).unwrap()).unwrap()
}

#[test]
fn cadence_is_bounded_and_disabled_policy_never_starts_python() {
    let root = temp_root("coach-config");
    fixture(&root, "return {'ran':True}");
    let runner = Runner::new(&root, &root);
    let path = root.join("config.json");
    for (seconds, expected) in [
        (None, 300),
        (Some(0), 60),
        (Some(125), 125),
        (Some(9999), 3600),
    ] {
        let mut cfg = config();
        if let Some(seconds) = seconds {
            cfg["workflow_rules"]["coach"]["loop"]["tick_seconds"] = json!(seconds);
        }
        fs::write(&path, cfg.to_string()).unwrap();
        assert_eq!(Config::load(&root).unwrap().interval.as_secs(), expected);
    }
    for key in [
        "/mode",
        "/intake/mode",
        "/loop/tick_enabled",
        "/loop/dispatch_enabled",
    ] {
        let mut cfg = config();
        *cfg["workflow_rules"]["coach"].pointer_mut(key).unwrap() = if key.ends_with("mode") {
            json!("off")
        } else {
            json!(false)
        };
        fs::write(&path, cfg.to_string()).unwrap();
        assert!(matches!(runner.manual(&root), Err(TickError::Unavailable)));
    }
    fs::write(path, "{").unwrap();
    assert!(Config::load(&root).is_none());
    assert!(!root.join("calls").exists());
    assert!(!root.join(MANUAL_FILE).exists());
}

#[test]
fn automatic_v2_contract_preserves_success_on_nested_failure_and_skip() {
    let root = temp_root("coach-auto");
    fixture(&root, "return {'ran': True}");
    let runner = Runner::new(&root, &root);
    let run = || runner.run(&Config::load(&root).unwrap(), None).unwrap();
    let success = run();
    assert_eq!(success.as_object().unwrap().len(), 5);
    assert_eq!(success["version"], 2);
    assert_eq!(success["outcome"], "success");
    assert_eq!(success["last_success_at"], success["attempt_at"]);
    assert!(success["elapsed_s"].as_f64().unwrap() >= 0.0);
    fixture(
        &root,
        "return {'ran': True, 'loop': {'dispatch': [{'error':'queue closed'}]}}",
    );
    let failed = run();
    assert_eq!(failed["outcome"], "error");
    assert_eq!(failed["last_success_at"], success["attempt_at"]);
    assert_eq!(failed, snapshot(&root, AUTO_FILE));
    let detail = snapshot(&root, AUTO_DETAIL_FILE);
    assert_eq!(detail["attempt_at"], failed["attempt_at"]);
    assert_eq!(detail["error"], "tick.loop.dispatch: queue closed");
    fixture(&root, "return {'ran':False, 'skipped':'memory held'}");
    let skipped = run();
    assert_eq!(skipped["outcome"], "skipped");
    assert_eq!(skipped["last_success_at"], success["attempt_at"]);
    fixture(&root, "raise RuntimeError('store busy')");
    assert_eq!(run()["outcome"], "retry");
    assert_eq!(
        snapshot(&root, AUTO_DETAIL_FILE)["error"],
        "RuntimeError: store busy"
    );
    assert!(!root.join(MANUAL_FILE).exists());
}

#[test]
fn missing_nonzero_and_timeout_are_errors_and_release_the_lock() {
    let root = temp_root("coach-process");
    fixture(&root, "print('x' * 100000, file=sys.stderr)\nsys.exit(17)");
    let mut runner = Runner::new(&root, &root);
    let tick = runner.manual(&root).unwrap();
    assert_eq!(tick["ok"], false);
    assert!(tick["error"].as_str().unwrap().contains("17"), "{tick}");
    fixture(&root, "time.sleep(30)");
    runner.timeout = Duration::from_millis(250);
    let start = Instant::now();
    let failed = runner.manual(&root).unwrap();
    assert!(start.elapsed() < TEST_DEADLINE);
    assert_eq!(failed["error"], "coach intake timed out");
    let mut cfg = config();
    cfg["coach_tools_dir"] = json!("absent");
    fs::write(root.join("config.json"), cfg.to_string()).unwrap();
    let failed = runner.manual(&root).unwrap();
    assert_eq!(failed["outcome"], "error");
    assert_eq!(failed["error"], "coach_intake script missing or unsafe");
    assert!(!root.join(AUTO_FILE).exists());
}

#[test]
fn shutdown_cancels_running_child_before_unlocking() {
    let root = temp_root("coach-stop");
    fixture(&root, "time.sleep(30)");
    let runner = Arc::new(Runner::new(&root, &root));
    let worker = runner.spawn(Default::default()).unwrap();
    wait_for(&root.join("calls"));
    assert!(matches!(runner.manual(&root), Err(TickError::Busy)));
    let start = Instant::now();
    drop(worker);
    assert!(start.elapsed() < TEST_DEADLINE);
    assert!(!root.join(AUTO_FILE).exists());
    assert!(!root.join(AUTO_DETAIL_FILE).exists());
    assert!(lock(&root.join(".coach-tick.lock")).unwrap().is_some());
    assert!(matches!(runner.manual(&root), Err(TickError::Unavailable)));
}
