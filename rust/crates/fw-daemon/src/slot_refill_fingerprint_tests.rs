use super::*;
use crate::{
    auto_policy::AutoPolicyStore,
    backlog::{Entry, Ledger},
    runner::{SessionService, StubAgentRunner},
    storage::tests::TempDir,
    threads::{DelegateState, ThreadStore},
};
use std::{path::PathBuf, sync::Arc};

struct Fixture {
    _root: TempDir,
    dir: PathBuf,
    svc: SessionService,
    runner: Arc<StubAgentRunner>,
    rt: SlotRefillRuntime,
    status: Value,
}

impl Fixture {
    fn new(full: bool) -> Self {
        let root = TempDir::new("refill-fingerprint");
        let dir = root.path().join("daemon");
        Ledger::open(&dir).unwrap();
        let runner = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
        let mut rt = SlotRefillRuntime::new(AutoPolicyStore::new(&dir));
        rt.idle.disabled = full;
        let patch = json!({"engine_settings":{
            "disk_free_gb":50,"tailscale_enabled":false,"tailscale_hosts":"",
            "phone_https_bridge":false,"parallel_streams":null,
            "slot_refill":{"enabled":true,"min_active_streams":2},
            "limits":{"max_concurrent_agents":null,"max_open_prs":null,"max_backlog_items":null}
        }});
        ToggleStore::new(&dir)
            .apply_patch(&serde_json::from_value(patch).unwrap(), 123)
            .unwrap();
        let status = json!({"provider_pacing_modes":{"codex":"normal"}, "meters":{"codex":{
            "as_of":chrono::Utc::now().to_rfc3339(), "ok":true,"stale":false,
            "five_hour":{"pct":20.0},"weekly":{"pct":35.0}
        }}});
        Self {
            _root: root,
            dir,
            svc,
            runner,
            rt,
            status,
        }
    }

    fn tick(&mut self, ram: f64) -> Value {
        tick(
            &mut self.rt,
            &self.status,
            Some(epoch_now()),
            || Some(0),
            Some(&self.svc),
            || Some(ram),
        )
        .unwrap();
        let doc: Value =
            serde_json::from_slice(&fs::read(self.dir.join(OUTPUT_FILE)).unwrap()).unwrap();
        doc["summary"].clone()
    }

    fn enqueue(&self) {
        let path = self.dir.parent().unwrap().join("checkout");
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        Ledger::open(&self.dir)
            .unwrap()
            .upsert(&Entry {
                repo: "repo".into(),
                worktree: Some(path.to_string_lossy().into_owned()),
                title: "Implement feature".into(),
                branch: Some("queue".into()),
                ..Default::default()
            })
            .unwrap();
    }

    fn running(&mut self) -> (Connection, String) {
        self.enqueue();
        assert_eq!(self.tick(40.)["launched"], 1);
        let db = Connection::open(self.dir.join("backlog.sqlite3")).unwrap();
        // The persisted delegate still owns its checkout. Remove just the
        // backlog path so settlement leaves the idle fingerprint unchanged.
        db.execute("UPDATE backlog_items SET worktree=NULL", [])
            .unwrap();
        self.tick(40.);
        self.tick(40.);
        assert_eq!(self.rt.idle.hits, 1);
        (db, self.runner.recorded_runs()[0].run_id.clone())
    }
}

#[test]
fn idle_and_enqueue_match_forced_full_plans_with_no_missed_dispatches() {
    let mut cached = Fixture::new(false);
    let mut full = Fixture::new(true);
    for i in 0..10 {
        if i == 7 {
            cached.enqueue();
            full.enqueue();
        }
        let ram = if i == 7 || i == 3 { 90. } else { 40. };
        let actual = cached.tick(ram);
        let expected = full.tick(ram);
        for field in [
            "planned_refills",
            "launched",
            "dispatch_status",
            "active_slots",
            "open_slots",
        ] {
            assert_eq!(actual[field], expected[field], "{field} at tick {i}");
        }
        assert_eq!(
            cached.runner.recorded_runs().len(),
            full.runner.recorded_runs().len()
        );
    }
    assert_eq!(cached.runner.recorded_runs().len(), 1);
    assert!(cached.rt.idle.hits >= 6);
    assert!(!cached.rt.idle.disabled);
}

