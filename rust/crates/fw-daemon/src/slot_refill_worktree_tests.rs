use super::*;
use crate::{
    runner::{SessionService, StubAgentRunner, StubBehavior},
    threads::ThreadStore,
    worktrees::{
        WorktreeService,
        tests::{TempGitFixture, run_test_git},
    },
};
use std::sync::Arc;

struct Fixture {
    git: TempGitFixture,
    runtime: SlotRefillRuntime,
    db: Connection,
    svc: SessionService,
    runner: Arc<StubAgentRunner>,
}

impl Fixture {
    fn new() -> Self {
        let git = TempGitFixture::new("slot-refill-git");
        run_test_git(
            &git.repo,
            &[
                "remote",
                "add",
                "origin",
                "git@github.com:Sample/Project.git",
            ],
        );
        let dir = git.base.join("daemon");
        crate::backlog::Ledger::open(&dir).unwrap();
        set(&dir, true);
        let mut runtime = SlotRefillRuntime::new(crate::auto_policy::AutoPolicyStore::new(&dir));
        runtime.queue.root = Some(git.base.clone());
        runtime.worktrees = Some(Arc::new(
            WorktreeService::new(&git.worktree_root, &git.repo).unwrap(),
        ));
        let runner = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
        let db = Connection::open(dir.join("backlog.sqlite3")).unwrap();
        Self {
            git,
            runtime,
            db,
            svc,
            runner,
        }
    }

    fn queue(&self, title: &str, status: &str) {
        let doc = json!({"schema_version":1,"items":[
            {"id":"BL-0001","status":status,"repo":"Sample/Project","title":title,
             "worktree":null,"branch":null,"notes":"Improve documentation","priority":"P1"},
            {"id":"BL-0002","status":"blocked","repo":"Sample/Project","title":"Held"},
            {"id":"BL-0003","status":"done","repo":"Sample/Project","title":"History"}
        ]});
        fs::write(self.git.base.join("backlog-queue.json"), doc.to_string()).unwrap();
    }

    fn run(&mut self, ram: f64) -> Value {
        super::super::tick(
            &mut self.runtime,
            &normal().into(),
            Some(epoch_now()),
            || Some(0),
            Some(&self.svc),
            || Some(ram),
        )
        .unwrap();
        summary(&self.git.base.join("daemon"))
    }

