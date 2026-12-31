use super::*;
use crate::runner::{
    CancelOutcome, CommandPlan, CompletionSink, LaunchCommit, PermissionMode, RunHandle, RunRequest, RunnerError,
    RunnerPermit, StartDelegateRequest,
};
use crate::{managed::MODE_DENIED, workload_balancer::WorkloadBalancer, worktrees::RefillChecks};

const WRITE: &str = "Improve documentation";

fn limit(f: &Fixture, mode: &str) {
    let policy = json!({"schema_version":1,"organization":"Example","limits":{"max_runtime_mode":mode}});
    fs::write(&f.svc.managed_policy_path, policy.to_string()).unwrap();
}

fn managed(mode: &str) -> Fixture {
    let mut f = Fixture::new();
    f.svc.managed_policy_path = f.git.base.join("policy.json");
    limit(&f, mode);
    run_test_git(&f.git.repo, &["update-ref", "refs/remotes/origin/dev", "HEAD"]);
    f
}

fn refill(
    f: &Fixture, checks: &mut RefillChecks, failover: Option<&WorkloadBalancer>, mut admit: impl FnMut(),
) -> &'static str {
    let (id, rev): (String, String) = f.db.query_row(
        "SELECT id,updated_at FROM backlog_items", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    crate::backlog::Ledger::open(&f.git.base.join("daemon")).unwrap().refill_checked(
        checks, &id, |_, _| { admit(); Ok(()) }, &f.svc, "codex", ("gpt-6.3-astra", None),
        &rev, failover, |_, _| true).unwrap()
}

#[test]
fn slot_refill_managed_limit_denial_keeps_failover_and_retries_free() {
    // The limit is either strict from the start or tightened after the claim's admission.
    for tightened in [false, true] {
        let mut f = managed(if tightened { "auto" } else { "approval-required" });
        f.queue(WRITE, "todo");
        assert_eq!(f.run(99.)["launched"], 0);
        let id: String = f.db.query_row("SELECT id FROM backlog_items", [], |r| r.get(0)).unwrap();
        let threads = f.svc.list_threads().unwrap();
        let mut checks = RefillChecks::default();
        checks.repos = f.runtime.repos.clone();
        // Three failures would exhaust the item's retries.
        for _ in 0..3 {
            // A lease expires in real time, so each attempt gets a new one.
            let (a, _b) = crate::failover_leases::tests::pair();
            if tightened { limit(&f, "auto"); }
            let mut admissions = 0;
            let outcome = refill(&f, &mut checks, Some(&a), || {
                admissions += 1;
                limit(&f, "approval-required");
            });
            assert_eq!((outcome, admissions), (MODE_DENIED, usize::from(tightened)));
            assert_eq!(a.check_refill(&id), Ok(()), "no replicated reservation");
            assert_eq!(f.svc.list_threads().unwrap(), threads);
            assert_eq!(f.count("SELECT count(*) FROM refill_claims"), 0);
            assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE status='todo' AND worktree IS NULL"), 1);
            assert_eq!(f.count("SELECT count(*) FROM backlog_events WHERE event_kind IN ('auto_refill_failed','auto_refill_uncertain')"), 0);
            assert!(!f.git.worktree_root.join("refill-BL-0001").exists());
        }
        assert!(f.runner.recorded_runs().is_empty());
        limit(&f, "auto-accept-edits");
        let (a, _b) = crate::failover_leases::tests::pair();
        assert_eq!(refill(&f, &mut checks, Some(&a), || {}), "launched");
        assert_eq!(a.check_refill(&id), Err("conflict"), "the launch is reserved");
        assert_eq!(f.runner.recorded_runs().len(), 1);
    }
}

#[test]
fn slot_refill_managed_limit_does_not_block_read_only_items() {
    let mut f = managed("approval-required");
    let item = |id: &str, title: &str, priority: &str| json!({
        "id":id,"status":"todo","repo":"Sample/Project","title":title,"priority":priority});
    fs::write(f.git.base.join("backlog-queue.json"), json!({"schema_version":1,"items":[
        item("BL-0001", WRITE, "P0"), item("BL-0002", "[read-only] Investigate documentation", "P1"),
    ]}).to_string()).unwrap();
    // A write item may use the only planned slot, so allow a second tick.
    for _ in 0..2 { f.run(40.); }
    assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE status='in_progress' AND priority='P1'"), 1);
    assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE status='todo' AND priority='P0'"), 1);
    let runs = f.runner.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].plan.args.iter().any(|a| a == "read-only"), "{:?}", runs[0].plan.args);
}

