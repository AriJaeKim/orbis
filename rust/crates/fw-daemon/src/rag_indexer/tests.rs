use super::*;

#[test]
fn extracts_supported_declarations_without_bodies_or_comment_examples() {
    for (ext, src, names) in [
        (
            "rs",
            "/*\nfn hidden() {}\n*/\npub(crate) async fn run() {\n let s = \"}\";\n}\nstruct S;\nenum E {}\ntrait T {}\nimpl T for S {}\nmod m;\nconst N: usize = 2;",
            "run S E T S m N",
        ),
        (
            "ts",
            "export interface User {}\nexport type Id = string;\nexport const get = () => 1;",
            "User Id get",
        ),
        ("tsx", "export default function Page() {}", "Page"),
        (
            "js",
            "export async function load() {}\nclass Model {}",
            "load Model",
        ),
        ("mjs", "export const size = 3;", "size"),
        ("jsx", "function View() {}", "View"),
        ("cjs", "class Service {}", "Service"),
        (
            "kt",
            "data class Card(val id: Int)\ninterface Store {}\nobject Api {\n suspend fun fetch() {}\n}",
            "Card Store Api fetch",
        ),
        (
            "java",
            "public class App {\n public static void run() {}\n}\npublic interface Service {}",
            "App run Service",
        ),
        (
            "py",
            "class Box:\n    async def read(self):\n        pass\ndef start(): pass",
            "Box read start",
        ),
    ] {
        let lang = language(Path::new(&format!("source.{ext}"))).unwrap();
        let found = extract(src, lang, 100).unwrap();
        assert_eq!(
            found
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            names,
            "{ext}"
        );
        assert!(found.iter().all(|s| s.start <= s.end));
        match ext {
            "rs" => assert_eq!((found[0].start, found[0].end, found[0].kind), (4, 6, "fn")),
            "py" => assert_eq!((found[0].end, found[1].end), (3, 3)),
            _ => {}
        }
    }
}

impl Fixture {
    pub(crate) fn create_symbols_index(&self, path: &Path) -> rusqlite::Connection {
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
            .unwrap();
        db.execute(
            "INSERT INTO repos VALUES('demo',?)",
            [self.0.to_str().unwrap()],
        )
        .unwrap();
        db
    }
}