#[test]
fn unchanged_idle_input_still_stops_an_overloaded_build() {
    let mut f = Fixture::new(false);
    let (_db, id) = f.running();
    f.tick(99.);
    assert_eq!(
        f.svc.get_delegate(&id).unwrap().state,
        DelegateState::Cancelled
    );
    assert_eq!(f.rt.idle.hits, 2);
}

#[test]
fn unchanged_idle_input_still_recovers_interrupted_launch() {
    let mut f = Fixture::new(false);
    let (db, id) = f.running();
    db.execute_batch(
        "UPDATE refill_claims SET owner_start=1;
        INSERT OR IGNORE INTO refill_launching SELECT run_id FROM refill_claims;",
    )
    .unwrap();
    f.tick(40.);
    assert_eq!(
        f.svc.get_delegate(&id).unwrap().state,
        DelegateState::Failed
    );
    assert_eq!(
        db.query_row("SELECT status FROM backlog_items", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "blocked"
    );
    assert_eq!(f.rt.idle.hits, 2);
}

#[test]
fn peer_whose_claim_disappeared_is_removed_before_reusing_idle_input() {
    let mut f = Fixture::new(false);
    f.tick(40.);
    f.rt.peers.track("finished", "peer", "parent", "codex");
    assert_eq!(f.rt.peers.len(), 1);
    assert_eq!(f.tick(40.)["active_slots"], 0);
    assert_eq!(f.rt.peers.len(), 0);
    assert_eq!(f.rt.idle.hits, 1);
}

#[test]
fn periodic_full_validation_uses_the_real_dispatch_on_drift() {
    let mut f = Fixture::new(false);
    f.tick(40.);
    f.tick(40.);
    assert_eq!(f.rt.idle.validations, 1);
    f.rt.idle.validated.as_mut().unwrap().1 -= VALIDATE_EVERY;
    f.enqueue();
    f.rt.idle.stale_probe = true;
    assert_eq!(f.tick(40.)["launched"], 1);
    assert_eq!(f.rt.idle.validations, 2);
    assert!(f.rt.idle.disabled);
    assert_eq!(f.runner.recorded_runs().len(), 1);
}

#[test]
fn steady_idle_revalidates_every_four_daemon_intervals_without_drift() {
    let mut f = Fixture::new(false);
    for i in 0..40 {
        if i > 0 && i % 4 == 0 {
            f.rt.idle.validated.as_mut().unwrap().1 -= VALIDATE_EVERY;
        }
        let plan = f.tick(40.);
        assert_eq!(plan["planned_refills"], 0);
        assert_eq!(plan["launched"], 0);
        assert!(!f.rt.idle.disabled);
    }
    assert_eq!((f.rt.idle.hits, f.rt.idle.validations), (30, 10));
    assert!(f.runner.recorded_runs().is_empty());
}

/// Run in a dedicated process with a temporary home so process CPU and RSS
/// include the real daemon loop and its workers, without other test threads.
#[test]
#[ignore = "three-minute isolated idle resource measurement"]
fn idle_daemon_resource_sample() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let f = Fixture::new(false);
    let stop = AtomicBool::new(false);
    let started = Instant::now();
    let first_poll = epoch_now();
    // Match the CLI default and cover two periodic shadow validations.
    let outcome = crate::runtime::run_with_poll(&f.dir, Duration::from_secs(30), &stop, || {
        if started.elapsed() >= Duration::from_secs(180) {
            stop.store(true, Ordering::Relaxed);
        }
        let mut status = f.status.clone();
        let now = json!(chrono::Utc::now().to_rfc3339());
        status["snapshot_at"] = now.clone();
        status["meters"]["codex"]["as_of"] = now;
        Ok(status)
    }).unwrap();
    assert_eq!(outcome, crate::runtime::RunOutcome::Finished);
    let doc: Value = serde_json::from_slice(&fs::read(f.dir.join(OUTPUT_FILE)).unwrap()).unwrap();
    assert_eq!(doc["summary"]["source"], "daemon_live");
    assert!(doc["observed_at"].as_f64().unwrap() >= first_poll + 140.0);
}