#[test]
fn slot_refill_write_requires_matching_local_checkout() {
    let project = "sample/project";
    for (title, repo, branch, configured, expected) in [
        (WRITE, project, None, true, "launched"),
        (WRITE, project, Some("wrong"), true, "conflict"),
        (WRITE, "other/project", None, true, "conflict"),
        // Without configured repositories nothing can prove the checkout.
        (WRITE, project, None, false, "conflict"),
        ("[read-only] Investigate documentation", project, Some("wrong"), true, "launched"),
    ] {
        let case = format!("{title} {repo} {branch:?} {configured}");
        let mut f = managed("auto");
        let head = run_test_git(&f.git.repo, &["symbolic-ref", "--short", "HEAD"]);
        crate::backlog::Ledger::open(&f.git.base.join("daemon")).unwrap().upsert(&crate::backlog::Entry {
            repo: repo.into(), title: title.into(),
            worktree: Some(f.git.repo.to_string_lossy().into_owned()),
            branch: Some(branch.unwrap_or(head.trim()).into()), ..Default::default()
        }).unwrap();
        let mut checks = RefillChecks::default();
        if configured {
            checks.repos = crate::worktrees::RefillRepos::new(f.runtime.worktrees.clone().unwrap());
        } else {
            f.runtime.worktrees = None;
            f.runtime.repos = Default::default();
        }
        assert_eq!(f.count("SELECT count(*) FROM queue_links"), 0);
        if expected == "conflict" {
            // The scheduler skips it too, so it cannot hold a place in the plan.
            assert_eq!(f.run(40.)["launched"], 0, "{case}");
        }
        assert_eq!(refill(&f, &mut checks, None, || {}), expected, "{case}");
        let launched = usize::from(expected == "launched");
        assert_eq!(f.runner.recorded_runs().len(), launched, "{case}");
        assert_eq!(f.count("SELECT count(*) FROM refill_claims") as usize, launched, "{case}");
    }
}