#[test]
fn incremental_sync_preserves_unchanged_rows_and_prunes_fts() {
    let fixture = Fixture::new();
    let root = &fixture.0;
    let state = storage::tests::temp_root("sync-index");
    let store = RagPolicyStore::new(&state);
    let path = state.join("symbols.sqlite3");
    let db = fixture.create_symbols_index(&path);
    let job = SyncJob::default();
    let run = || sync(&path, &store, &job, Some(store.state_dir())).unwrap();
    fs::write(root.join("one.rs"), "pub fn before() {}").unwrap();
    fs::write(
        root.join("two.py"),
        "def safe(token='sentinel_private_value'): pass",
    )
    .unwrap();
    for name in [
        ".git",
        "node_modules",
        "dist",
        "build",
        "target",
        "venvs",
        "backups",
        "private",
    ] {
        fs::create_dir(root.join(name)).unwrap();
        fs::write(root.join(name).join("secret.md"), "# Hidden").unwrap();
    }
    fs::write(state.join("outside.md"), "# Outside").unwrap();
    storage::tests::create_dir_redirect(&root.join("redirect"), &state).unwrap();
    let exclude = |paths: Vec<std::path::PathBuf>| {
        fs::write(
            store.policy_path(),
            json!({"schema_version":1,"excluded_paths":paths}).to_string(),
        )
        .unwrap()
    };
    exclude(vec![root.join("private")]);
    let first = run();
    assert_eq!((first.files_updated, first.symbols_indexed), (2, 2));
    assert_eq!(first.languages, BTreeSet::from(["python", "rust"]));
    let hits = |q: &str| {
        db.query_row(
            "SELECT count(*) FROM symbols_fts WHERE symbols_fts MATCH ?",
            [q],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    assert_eq!(hits("before"), 1);
    assert_eq!(hits("sentinel"), 0);
    db.execute("UPDATE symbols SET in_degree=42 WHERE name='safe'", [])
        .unwrap();
    let second = run();
    assert_eq!(
        (
            second.files_updated,
            second.files_skipped_unchanged,
            second.symbols_indexed
        ),
        (0, 2, 0)
    );
    fs::write(root.join("one.rs"), "pub fn afters() {}").unwrap();
    // Reject a replacement after its old FTS row has been removed.
    db.execute_batch(
        "CREATE UNIQUE INDEX force_failure ON symbols((1)) WHERE name='afters' OR name='safe'",
    )
    .unwrap();
    assert!(sync(&path, &store, &job, Some(store.state_dir())).is_err());
    assert_eq!((hits("before"), hits("afters")), (1, 0));
    db.execute_batch("DROP INDEX force_failure").unwrap();
    assert_eq!(run().files_updated, 1);
    assert_eq!((hits("before"), hits("afters")), (0, 1));
    assert_eq!(
        db.query_row("SELECT in_degree FROM symbols WHERE name='safe'", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        42
    );
    fs::remove_file(root.join("one.rs")).unwrap();
    exclude(vec![root.join("private"), root.join("two.py")]);
    assert_eq!(run().files_pruned, 2);
    assert_eq!((hits("afters"), hits("safe")), (0, 0));
    for table in ["files", "symbols", "symbols_fts"] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

const TEST_WAIT: Duration = Duration::from_secs(10);
const TEST_TICK: Duration = Duration::from_millis(40);
const TEST_POLL: Duration = Duration::from_millis(5);

pub(super) struct AutoFixture {
    _fixture: Fixture,
    pub(super) root: PathBuf,
    pub(super) path: PathBuf,
    pub(super) fw_dir: PathBuf,
    pub(super) store: RagPolicyStore,
    pub(super) state: Arc<SyncJob>,
}

impl AutoFixture {
    pub(super) fn new(label: &str) -> Self {
        let fixture = Fixture::new();
        let dir = storage::tests::temp_root(label);
        let path = dir.join("symbols.sqlite3");
        fixture.create_symbols_index(&path);
        let root = fixture.0.clone();
        Self {
            _fixture: fixture,
            root,
            path,
            fw_dir: dir.join("fw"),
            store: RagPolicyStore::new(&dir),
            state: Arc::default(),
        }
    }

    pub(super) fn symbols_db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(&self.path).unwrap()
    }

    pub(super) fn sync(&self) -> Result<Progress, &'static str> {
        sync(&self.path, &self.store, &self.state, Some(&self.fw_dir))
    }

    fn worker(&self, interval: Duration, ram: Option<f64>) -> AutoSyncWorker {
        self.state.set_auto_interval(Some(interval));
        AutoSyncWorker::spawn(
            Arc::clone(&self.state),
            self.path.clone(),
            self.fw_dir.clone(),
            self.store.clone(),
            move || ram,
        )
        .unwrap()
    }

    fn tick(&self, ram: Option<f64>) {
        auto_tick(&self.state, &self.path, &self.fw_dir, &self.store, &move || ram);
    }

    fn job(&self) -> (u64, bool, Progress) {
        let job = self.state.0.lock().unwrap();
        (job.id, job.running, job.progress.clone())
    }

    fn skipped(&self) -> Option<&'static str> {
        self.state.1.lock().unwrap().skipped_reason
    }

    pub(super) fn files(&self) -> i64 {
        let db = rusqlite::Connection::open(&self.path).unwrap();
        db.busy_timeout(TEST_WAIT).unwrap();
        db.query_row("SELECT count(*) FROM files", [], |r| r.get(0))
            .unwrap()
    }

    fn wait(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + TEST_WAIT;
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(TEST_POLL);
        }
    }

    /// Waits for a finished job that scanned `skipped` unchanged files and updated none.
    fn wait_unchanged_tick(&self, skipped: usize) {
        self.wait("an unchanged tick", |f| {
            let (id, running, progress) = f.job();
            id > 0
                && !running
                && progress.files_updated == 0
                && progress.files_skipped_unchanged == skipped
        });
    }
}

#[test]
fn active_binary_sync_failure_reaches_the_index_job() {
    use crate::modular_choices::{ModularChoicesStore, RagEngineUpdate};
    let fixture = AutoFixture::new("rag-binary-sync-failure");
    let dir = fixture.store.state_dir();
    let binary = crate::rag_binary_compact::BinaryCompactStore::for_state_dir(dir);
    std::fs::create_dir_all(binary.db_path()).unwrap();
    assert!(fixture.sync().is_ok());
    ModularChoicesStore::new(dir)
        .set_rag_engine(
            &RagEngineUpdate {
                engine: "binary_compact_1bit".into(),
                ..Default::default()
            },
            1_765_200_005_000,
        )
        .unwrap();
    assert_eq!(fixture.sync().err(), Some("binary_index_sync_failed"));
}

