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