#[test]
fn slot_refill_refusals_before_the_launch_never_use_up_the_reservation() {
    struct Refuses;
    impl peer::PeerLaunch for Refuses {
        fn start(&self, _: &WorkloadBalancer, _: &SessionService, _: Value,
            _: peer::Gate<'_>) -> Result<(), u16> {
            Err(503)
        }
    }
    const PORTABLE: &str = "[portable read-only] Review documentation";
    // (title, late admission allowed, prompt approved, peer)
    for (case, title, admitted, approved, peer) in [
        ("late admission", WRITE, false, true, None),
        ("approval", WRITE, true, false, None),
        ("peer approval", PORTABLE, true, false, Some(&Refuses as &dyn peer::PeerLaunch)),
        ("peer admission", PORTABLE, false, true, Some(&Refuses as &dyn peer::PeerLaunch)),
        ("peer guard", PORTABLE, true, true, Some(&Refuses as &dyn peer::PeerLaunch)),
    ] {
        let mut f = managed("auto");
        f.queue(title, "todo");
        assert_eq!(f.run(99.)["launched"], 0);
        let threads = f.svc.list_threads().unwrap();
        let mut checks = RefillChecks::default();
        checks.repos = f.runtime.repos.clone();
        let mut attempt = |admitted: bool, approved: bool, peer: Option<&dyn peer::PeerLaunch>| {
            let (a, _b) = crate::failover_leases::tests::pair();
            let (id, rev): (String, String) = f.db.query_row(
                "SELECT id,updated_at FROM backlog_items", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            let outcome = crate::backlog::Ledger::open(&f.git.base.join("daemon")).unwrap().refill_planned(
                &mut checks, &id,
                // The first call has no settings; the last one runs next to the launch.
                |_, settings| if settings.is_none() || admitted { Ok(()) } else { Err("ram_limit") },
                &f.svc, "codex", ("gpt-6.3-astra", None), &rev, Some(&a), peer, |_, _| approved).unwrap();
            (outcome, a.check_refill(&id))
        };
        // Three failures would exhaust the item's retries.
        for _ in 0..3 {
            let (outcome, reservation) = attempt(admitted, approved, peer);
            assert_ne!(outcome, "launched", "{case}");
            if case == "peer guard" { assert_eq!(outcome, "peer_refill_unavailable"); }
            assert_eq!(reservation, Ok(()), "{case}: {outcome} left a permanent reservation");
            assert_eq!(f.svc.list_threads().unwrap(), threads, "{case}");
            assert_eq!(f.count("SELECT count(*) FROM refill_claims"), 0, "{case}");
            assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE status='todo'"), 1, "{case}");
        }
        assert!(f.runner.recorded_runs().is_empty(), "{case}");
        assert_eq!(attempt(true, true, None), ("launched", Err("conflict")), "{case}");
        assert_eq!(f.runner.recorded_runs().len(), 1, "{case}");
    }
}

/// Takes the same durable steps as a real peer launch, without a peer.
struct Starts(std::path::PathBuf);
impl peer::PeerLaunch for Starts {
    fn start(&self, _: &WorkloadBalancer, _: &SessionService, body: Value,
        reserve: peer::Gate<'_>) -> Result<(), u16> {
        crate::backlog::begin_refill_launch(&self.0, body["id"].as_str().unwrap()).unwrap();
        reserve(peer::Phase::Reserve).and_then(|()| reserve(peer::Phase::BeforeWrite)).map_err(|_| 503u16)
    }
}

#[test]
fn slot_refill_peer_rejections_after_reservation_are_distinct_from_lost_replies() {
    struct Rejects(Starts, u16);
    impl peer::PeerLaunch for Rejects {
        fn start(&self, b: &WorkloadBalancer, svc: &SessionService, body: Value,
            reserve: peer::Gate<'_>) -> Result<(), u16> {
            self.0.start(b, svc, body, reserve)?;
            Err(self.1)
        }
    }
    for code in [409, 503, 502] {
        let mut f = managed("auto");
        f.queue("[portable read-only] Review docs", "todo");
        assert_eq!(f.run(99.)["launched"], 0);
        let dir = f.git.base.join("daemon");
        let (a, _b) = crate::failover_leases::tests::pair();
        let attempt = |peer: &dyn peer::PeerLaunch| {
            let (id, rev): (String, String) = f.db.query_row(
                "SELECT id,updated_at FROM backlog_items", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            crate::backlog::Ledger::open(&dir).unwrap().refill_planned(
                &mut RefillChecks::default(), &id, |_, _| Ok(()), &f.svc, "codex",
                ("gpt-6.3-astra", None), &rev, Some(&a), Some(peer), |_, _| true,
            ).unwrap()
        };
        let outcome = attempt(&Rejects(Starts(dir.clone()), code));
        assert_eq!(outcome, if code == 502 { "launch_uncertain" } else { "peer_refill_unavailable" });
        assert_eq!(f.count("SELECT count(*) FROM backlog_events WHERE event_kind='auto_refill_failed'"), i64::from(code == 409));
        assert_eq!(f.count("SELECT count(*) FROM refill_launching"), i64::from(code == 502));
        if code == 503 {
            // The ledger survived a reinstall but the old group's claim did not.
            let standalone = crate::failover_leases::tests::alone();
            let (new_group, standby) = crate::failover_leases::tests::pair();
            for (host, reason) in [(&standalone, "conflict"), (&new_group, "conflict"), (&standby, "lease_fenced")] {
                assert_eq!(refill(&f, &mut RefillChecks::default(), Some(host), || {}), reason);
            }
            // Even with the same item and member names, a new group's vote is unrelated.
            let (id, stamp): (String, i64) = f.db.query_row(
                "SELECT item_id,json_extract(detail_json,'$.refill_stamp') FROM backlog_events
                 WHERE event_kind='auto_refill_reserved'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            assert!(stamp > 0 && a.holds_reservation("backlog", &id, stamp));
            let other = if stamp == 1 { 2 } else { 1 };
            new_group.reserve_launch("backlog", &id, other).unwrap();
            assert!(new_group.reserve_launch("backlog", &id, i64::MAX).is_err());
            assert_eq!(refill(&f, &mut RefillChecks::default(), Some(&new_group), || {}), "conflict");
            assert!(f.runner.recorded_runs().is_empty());
        }
        assert_eq!(attempt(&Starts(dir.clone())), if code == 503 { "launched" } else { "conflict" });
    }
}

#[test]
fn slot_refill_dial_failure_reuses_only_the_confirmed_vote() {
    use crate::failover_leases::tests::transfer;
    struct Dial<'a>(&'a Path, Option<&'a WorkloadBalancer>);
    impl peer::PeerLaunch for Dial<'_> {
        fn start(&self, owner: &WorkloadBalancer, _: &SessionService, body: Value,
            gate: peer::Gate<'_>) -> Result<(), u16> {
            crate::backlog::begin_refill_launch(self.0, body["id"].as_str().unwrap()).unwrap();
            gate(peer::Phase::Reserve).unwrap();
            if let Some(next) = self.1 {
                transfer(owner, next);
                assert!(gate(peer::Phase::BeforeWrite).is_err());
            }
            Err(503)
        }
    }
    let mut f = managed("auto");
    f.queue("[portable read-only] Review docs", "todo");
    assert_eq!(f.run(99.)["launched"], 0);
    let dir = f.git.base.join("daemon");
    let (a, b) = crate::failover_leases::tests::pair();
    let id: String = f.db.query_row("SELECT id FROM backlog_items", [], |r| r.get(0)).unwrap();
    let attempt = |peer: &dyn peer::PeerLaunch| {
        let rev: String = f.db.query_row("SELECT updated_at FROM backlog_items", [], |r| r.get(0)).unwrap();
        crate::backlog::Ledger::open(&dir).unwrap().refill_planned(
            &mut RefillChecks::default(), &id, |_, _| Ok(()), &f.svc, "codex",
            ("gpt-6.3-astra", None), &rev, Some(&a), Some(peer), |_, _| true,
        ).unwrap()
    };
    assert_eq!(attempt(&Dial(&dir, None)), "peer_refill_unavailable");
    assert!(crate::failover_leases::tests::has_claim(&b, "backlog", &id));
    assert_eq!(f.count("SELECT count(*) FROM refill_launching"), 0);
    assert_eq!(f.count("SELECT count(*) FROM backlog_events WHERE event_kind='auto_refill_reserved'"), 1);
    assert_eq!(attempt(&Dial(&dir, Some(&b))), "lease_fenced");
    assert_eq!(f.count("SELECT count(*) FROM refill_launching"), 0);
    transfer(&b, &a);
    assert_eq!(attempt(&Starts(dir.clone())), "launched");
}

#[test]
fn slot_refill_peer_cache_contention_refuses_before_write_and_preserves_retry() {
    struct Busy<'a>(&'a Path);
    impl peer::PeerLaunch for Busy<'_> {
        fn start(&self, owner: &WorkloadBalancer, _: &SessionService, body: Value,
            gate: peer::Gate<'_>) -> Result<(), u16> {
            use std::{sync::mpsc, time::Duration};
            crate::backlog::begin_refill_launch(self.0, body["id"].as_str().unwrap()).unwrap();
            gate(peer::Phase::Reserve).unwrap();
            std::thread::scope(|scope| {
                let (locked, ready) = mpsc::channel();
                let (release, wait) = mpsc::channel();
                let writer = scope.spawn(move || owner.with_locked_peer_cache(|| {
                    locked.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(3)).is_ok()
                }));
                ready.recv().unwrap();
                let result = gate(peer::Phase::BeforeWrite);
                let _ = release.send(());
                assert!(writer.join().unwrap(), "the final check waited for the peer cache");
                assert!(matches!(result, Err(crate::runner::ServiceError::Unavailable("lease_fenced"))));
                Err(503)
            })
        }
    }
    let (owner, _standby) = crate::failover_leases::tests::pair();
    for b in [crate::failover_leases::tests::alone(), owner] {
        let mut f = managed("auto");
        f.queue("[portable read-only] Review docs", "todo");
        assert_eq!(f.run(99.)["launched"], 0);
        let dir = f.git.base.join("daemon");
        let attempt = |peer: &dyn peer::PeerLaunch| {
            let (id, rev): (String, String) = f.db.query_row(
                "SELECT id,updated_at FROM backlog_items", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            crate::backlog::Ledger::open(&dir).unwrap().refill_planned(
                &mut RefillChecks::default(), &id, |_, _| Ok(()), &f.svc, "codex",
                ("gpt-6.3-astra", None), &rev, Some(&b), Some(peer), |_, _| true,
            ).unwrap()
        };
        assert_eq!(attempt(&Busy(&dir)), "lease_fenced");
        assert_eq!(f.count("SELECT count(*) FROM refill_launching"), 0);
        assert_eq!(f.count("SELECT count(*) FROM backlog_events WHERE event_kind='auto_refill_failed'"), 0);
        assert_eq!(attempt(&Starts(dir.clone())), "launched");
    }
}