    fn count(&self, sql: &str) -> i64 {
        self.db.query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

#[test]
fn slot_refill_syncs_then_provisions_from_origin_dev_after_admission() {
    let mut f = Fixture::new();
    run_test_git(
        &f.git.repo,
        &["update-ref", "refs/remotes/origin/dev", "HEAD"],
    );
    run_test_git(
        &f.git.repo,
        &["commit", "--allow-empty", "-m", "local only"],
    );
    f.queue("Update documentation", "todo");
    assert_eq!(f.run(40.)["launched"], 0, "update requires approval");
    assert_eq!(f.count("SELECT count(*) FROM refill_claims"), 0);
    f.queue("Improve documentation", "todo");
    assert_eq!(f.run(99.)["launched"], 0);
    assert_eq!(f.count("SELECT count(*) FROM backlog_items"), 1);
    let path = f.git.worktree_root.join("refill-BL-0001");
    assert!(!path.exists());
    assert_eq!(f.run(40.)["dispatch_status"], "launched");
    assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE status='in_progress' AND branch='refill/BL-0001'"),1);
    let recorded: String =
        f.db.query_row("SELECT worktree FROM backlog_items", [], |r| r.get(0))
            .unwrap();
    assert_eq!(Path::new(&recorded), path);
    assert_eq!(
        run_test_git(&path, &["rev-parse", "HEAD"]),
        run_test_git(&f.git.repo, &["rev-parse", "origin/dev"])
    );
    assert!(run_test_git(&path, &["status", "--porcelain"]).is_empty());
    let runs = f.runner.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        f.svc
            .get_delegate(&runs[0].run_id)
            .unwrap()
            .worktree
            .as_deref(),
        Some(recorded.as_str())
    );
    f.queue("Changed during dispatch", "todo");
    f.run(40.);
    assert_eq!(f.runner.recorded_runs().len(), 1);
    assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE status='in_progress' AND title='Improve documentation'"),1);
}

#[test]
fn slot_refill_failed_launch_rolls_back_branch_checkout_and_claim_and_backs_off() {
    let mut f = Fixture::new();
    let mut ledger = crate::backlog::Ledger::open(&f.git.base.join("daemon")).unwrap();
    ledger
        .upsert(&crate::backlog::Entry {
            repo: f.git.repo.to_str().unwrap().into(),
            title: "Improve documentation".into(),
            branch: Some("prior".into()),
            worktree: Some("  ".into()),
            ..Default::default()
        })
        .unwrap();
    run_test_git(&f.git.repo, &["branch", "prior"]);
    f.runner.set_behavior(StubBehavior::FailStart {
        message: "offline".into(),
    });
    assert_eq!(f.run(40.)["dispatch_status"], "launch_failed");
    assert_eq!(f.count("SELECT count(*) FROM refill_claims"), 0);
    assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE status='todo' AND branch='prior' AND worktree='  '"),1);
    assert!(!f.git.worktree_root.join("refill-BL-0001").exists());
    assert_eq!(
        run_test_git(&f.git.repo, &["branch", "--list", "prior"]).trim(),
        "prior"
    );
    assert!(run_test_git(&f.git.repo, &["branch", "--list", "refill/*"]).is_empty());
    assert!(
        !run_test_git(&f.git.repo, &["worktree", "list", "--porcelain"]).contains("refill-BL-0001")
    );
    f.run(40.);
    assert_eq!(
        f.count("SELECT count(*) FROM backlog_events WHERE event_kind='auto_refill_failed'"),
        1
    );
}

#[test]
fn slot_refill_does_not_adopt_or_remove_colliding_worktree_and_stops_retrying() {
    let mut f = Fixture::new();
    let path = f.git.worktree_root.join("refill-BL-0001");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("keep"), "original").unwrap();
    f.queue("Docs", "todo");
    assert_eq!(f.run(40.)["dispatch_status"], "provision_failed");
    f.run(40.);
    assert!(f.runner.recorded_runs().is_empty());
    assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE status='todo' AND worktree IS NULL AND branch IS NULL"),1);
    assert_eq!(
        f.count("SELECT count(*) FROM backlog_events WHERE event_kind='auto_refill_failed'"),
        1
    );
    assert_eq!(fs::read_to_string(path.join("keep")).unwrap(), "original");
}

#[test]
fn slot_refill_sync_is_idempotent_and_preserves_unrelated_ids_and_local_holds() {
    let mut f = Fixture::new();
    let mut ledger = crate::backlog::Ledger::open(&f.git.base.join("daemon")).unwrap();
    ledger
        .upsert(&crate::backlog::Entry {
            repo: "unknown".into(),
            title: "Local".into(),
            ..Default::default()
        })
        .unwrap();
    f.queue("Imported", "todo");
    f.run(99.);
    f.runtime.queue = Default::default();
    f.runtime.queue.root = Some(f.git.base.clone());
    f.run(99.);
    assert_eq!(
        f.count("SELECT count(*) FROM backlog_events WHERE event_kind='queue_added'"),
        1
    );
    assert_eq!(
        f.count("SELECT count(*) FROM backlog_items WHERE id='BL-0001' AND title='Local'"),
        1
    );
    f.queue("Paused", "in_progress");
    f.run(40.);
    assert_eq!(
        f.count("SELECT count(*) FROM backlog_items WHERE status='blocked'"),
        1
    );
    assert!(f.runner.recorded_runs().is_empty());
    f.queue("Updated", "todo");
    f.run(99.);
    assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE id='BL-0002' AND title='Updated' AND status='todo'"),1);
    f.db.execute(
        "UPDATE backlog_items SET status='blocked' WHERE id='BL-0002'",
        [],
    )
    .unwrap();
    f.queue("Still held", "todo");
    f.run(40.);
    assert_eq!(
        f.count("SELECT count(*) FROM backlog_items WHERE status='blocked'"),
        1
    );
    assert!(f.runner.recorded_runs().is_empty());
}

