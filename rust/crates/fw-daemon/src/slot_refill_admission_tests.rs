use super::*;
use crate::runner::{AgentRunner, SessionService, StubAgentRunner, StubBehavior};
use crate::threads::ThreadStore;
use std::sync::Arc;

fn queued(dir: &Path) -> (crate::backlog::Ledger, Connection, String, String) {
    let mut ledger = crate::backlog::Ledger::open(dir).unwrap();
    let id = ledger
        .upsert(&crate::backlog::Entry {
            repo: "repo".into(),
            title: "Improve documentation".into(),
            worktree: Some(checkout(dir, "repo")),
            branch: Some("docs".into()),
            ..Default::default()
        })
        .unwrap();
    let db = Connection::open(dir.join("backlog.sqlite3")).unwrap();
    let rev = db
        .query_row(
            "SELECT updated_at FROM backlog_items WHERE id=?",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    (ledger, db, id, rev)
}

#[test]
fn slot_refill_counts_other_permits_acquired_after_claim() {
    let root = crate::storage::tests::TempDir::new("refill-permits");
    let dir = root.path().join("daemon");
    let (mut ledger, _db, id, rev) = queued(&dir);
    let runner = Arc::new(crate::subprocess_runner::SubprocessAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
    let before = svc.list_threads().unwrap();
    let mut competing = None;
    let mut samples = vec![];
    let result = ledger
        .refill(
            &mut Default::default(),
            &id,
            |load| {
                samples.push(load);
                if competing.is_none() {
                    competing = Some(runner.reserve_capacity().unwrap());
                    Ok(())
                } else {
                    Err("stream_limit")
                }
            },
            &svc,
            "codex",
            ("gpt-6.3-astra", None),
            &rev,
        )
        .unwrap();
    assert_eq!(samples, [0, 1]);
    assert_eq!(result, "stream_limit");
    assert_eq!(svc.list_threads().unwrap(), before);
    assert_eq!(runner.refill_occupancy(2, false), Some(3));
    drop(competing);
    assert_eq!(runner.active_delegate_count(), Some(0));
}

#[test]
fn slot_refill_preserves_persisted_parent_when_launch_query_fails() {
    let root = crate::storage::tests::TempDir::new("refill-query-failure");
    let dir = root.path().join("daemon");
    let (mut ledger, db, id, rev) = queued(&dir);
    let runner = Arc::new(StubAgentRunner::new());
    runner.set_behavior(StubBehavior::FailStart {
        message: "offline".into(),
    });
    let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner);
    let mut calls = 0;
    let result = ledger.refill(
        &mut Default::default(),
        &id,
        |_| {
            calls += 1;
            if calls == 2 {
                db.execute_batch("DROP TABLE refill_launching").unwrap();
            }
            Ok(())
        },
        &svc,
        "codex",
        ("gpt-6.3-astra", None),
        &rev,
    );
    assert!(result.is_err());
    let run_id: String = db
        .query_row(
            "SELECT run_id FROM refill_claims WHERE item_id=?",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    let run = svc.get_delegate(&run_id).unwrap();
    assert!(run.state.is_terminal());
    assert_eq!(
        svc.get_thread(&run.parent_thread_id).unwrap().title,
        format!("Backlog {id}")
    );
}

#[test]
fn slot_refill_routes_before_git_and_shares_probe_limit_across_refresh() {
    let root = crate::storage::tests::TempDir::new("refill-probes");
    let dir = root.path().join("daemon");
    let (mut ledger, _db, _, _) = queued(&dir);
    for i in 0..12 {
        ledger
            .upsert(&crate::backlog::Entry {
                repo: format!("repo-{i}"),
                title: "Improve documentation".into(),
                worktree: Some(root.path().join("repo").to_string_lossy().into_owned()),
                branch: Some(format!("docs-{i}")),
                ..Default::default()
            })
            .unwrap();
    }
    set(&dir, true);
    let mut t = ToggleStore::new(&dir).load().unwrap();
    let status = normal();
    t.default_schedule_model = Some("unknown-model".into());
    let mut denied = Routes::new(&dir, &t, &status, None);
    let scan = |routes: &mut Routes| {
        local(&dir, &t, &json!({}), &status, Some(0), Some(40.), routes)
            .unwrap()
            .candidates
    };
    assert!(scan(&mut denied).is_empty());
    assert_eq!(denied.checks.remaining_probes(), 8);
    let checks = denied.checks;
    t.default_schedule_model = None;
    let mut allowed = Routes::new(&dir, &t, &status, None);
    allowed.checks = checks;
    let first = local(
        &dir,
        &t,
        &json!({}),
        &status,
        Some(0),
        Some(40.),
        &mut allowed,
    )
    .unwrap();
    // Slow Git processes may exhaust the time budget before the count limit.
    let probes = 8 - allowed.checks.remaining_probes();
    assert!((1..=8).contains(&probes));
    assert!(first.candidates.len() <= probes);
    assert!(allowed.checks.exhausted());
    let next = local(
        &dir,
        &t,
        &json!({}),
        &status,
        Some(0),
        Some(40.),
        &mut allowed,
    )
    .unwrap();
    assert!(next.candidates.is_empty());
}