#[test]
fn slot_refill_peer_outcomes_match_local_ones() {
    use crate::{backlog::PeerEnd, threads::DelegateState as S};
    for (end, status, kind) in [
        (PeerEnd::State(S::Completed), "in_review", "auto_refill_completed"),
        (PeerEnd::State(S::NoChange), "in_review", "auto_refill_completed"),
        (PeerEnd::State(S::Blocked), "blocked", "auto_refill_blocked"),
        (PeerEnd::State(S::Continued), "blocked", "auto_refill_blocked"),
        (PeerEnd::State(S::Cancelled), "blocked", "auto_refill_cancelled"),
        (PeerEnd::State(S::Failed), "blocked", "auto_refill_uncertain"),
        (PeerEnd::Lost, "blocked", "auto_refill_uncertain"),
    ] {
        let mut f = managed("auto");
        f.queue("[portable read-only] Review documentation", "todo");
        assert_eq!(f.run(99.)["launched"], 0);
        let (id, rev): (String, String) = f.db.query_row(
            "SELECT id,updated_at FROM backlog_items", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let mut checks = RefillChecks::default();
        checks.repos = f.runtime.repos.clone();
        let (a, _b) = crate::failover_leases::tests::pair();
        let mut ledger = crate::backlog::Ledger::open(&f.git.base.join("daemon")).unwrap();
        assert_eq!(ledger.refill_planned(&mut checks, &id, |_, _| Ok(()), &f.svc, "codex",
            ("gpt-6.3-astra", None), &rev, Some(&a), Some(&Starts(f.git.base.join("daemon"))), |_, _| true).unwrap(), "launched");
        let run: String = f.db.query_row("SELECT run_id FROM refill_claims", [], |r| r.get(0)).unwrap();
        assert!(!ledger.peer_progress(&run, None).unwrap());
        assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE status='in_progress'"), 1);
        if matches!(end, PeerEnd::State(S::Completed)) {
            let dir = f.git.base.join("daemon");
            let parent = f.svc.list_threads().unwrap().into_iter()
                .find(|t| t.title == format!("Backlog {id}")).unwrap().id;
            let remote = WorkloadBalancer::new(dir.clone());
            remote.simulated_completion(&run, &parent);
            let mut pending = peer::Pending::default();
            pending.track(&run, "linked.example.org", &parent, "codex");
            f.db.execute_batch("CREATE TRIGGER fail_once BEFORE UPDATE ON backlog_items
                BEGIN SELECT RAISE(ABORT, 'ledger unavailable'); END;").unwrap();
            assert!(pending.refresh(&dir, Some(&remote), Some(&f.svc)).is_err());
            assert_eq!(pending.len(), 1);
            f.db.execute_batch("DROP TRIGGER fail_once").unwrap();
            let save = |text| peer::save_receipt(Some(&f.svc), &parent, &run, text, S::Completed);
            assert!(matches!(save("different result"), PeerEnd::Lost));
            assert!(matches!(save("Peer finished without a summary"), PeerEnd::State(S::Completed)));
            // The result was verified before the failed write. Neither the remote
            // nor a second thread write is available during the ledger retry.
            pending.refresh(&dir, None, None).unwrap();
            assert_eq!(pending.len(), 0);
            assert_eq!(f.svc.get_thread(&parent).unwrap().messages.iter().filter(|m| m.id == run).count(), 1);
        } else {
            assert!(ledger.peer_progress(&run, Some(end)).unwrap());
        }
        assert_eq!(f.count(&format!("SELECT count(*) FROM backlog_items WHERE status='{status}'")), 1, "{end:?}");
        assert_eq!(f.count(&format!("SELECT count(*) FROM backlog_events WHERE event_kind='{kind}'")), 1, "{end:?}");
    }
}

/// Calls the same ownership hooks as the runner that starts real processes.
struct Hooked(StubAgentRunner);
impl crate::runner::AgentRunner for Hooked {
    fn active_delegate_count(&self) -> Option<usize> { self.0.active_delegate_count() }
    fn start(&self, request: &RunRequest, plan: &CommandPlan, sink: Arc<dyn CompletionSink>) -> Result<RunHandle, RunnerError> {
        self.start_committed(request, plan, sink, RunnerPermit::unlimited(), &mut || Ok(()))
    }
    fn start_committed(&self, request: &RunRequest, plan: &CommandPlan, sink: Arc<dyn CompletionSink>,
        _: RunnerPermit, commit: LaunchCommit<'_>) -> Result<RunHandle, RunnerError> {
        let lost = |e: std::io::Error| RunnerError::ExecutionFailed(e.to_string());
        sink.worker_launching(&request.run_id).map_err(lost)?;
        commit()?;
        sink.worker_started(&request.run_id, std::process::id()).map_err(lost)?;
        self.0.start(request, plan, sink)
    }
    fn cancel(&self, id: &str) -> Result<CancelOutcome, RunnerError> { self.0.cancel(id) }
}

#[test]
fn slot_refill_run_from_a_linked_computer_needs_no_claim_on_the_receiver() {
    // Two computers, each with its own daemon directory.
    let (mut sender, mut receiver) = (managed("auto"), managed("auto"));
    for f in [&mut sender, &mut receiver] {
        f.queue("[portable read-only] Review documentation", "todo");
        assert_eq!(f.run(99.)["launched"], 0);
    }
    let (id, rev): (String, String) = sender.db.query_row(
        "SELECT id,updated_at FROM backlog_items", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    let mut checks = RefillChecks::default();
    checks.repos = sender.runtime.repos.clone();
    let (a, _b) = crate::failover_leases::tests::pair();
    let dir = sender.git.base.join("daemon");
    assert_eq!(crate::backlog::Ledger::open(&dir).unwrap().refill_planned(&mut checks, &id, |_, _| Ok(()), &sender.svc,
        "codex", ("gpt-6.3-astra", None), &rev, Some(&a), Some(&Starts(dir.clone())), |_, _| true).unwrap(), "launched");
    let run: String = sender.db.query_row("SELECT run_id FROM refill_claims", [], |r| r.get(0)).unwrap();
    assert!(run.starts_with("refill-BL-"));

    let policy = receiver.svc.managed_policy_path.clone();
    let runner = Arc::new(Hooked(StubAgentRunner::new()));
    receiver.svc = SessionService::new(
        ThreadStore::open(&receiver.git.base.join("daemon")).unwrap(), runner.clone());
    receiver.svc.managed_policy_path = policy;
    let parent = receiver.svc.create_thread(crate::threads::NewThread {
        id: None, title: "Linked work".into(), provider: "codex".into(), model: "gpt-6.3-astra".into(), project_id: None,
    }, chrono::Utc::now()).unwrap();
    let (started, _) = receiver.svc.create_delegate(StartDelegateRequest {
        id: Some(run.clone()), parent_thread_id: parent.id, provider: "codex".into(), model: "gpt-6.3-astra".into(),
        prompt: "Review documentation".into(), permission_mode: Some(PermissionMode::ReadOnly), ..Default::default()
    }, chrono::Utc::now()).expect("the receiver has no claim for the sender's run id");
    assert_eq!((started.id.as_str(), started.state), (run.as_str(), crate::threads::DelegateState::Working));
    assert_eq!(receiver.count("SELECT count(*) FROM refill_claims"), 0);

    // The receiver never starts the same item twice. It waits for the linked run to end.
    let mut checks = RefillChecks::default();
    checks.repos = receiver.runtime.repos.clone();
    assert_eq!(refill(&receiver, &mut checks, None, || {}), "conflict");
    runner.0.finish_success(&run, "done").unwrap();
    // Its own refill still records the worker that owns the claim.
    assert_eq!(refill(&receiver, &mut checks, None, || {}), "launched");
    assert_eq!(receiver.count("SELECT count(*) FROM refill_claims WHERE worker_pid IS NOT NULL"), 1);
}

#[test]
fn slot_refill_refused_preflight_can_retry_on_the_same_failover_lease() {
    let mut f = managed("auto");
    f.queue(WRITE, "todo");
    assert_eq!(f.run(99.)["launched"], 0);
    let id: String = f.db.query_row("SELECT id FROM backlog_items", [], |r| r.get(0)).unwrap();
    let mut checks = RefillChecks::default();
    checks.repos = f.runtime.repos.clone();
    let (a, _b) = crate::failover_leases::tests::pair();
    let failed = "SELECT count(*) FROM backlog_events WHERE event_kind='auto_refill_failed'";
    let free = |case: &str| {
        assert_eq!(a.check_refill(&id), Ok(()), "{case} left a permanent reservation");
        assert_eq!(f.count("SELECT count(*) FROM refill_claims"), 0, "{case}");
        assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE status='todo'"), 1, "{case}");
    };
    f.runner.set_behavior(StubBehavior::FailStart { message: "executable not found".into() });
    assert_eq!(refill(&f, &mut checks, Some(&a), || {}), "launch_failed");
    free("a refused preflight");
    assert_eq!(f.count(failed), 1);
    // The failed attempt starts the normal retry delay. An edit of the item ends the delay.
    assert_eq!(refill(&f, &mut checks, Some(&a), || {}), "conflict");
    f.db.execute("INSERT INTO backlog_events(item_id,at,event_kind,detail_json) VALUES (?,?,'upsert','{}')",
        rusqlite::params![id, chrono::Utc::now().to_rfc3339()]).unwrap();

    // An emergency stop during admission is a hold, not a failed attempt.
    f.runner.set_behavior(StubBehavior::StayWorking);
    let dir = f.git.base.join("daemon");
    let outcome = refill(&f, &mut checks, Some(&a), || crate::estop::engage(&dir, None, chrono::Utc::now()).unwrap());
    assert_eq!(outcome, crate::estop::BLOCKED);
    free("an emergency stop");
    assert_eq!(f.count(failed), 1);
    crate::estop::clear(&dir).unwrap();

    assert_eq!(refill(&f, &mut checks, Some(&a), || {}), "launched");
    assert_eq!(a.check_refill(&id), Err("conflict"), "the launch is reserved");
    assert_eq!(f.runner.recorded_runs().len(), 1);
}

#[test]
fn slot_refill_peer_stops_during_replication_and_quarantines_lost_votes() {
    use crate::failover_leases::tests::{after_vote, has_claim, pair, poll};
    for lost in [true, false] {
        let mut f = managed("auto");
        let dir = f.git.base.join("daemon");
        f.queue("[portable read-only] Review documentation", "todo");
        assert_eq!(f.run(99.)["launched"], 0);
        let (a, b) = pair();
        let root = dir.clone();
        after_vote(&a, move || {
            if !lost {
                crate::estop::engage(&root, None, chrono::Utc::now()).unwrap();
            }
            !lost
        });
        let id: String = f.db.query_row("SELECT id FROM backlog_items", [], |r| r.get(0)).unwrap();
        let attempt = || {
            let rev: String = f.db.query_row("SELECT updated_at FROM backlog_items", [], |r| r.get(0)).unwrap();
            crate::backlog::Ledger::open(&dir).unwrap().refill_planned(
                &mut RefillChecks::default(), &id, |_, _| Ok(()), &f.svc, "codex",
                ("gpt-6.3-astra", None), &rev, Some(&a), Some(&Starts(dir.clone())), |_, _| true,
            ).unwrap()
        };
        assert_eq!(attempt(), if lost { "launch_uncertain" } else { crate::estop::BLOCKED });
        assert!(has_claim(&b, "backlog", &id));
        assert_eq!(f.count("SELECT count(*) FROM backlog_events WHERE event_kind='auto_refill_failed'"), 0);
        assert_eq!(f.count("SELECT count(*) FROM refill_launching"), i64::from(lost));
        poll(&a).unwrap();
        if lost {
            assert_eq!(f.count("SELECT count(*) FROM backlog_events WHERE event_kind='auto_refill_uncertain'"), 1);
            f.db.execute("UPDATE refill_claims SET heartbeat_ms=1", []).unwrap();
            crate::backlog::reconcile_refills(&ThreadStore::open(&dir).unwrap()).unwrap();
            assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE status='blocked'"), 1);
            assert_eq!(attempt(), "conflict");
        } else {
            assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE status='todo'"), 1);
            crate::estop::clear(&dir).unwrap();
            assert_eq!(attempt(), "launched");
            assert_eq!(attempt(), "conflict");
        }
    }
}

#[test]
fn slot_refill_peer_final_estop_guard_never_waits_for_the_session_store() {
    struct Contended<'a>(&'a Path, bool);
    impl peer::PeerLaunch for Contended<'_> {
        fn start(&self, _: &WorkloadBalancer, svc: &SessionService, body: Value,
            gate: peer::Gate<'_>) -> Result<(), u16> {
            use std::{sync::mpsc, time::Duration};
            crate::backlog::begin_refill_launch(self.0, body["id"].as_str().unwrap()).unwrap();
            gate(peer::Phase::Reserve).unwrap();
            let store = svc.thread_store();
            let (locked, ready) = mpsc::channel();
            let (release, wait) = mpsc::channel();
            let writer = std::thread::spawn(move || {
                let _guard = store.lock().unwrap();
                locked.send(()).unwrap();
                // A bounded wait makes a regression fail instead of deadlocking the test.
                wait.recv_timeout(Duration::from_secs(3)).is_ok()
            });
            ready.recv().unwrap();
            if self.1 {
                crate::estop::engage(self.0, None, chrono::Utc::now()).unwrap();
            }
            let result = gate(peer::Phase::BeforeWrite);
            let _ = release.send(());
            assert!(writer.join().unwrap(), "the final check waited for the store");
            result.map_err(|_| 503u16)
        }
    }

    let mut f = managed("auto");
    f.queue("[portable read-only] Review docs", "todo");
    assert_eq!(f.run(99.)["launched"], 0);
    let dir = f.git.base.join("daemon");
    let (a, _b) = crate::failover_leases::tests::pair();
    for stop in [true, false] {
        let (id, rev): (String, String) = f.db.query_row(
            "SELECT id,updated_at FROM backlog_items", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let outcome = crate::backlog::Ledger::open(&dir).unwrap().refill_planned(
            &mut RefillChecks::default(), &id, |_, _| Ok(()), &f.svc, "codex",
            ("gpt-6.3-astra", None), &rev, Some(&a), Some(&Contended(&dir, stop)), |_, _| true,
        ).unwrap();
        if stop {
            assert_eq!(outcome, crate::estop::BLOCKED);
            assert_eq!(f.count("SELECT count(*) FROM refill_launching"), 0);
            crate::estop::clear(&dir).unwrap();
        } else {
            assert_eq!(outcome, "launched");
        }
    }
}

#[test]
fn slot_refill_subprocess_guards_hold_estop_before_and_after_the_commit() {
    use crate::failover_leases::tests::{after_vote, has_claim, pair};
    use crate::runner::AgentRunner;
    use crate::subprocess_runner::{SubprocessAgentRunner, SubprocessRunnerConfig, tests::helper_plan};

    // Keep the real service, runner, guards and database. Substitute only the provider command.
    struct Local {
        before: Option<std::path::PathBuf>,
        runner: SubprocessAgentRunner,
    }
    impl AgentRunner for Local {
        fn active_delegate_count(&self) -> Option<usize> { self.runner.active_delegate_count() }
        fn cancel(&self, id: &str) -> Result<CancelOutcome, RunnerError> { self.runner.cancel(id) }
        fn start(&self, _: &RunRequest, _: &CommandPlan, _: Arc<dyn CompletionSink>) -> Result<RunHandle, RunnerError> {
            unreachable!()
        }
        fn start_committed(&self, request: &RunRequest, _: &CommandPlan, sink: Arc<dyn CompletionSink>,
            permit: RunnerPermit, commit: LaunchCommit<'_>) -> Result<RunHandle, RunnerError> {
            if let Some(dir) = &self.before {
                crate::estop::engage(dir, None, chrono::Utc::now()).unwrap();
            }
            let plan = helper_plan("success", &request.prompt);
            self.runner.start_committed(request, &plan, sink, permit, commit)
        }
    }
    for before in [true, false] {
        let mut f = managed("auto");
        let dir = f.git.base.join("daemon");
        f.queue("[read-only] Review docs", "todo");
        assert_eq!(f.run(99.)["launched"], 0);
        let (a, b) = pair();
        if !before {
            let root = dir.clone();
            after_vote(&a, move || {
                crate::estop::engage(&root, None, chrono::Utc::now()).unwrap();
                true
            });
        }
        let local = Arc::new(Local {
            before: before.then(|| dir.clone()),
            runner: SubprocessAgentRunner::with_config(
                SubprocessRunnerConfig::default().allow_program(helper_plan("success", "").program)),
        });
        let mut svc = SessionService::new(ThreadStore::open(&dir).unwrap(), local.clone());
        svc.managed_policy_path = f.svc.managed_policy_path.clone();
        let original = std::mem::replace(&mut f.svc, svc);
        let mut checks = RefillChecks::default();
        checks.repos = f.runtime.repos.clone();
        assert_eq!(refill(&f, &mut checks, Some(&a), || {}), crate::estop::BLOCKED);
        assert_eq!(local.runner.retained_count(), 0);
        assert_eq!(local.active_delegate_count(), Some(0));
        let id: String = f.db.query_row("SELECT id FROM backlog_items", [], |r| r.get(0)).unwrap();
        assert_eq!(has_claim(&b, "backlog", &id), !before);
        assert_eq!(f.count("SELECT count(*) FROM refill_claims"), 0);
        assert_eq!(f.count("SELECT count(*) FROM backlog_events WHERE event_kind IN ('auto_refill_failed','auto_refill_uncertain')"), 0);
        assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE status='todo'"), 1);
        crate::estop::clear(&dir).unwrap();
        f.svc = original;
        assert_eq!(refill(&f, &mut checks, Some(&a), || {}), "launched");
        assert_eq!(f.runner.recorded_runs().len(), 1);
    }
}