#[test]
fn slot_refill_refuses_documents_and_unknown_repositories() {
    let mut f = Fixture::new();
    let root = f.git.base.join("Documents").join("wt");
    fs::create_dir_all(&root).unwrap();
    let service = WorktreeService::new(&root, &f.git.repo).unwrap();
    assert!(
        crate::worktrees::RefillRepos::new(Arc::new(service))
            .plan("sample/project", "BL-0001", None, None, false)
            .is_none()
    );
    let mut ledger = crate::backlog::Ledger::open(&f.git.base.join("daemon")).unwrap();
    ledger
        .upsert(&crate::backlog::Entry {
            repo: "unknown/project".into(),
            title: "Improve docs".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(f.run(40.)["launched"], 0);
    assert_eq!(
        f.count("SELECT count(*) FROM backlog_events WHERE event_kind='auto_refill_claimed'"),
        0
    );
    assert!(fs::read_dir(&f.git.worktree_root).unwrap().next().is_none());
}

#[test]
fn slot_refill_queue_invalid_snapshot_preserves_import_and_blocks_stale_dispatch() {
    let mut f = Fixture::new();
    f.queue("Improve docs", "todo");
    f.run(99.);
    let path = f.git.base.join("backlog-queue.json");
    fs::write(
        &path,
        r#"{"schema_version":1,"items":[{"id":"BL-0001","status":"todo"}]}"#,
    )
    .unwrap();
    assert!(
        super::super::tick(
            &mut f.runtime,
            &normal().into(),
            Some(epoch_now()),
            || Some(0),
            Some(&f.svc),
            || Some(40.)
        )
        .is_err()
    );
    assert_eq!(
        f.count("SELECT count(*) FROM backlog_items WHERE status='todo' AND title='Improve docs'"),
        1
    );
    fs::write(&path, r#"{"schema_version":1,"items":[]}"#).unwrap();
    f.run(40.);
    assert_eq!(
        f.count("SELECT count(*) FROM backlog_items WHERE status='blocked'"),
        1
    );
    assert!(f.runner.recorded_runs().is_empty());
}

#[test]
fn slot_refill_queue_rejects_unrelated_repo_even_with_same_origin() {
    let mut f = Fixture::new();
    let other = TempGitFixture::new("unrelated-refill");
    run_test_git(
        &other.repo,
        &[
            "remote",
            "add",
            "origin",
            "git@github.com:Sample/Project.git",
        ],
    );
    let path = f.git.base.join("backlog-queue.json");
    for (repo, count) in [(&other.repo, 0), (&f.git.repo.clone(), 1)] {
        fs::write(
            &path,
            json!({"schema_version":1,"items":[{"id":"BL-0001","status":"todo",
            "repo":"Sample/Project","title":"Improve documentation","worktree_path":repo}]})
            .to_string(),
        )
        .unwrap();
        f.run(99.);
        assert_eq!(f.count("SELECT count(*) FROM queue_links"), count);
    }
}

#[test]
fn slot_refill_existing_checkout_requires_requested_branch_and_commit() {
    let mut f = Fixture::new();
    let tip = run_test_git(&f.git.repo, &["rev-parse", "HEAD"]);
    let path = f.git.base.join("backlog-queue.json");
    fs::write(
        &path,
        json!({"schema_version":1,"items":[{"id":"BL-0001","status":"todo",
            "repo":"Sample/Project","title":"Improve documentation","worktree_path":f.git.repo,
            "branch":"review/topic","head_sha":tip.trim()}]})
        .to_string(),
    )
    .unwrap();
    assert_eq!(f.run(40.)["launched"], 0);
    assert_eq!(f.count("SELECT count(*) FROM queue_links"), 1);
    run_test_git(&f.git.repo, &["checkout", "-b", "review/topic"]);
    run_test_git(&f.git.repo, &["commit", "--allow-empty", "-m", "moved"]);
    assert_eq!(f.run(40.)["launched"], 0);
    assert_eq!(f.count("SELECT count(*) FROM refill_claims"), 0);
    run_test_git(&f.git.repo, &["checkout", "--detach", tip.trim()]);
    assert_eq!(f.run(40.)["launched"], 0);
    run_test_git(&f.git.repo, &["checkout", "-B", "review/topic", tip.trim()]);
    assert_eq!(f.run(40.)["launched"], 1);
}

#[test]
fn slot_refill_existing_checkout_rechecks_origin_after_startup() {
    let f = Fixture::new();
    let repos = crate::worktrees::RefillRepos::new(f.runtime.worktrees.clone().unwrap());
    let owns = || repos.owns("sample/project", &f.git.repo);
    assert!(owns());
    run_test_git(
        &f.git.repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/other/project",
        ],
    );
    assert!(!owns());
    run_test_git(&f.git.repo, &["remote", "remove", "origin"]);
    assert!(!owns());
}

#[test]
fn slot_refill_queue_uses_existing_pr_branch_and_tip() {
    let mut f = Fixture::new();
    run_test_git(&f.git.repo, &["branch", "review/topic"]);
    let tip = run_test_git(&f.git.repo, &["rev-parse", "HEAD"]);
    run_test_git(&f.git.repo, &["commit", "--allow-empty", "-m", "unrelated"]);
    fs::write(
        f.git.base.join("backlog-queue.json"),
        json!({"schema_version":1,"items":[{
        "id":"BL-0001","status":"todo","repo":"Sample/Project","title":"Improve documentation",
        "branch":"review/topic","pr_number":17,"head_sha":tip.trim()}]})
        .to_string(),
    )
    .unwrap();
    assert_eq!(f.run(40.)["launched"], 1);
    let wt = f.git.worktree_root.join("refill-BL-0001");
    assert_eq!(
        run_test_git(&wt, &["branch", "--show-current"]).trim(),
        "review/topic"
    );
    assert_eq!(run_test_git(&wt, &["rev-parse", "HEAD"]), tip);
    assert_eq!(
        f.count("SELECT count(*) FROM backlog_items WHERE branch='review/topic'"),
        1
    );
}

#[test]
fn slot_refill_imported_pr_rejects_unidentified_existing_checkout() {
    let mut f = Fixture::new();
    fs::write(
        f.git.base.join("backlog-queue.json"),
        json!({"schema_version":1,"items":[{"id":"BL-0001","status":"todo",
            "repo":"Sample/Project","title":"Improve documentation","worktree_path":f.git.repo,
            "pr_number":17}]})
        .to_string(),
    )
    .unwrap();
    assert_eq!(f.run(40.)["launched"], 0);
    assert_eq!(f.count("SELECT count(*) FROM queue_links"), 1);
    assert_eq!(f.count("SELECT count(*) FROM refill_claims"), 0);
    assert!(f.runner.recorded_runs().is_empty());
}

#[test]
fn slot_refill_local_path_rechecks_origin_before_creation() {
    let f = Fixture::new();
    let repos = crate::worktrees::RefillRepos::new(f.runtime.worktrees.clone().unwrap());
    let key = f.git.repo.to_str().unwrap().to_ascii_lowercase();
    let plan = repos.plan(&key, "BL-0001", None, None, false).unwrap();
    run_test_git(
        &f.git.repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/other/project",
        ],
    );
    assert!(matches!(
        plan.create(),
        Err(crate::worktrees::WorktreeError::Conflict(reason)) if reason == "repository changed"
    ));
    assert!(!Path::new(&plan.path).exists());
}

#[test]
fn slot_refill_missing_pr_branch_cannot_be_verified_by_supplied_sha() {
    let f = Fixture::new();
    let repos = crate::worktrees::RefillRepos::new(f.runtime.worktrees.clone().unwrap());
    let tip = run_test_git(&f.git.repo, &["rev-parse", "HEAD"]);
    let plan = repos
        .plan(
            "sample/project",
            "BL-0001",
            Some("review/topic"),
            Some(tip.trim()),
            true,
        )
        .unwrap();
    assert!(matches!(
        plan.create(),
        Err(crate::worktrees::WorktreeError::Conflict(reason)) if reason == "missing requested branch"
    ));
    assert!(!Path::new(&plan.path).exists());
    run_test_git(
        &f.git.repo,
        &["update-ref", "refs/remotes/origin/review/topic", tip.trim()],
    );
    assert_eq!(plan.create().unwrap().head_sha, tip.trim());
}

#[test]
fn slot_refill_partial_sync_invalidates_previous_snapshot() {
    let mut f = Fixture::new();
    f.queue("Improve documentation", "todo");
    f.run(99.);
    f.db.execute("UPDATE backlog_items SET status='in_progress'", [])
        .unwrap();
    let path = f.git.base.join("backlog-queue.json");
    fs::write(
        &path,
        json!({"schema_version":1,"items":[{"id":"BL-0004","status":"todo",
        "repo":"Sample/Project","title":"Temporary task"}]})
        .to_string(),
    )
    .unwrap();
    f.run(99.);
    assert_eq!(
        f.count(
            "SELECT count(*) FROM backlog_items WHERE title='Temporary task' AND status='todo'"
        ),
        1
    );
    f.queue("Improve documentation", "todo");
    f.run(99.);
    assert_eq!(
        f.count(
            "SELECT count(*) FROM backlog_items WHERE title='Temporary task' AND status='blocked'"
        ),
        1
    );
}

#[test]
fn slot_refill_resumes_after_mismatched_imported_checkouts() {
    let mut f = Fixture::new();
    let mut items: Vec<_> = (1..=8)
        .map(|i| {
            json!({
                "id":format!("BL-{i:04}"),"status":"todo","repo":"Sample/Project",
                "title":"Improve documentation","worktree_path":f.git.repo,
                "branch":format!("wrong/{i}"),"priority":"P1"
            })
        })
        .collect();
    items.push(
        json!({"id":"BL-0009","status":"todo","repo":"Sample/Project",
        "title":"Improve documentation","worktree_path":f.git.repo,"priority":"P2"}),
    );
    fs::write(
        f.git.base.join("backlog-queue.json"),
        json!({"schema_version":1,"items":items}).to_string(),
    )
    .unwrap();
    assert_eq!(f.run(40.)["launched"], 0);
    assert_eq!(f.count("SELECT count(*) FROM queue_links"), 9);
    assert_eq!(f.run(40.)["launched"], 1);
    assert_eq!(
        f.count("SELECT count(*) FROM backlog_items WHERE status='in_progress' AND priority='P2'"),
        1
    );
}

#[test]
fn slot_refill_peer_launch_never_provisions_a_local_checkout() {
    struct Peer;
    impl peer::PeerLaunch for Peer {
        fn start(&self, _: &crate::workload_balancer::WorkloadBalancer, _: &SessionService, body: Value,
            reserve: peer::Gate<'_>) -> Result<(), u16> {
            assert_eq!(body["permission_mode"], "read_only");
            assert!(body.get("worktree").is_none());
            reserve(peer::Phase::Reserve).and_then(|()| reserve(peer::Phase::BeforeWrite)).map_err(|_| 503u16)
        }
    }
    let mut f = Fixture::new();
    run_test_git(&f.git.repo, &["update-ref", "refs/remotes/origin/dev", "HEAD"]);
    f.queue("[portable read-only] Review documentation", "todo");
    assert_eq!(f.run(99.)["launched"], 0);
    let (id, rev): (String, String) = f.db.query_row(
        "SELECT id,updated_at FROM backlog_items", [], |r| Ok((r.get(0)?,r.get(1)?))).unwrap();
    let dir = f.git.base.join("daemon");
    let b = crate::workload_balancer::WorkloadBalancer::new(dir.clone());
    let mut checks = crate::worktrees::RefillChecks::default();
    checks.repos = f.runtime.repos.clone();
    let before = run_test_git(&f.git.repo, &["worktree", "list", "--porcelain"]);
    let outcome = crate::backlog::Ledger::open(&dir).unwrap().refill_planned(
        &mut checks, &id, |_, _| Ok(()), &f.svc, "codex", ("gpt-6.3-astra", None),
        &rev, Some(&b), Some(&Peer), |_, _| true).unwrap();
    assert_eq!(outcome, "launched");
    assert_eq!(f.count("SELECT count(*) FROM backlog_items WHERE status='in_progress' AND worktree IS NULL AND branch IS NULL"), 1);
    assert_eq!(before, run_test_git(&f.git.repo, &["worktree", "list", "--porcelain"]));
    assert!(f.runner.recorded_runs().is_empty());
}

#[path = "slot_refill_write_access_tests.rs"]
mod write_access;
