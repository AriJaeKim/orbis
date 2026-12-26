use super::*;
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
            _: crate::runner::LaunchReservation<'_>) -> Result<(), crate::runner::ServiceError> {
            Err(crate::runner::ServiceError::Unavailable("peer_refill_unavailable"))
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

#[test]
fn slot_refill_peer_outcomes_match_local_ones() {
    use crate::{backlog::PeerEnd, threads::DelegateState as S};
    /// Takes the same durable steps as a real peer launch, without a peer.
    struct Starts(std::path::PathBuf);
    impl peer::PeerLaunch for Starts {
        fn start(&self, _: &WorkloadBalancer, _: &SessionService, body: Value,
            reserve: crate::runner::LaunchReservation<'_>) -> Result<(), crate::runner::ServiceError> {
            reserve()?;
            crate::backlog::begin_refill_launch(&self.0, body["id"].as_str().unwrap()).unwrap();
            Ok(())
        }
    }
    for (end, status, kind) in [
        (PeerEnd::State(S::Completed), "in_review", "auto_refill_completed"),
        (PeerEnd::State(S::NoChange), "in_review", "auto_refill_completed"),
        (PeerEnd::State(S::Blocked), "blocked", "auto_refill_blocked"),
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
        assert!(ledger.peer_progress(&run, Some(end)).unwrap());
        assert_eq!(f.count(&format!("SELECT count(*) FROM backlog_items WHERE status='{status}'")), 1, "{end:?}");
        assert_eq!(f.count(&format!("SELECT count(*) FROM backlog_events WHERE event_kind='{kind}'")), 1, "{end:?}");
    }
}