#[test]
fn estop_suppresses_auto_sync_for_active_and_unreadable_state() {
    let fx = AutoFixture::new("rag-estop");
    let dir = fx.store.state_dir();
    crate::estop::engage(dir, None, chrono::Utc::now()).unwrap();
    fx.tick(Some(0.0));
    assert_eq!(fx.skipped(), Some(crate::estop::BLOCKED));
    assert_eq!(fx.job().0, 0);
    crate::estop::clear(dir).unwrap();
    fs::create_dir(dir.join("ESTOP")).unwrap();
    fx.tick(None);
    assert_eq!(fx.skipped(), Some(crate::estop::BLOCKED));
    assert_eq!(fx.job().0, 0);
}

#[test]
fn auto_sync_indexes_new_files_then_skips_unchanged_on_later_ticks() {
    let fx = AutoFixture::new("auto-sync-schedule");
    let mut worker = fx.worker(TEST_TICK, Some(10.0));
    thread::sleep(TEST_TICK / 2);
    assert_eq!(fx.job().0, 0, "nothing runs before the first interval");
    fs::write(fx.root.join("one.rs"), "pub fn first() {}").unwrap();
    fx.wait("first file indexed", |f| f.files() == 1);
    fx.wait_unchanged_tick(1);
    fs::write(fx.root.join("two.py"), "def second(): pass").unwrap();
    fx.wait("new file indexed", |f| f.files() == 2);
    fx.wait_unchanged_tick(2);
    worker.shutdown();
    // A periodic tick can legitimately skip while the previous scan is still running.
    // Check the skip reason after an uncontended tick with the timer stopped.
    fx.wait("idle indexer", |f| !f.job().1);
    fx.tick(Some(10.0));
    assert_eq!(fx.skipped(), None);
    fx.wait_unchanged_tick(2);
}

#[test]
fn auto_sync_skips_above_ram_ceiling_and_recovers() {
    let fx = AutoFixture::new("auto-sync-ram");
    fs::write(fx.root.join("one.rs"), "pub fn first() {}").unwrap();
    let mut worker = fx.worker(TEST_TICK, Some(RAG_AUTO_SYNC_MAX_RAM_PCT + 5.0));
    fx.wait("ram skip", |f| f.skipped() == Some("ram_ceiling"));
    assert_eq!((fx.job().0, fx.files()), (0, 0), "no sync was started");
    worker.shutdown();
    // The ceiling is exclusive, an unreadable sample does not block, and a started
    // sync clears the recorded reason.
    fx.tick(Some(RAG_AUTO_SYNC_MAX_RAM_PCT + 0.1));
    assert_eq!((fx.skipped(), fx.job().0), (Some("ram_ceiling"), 0));
    fx.tick(Some(RAG_AUTO_SYNC_MAX_RAM_PCT));
    assert_eq!((fx.skipped(), fx.job().0), (None, 1));
    fx.wait("sync finish", |f| !f.job().1);
    assert_eq!(fx.files(), 1);
    fx.tick(None);
    assert_eq!((fx.skipped(), fx.job().0), (None, 2));
}

#[test]
fn auto_sync_skips_while_a_sync_runs_and_stops_promptly() {
    let fx = AutoFixture::new("auto-sync-busy");
    fx.state.0.lock().unwrap().running = true;
    let mut worker = fx.worker(TEST_TICK, Some(10.0));
    fx.wait("busy skip", |f| f.skipped() == Some("sync_running"));
    assert_eq!(fx.job().0, 0, "the running job was left alone");
    let started = Instant::now();
    worker.shutdown();
    assert!(started.elapsed() < Duration::from_secs(2));
    // Even a far-off tick is interrupted immediately.
    let mut idle = fx.worker(Duration::from_secs(MAX_RAG_AUTO_SYNC_SECS), Some(10.0));
    let started = Instant::now();
    idle.shutdown();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(fx.job().0, 0);
}

#[test]
fn auto_sync_config_is_off_by_default_and_clamped() {
    let secs = |config: Value, env: Option<&str>| {
        auto_sync_interval(&config, env).map(|d| d.as_secs())
    };
    assert_eq!(secs(json!({}), None), None);
    assert_eq!(secs(Value::Null, None), None);
    assert_eq!(secs(json!({"daemon_rag_sync": {"enabled": false}}), None), None);
    assert_eq!(secs(json!({"daemon_rag_sync": {"interval_secs": 0}}), None), None);
    assert_eq!(secs(json!({"daemon_rag_sync": {"interval_secs": "90"}}), None), None);
    assert_eq!(secs(json!({"daemon_rag_sync": {"enabled": true}}), None), Some(300));
    let interval = |n: u64| json!({"daemon_rag_sync": {"interval_secs": n}});
    assert_eq!(secs(interval(1), None), Some(MIN_RAG_AUTO_SYNC_SECS));
    assert_eq!(secs(interval(600), None), Some(600));
    assert_eq!(secs(interval(u64::MAX), None), Some(MAX_RAG_AUTO_SYNC_SECS));
    // The env var wins when set; zero or garbage turns auto-sync off.
    assert_eq!(secs(interval(600), Some(" 120 ")), Some(120));
    assert_eq!(secs(json!({}), Some("5")), Some(MIN_RAG_AUTO_SYNC_SECS));
    assert_eq!(secs(json!({}), Some("999999")), Some(MAX_RAG_AUTO_SYNC_SECS));
    assert_eq!(secs(interval(600), Some("0")), None);
    assert_eq!(secs(interval(600), Some("soon")), None);
    assert_eq!(secs(interval(600), Some("")), None);
    let state = SyncJob::default();
    let report = |s: &SyncJob| {
        let auto = s.1.lock().unwrap();
        (auto.interval.map(|d| d.as_secs()), auto.skipped_reason)
    };
    assert_eq!(report(&state), (None, None));
    state.set_auto_interval(Some(Duration::from_secs(300)));
    assert_eq!(report(&state), (Some(300), None));
}

#[test]
fn live_cadence_changes_enable_retune_and_disable_the_running_worker() {
    let fx = AutoFixture::new("auto-sync-live");
    let mut worker = AutoSyncWorker::spawn(
        Arc::clone(&fx.state),
        fx.path.clone(),
        fx.fw_dir.clone(),
        fx.store.clone(),
        || Some(10.0),
    )
    .unwrap();
    thread::sleep(TEST_TICK * 3);
    assert_eq!(fx.job().0, 0, "an idle worker never syncs while auto-sync is off");
    // Off -> on wakes the idle worker.
    fx.state.set_auto_interval(Some(TEST_TICK));
    fx.wait("first tick after enabling", |f| f.job().0 > 0);
    // On -> off stops further ticks (a tick already in flight may still finish).
    fx.state.set_auto_interval(None);
    fx.wait("in-flight sync finish", |f| !f.job().1);
    let stopped_at = fx.job().0;
    thread::sleep(TEST_TICK * 4);
    assert_eq!(fx.job().0, stopped_at, "disabled worker must not start syncs");
    assert_eq!(fx.skipped(), None);
    // A far-off cadence is abandoned at once when retuned to a short one.
    fx.state.set_auto_interval(Some(Duration::from_secs(MAX_RAG_AUTO_SYNC_SECS)));
    thread::sleep(TEST_TICK * 2);
    assert_eq!(fx.job().0, stopped_at);
    fx.state.set_auto_interval(Some(TEST_TICK));
    fx.wait("tick after retune", |f| f.job().0 > stopped_at);
    let started = Instant::now();
    worker.shutdown();
    assert!(started.elapsed() < Duration::from_secs(2));
}

fn config_fixture(label: &str, raw: Option<&str>) -> PathBuf {
    let dir = storage::tests::temp_root(label);
    if let Some(raw) = raw {
        fs::write(dir.join(CONFIG_FILE), raw).unwrap();
    }
    dir
}

fn read_config(dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join(CONFIG_FILE)).unwrap()).unwrap()
}

#[test]
fn persist_config_keeps_other_keys_and_drops_a_stale_interval() {
    let dir = config_fixture(
        "auto-sync-persist",
        Some(r#"{"daemon_http":{"enabled":true,"port":7777},"daemon_rag_sync":{"interval_secs":600,"note":"mine"},"z":[1,2]}"#),
    );
    persist_config(&dir, Some(Duration::from_secs(900))).unwrap();
    let on = read_config(&dir);
    assert_eq!(on["daemon_http"], json!({"enabled": true, "port": 7777}));
    assert_eq!(on["z"], json!([1, 2]));
    assert_eq!(
        on["daemon_rag_sync"],
        json!({"interval_secs": 900, "note": "mine", "enabled": true})
    );
    assert_eq!(auto_sync_interval(&on, None), Some(Duration::from_secs(900)));
    persist_config(&dir, None).unwrap();
    let off = read_config(&dir);
    assert_eq!(off["daemon_rag_sync"], json!({"note": "mine", "enabled": false}));
    assert_eq!(off["daemon_http"], on["daemon_http"]);
    assert_eq!(auto_sync_interval(&off, None), None, "off must survive a restart");
    let leftovers = fs::read_dir(&dir).unwrap().filter_map(Result::ok).count();
    assert_eq!(leftovers, 1, "the temp file was renamed away");
}

#[test]
fn persist_config_creates_a_missing_file_and_never_clobbers_a_bad_one() {
    let fresh = config_fixture("auto-sync-fresh", None);
    persist_config(&fresh, Some(Duration::from_secs(60))).unwrap();
    assert_eq!(
        read_config(&fresh),
        json!({"daemon_rag_sync": {"enabled": true, "interval_secs": 60}})
    );
    for raw in ["{broken", "[1]", r#"{"a":1,"a":2}"#] {
        let dir = config_fixture("auto-sync-bad", Some(raw));
        assert_eq!(persist_config(&dir, None), Err("config_invalid"), "{raw}");
        assert_eq!(fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(), raw);
    }
}

fn project_services(fx: &AutoFixture) -> LiveServices {
    let mut live = LiveServices::new().with_rag(Arc::new(
        crate::live_routes::LocalRagBackend::new(fx.path.clone()),
    ));
    live.sync = fx.state.clone();
    live.rag_root = Some(fx.fw_dir.clone());
    live
}

#[test]
fn shared_state_project_changes_run_without_a_retry_worker() {
    let fx = AutoFixture::new("shared-state-projects");
    let budget = crate::resource_telemetry::Background::default();
    let _busy = budget.acquire().unwrap();
    assert!(!fx.state.prepare_worker(true, &budget));
    let live = project_services(&fx);
    projects_changed(Some(&live), Some(&fx.store));
    assert_eq!(fx.job().0, 1);
    fx.wait("shared-state project sweep", |f| !f.job().1);
    assert!(lock(&fx.state.0).error.is_none());
    assert!(!lock(&fx.state.1).retry_projects);
}

#[test]
fn project_changes_retry_after_shared_maintenance_releases_even_with_timer_off() {
    let fx = AutoFixture::new("project-budget");
    let budget = crate::resource_telemetry::Background::default();
    let busy = budget.acquire().unwrap();
    assert!(fx.state.prepare_worker(false, &budget));
    let live = project_services(&fx);
    let mut worker = AutoSyncWorker::spawn(
        fx.state.clone(),
        fx.path.clone(),
        fx.fw_dir.clone(),
        fx.store.clone(),
        || Some(20.),
    )
    .unwrap();
    projects_changed(Some(&live), Some(&fx.store));
    assert_eq!((fx.job().0, fx.skipped()), (0, Some(SKIP_PRESSURE)));
    drop(busy);
    fx.wait("project retry", |f| f.job().0 == 1 && !f.job().1);
    worker.shutdown();
    assert_eq!(fx.skipped(), None);
    assert_eq!(fx.state.report_interval_secs(), None);
    assert!(budget.acquire().is_some());
}

#[test]
fn deferred_project_sweep_checks_pressure_after_manual_sync() {
    let fx = AutoFixture::new("project-follow-up");
    let t = crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(90., 10.);
    let budget = crate::resource_telemetry::Background::new(t.pressure.clone());
    assert!(fx.state.prepare_worker(false, &budget));
    {
        // Hold the job lock so the project change precedes worker completion.
        let mut job = lock(&fx.state.0);
        launch(
            &mut job,
            &fx.state,
            fx.path.clone(),
            Some(fx.fw_dir.clone()),
            fx.store.clone(),
            Trigger::Manual,
        )
        .unwrap();
        job.projects_pending = true;
    }
    fx.wait("manual sync", |f| !f.job().1);
    assert_eq!((fx.job().0, fx.skipped()), (1, Some(SKIP_PRESSURE)));
    assert!(lock(&fx.state.0).error.is_none());
    assert!(lock(&fx.state.1).retry_projects);
}

#[test]
fn w24_background_rag_respects_probe_estop_and_other_workers() {
    let fx = AutoFixture::new("rag-budget");
    let budget = crate::resource_telemetry::Background::default();
    assert!(fx.state.prepare_worker(false, &budget));
    let busy = budget.acquire().unwrap();
    fx.tick(Some(90.));
    assert_eq!(fx.skipped(), Some(SKIP_RAM_CEILING));
    fx.tick(Some(20.));
    assert_eq!(fx.skipped(), Some("background_pressure"));
    assert_eq!(fx.job().0, 0);
    assert!(fx.sync().is_ok(), "manual sweep remains available");
    crate::estop::engage(fx.store.state_dir(), None, chrono::Utc::now()).unwrap();
    fx.tick(Some(20.));
    assert_eq!(fx.skipped(), Some(crate::estop::BLOCKED));
    crate::estop::clear(fx.store.state_dir()).unwrap();
    drop(busy);
    fx.tick(Some(20.));
    assert_eq!(fx.job().0, 1);
    fx.wait("release after sync", |f| !f.job().1);
    assert!(budget.acquire().is_some());
}
