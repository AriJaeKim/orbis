use super::*;
use crate::provider_outage_budget::{
    DELEGATE_OUTAGE_MAX_WAIT_MS, OUTAGE_BACKOFF_MS, OUTAGE_WINDOW_MS, PROBE_LEASE_MS,
};
use crate::storage::tests::temp_root;

const NOW: i64 = 1_792_411_200_000;
const ROUTE: &str = "claude|sonnet";

fn outage<'a>(scope_id: &'a str, thread: &'a str) -> Outage<'a> {
    Outage {
        scope_id, owner: Owner::Thread(thread), route: ROUTE, retry_after_ms: None,
        max_wait_ms: OUTAGE_WINDOW_MS,
    }
}

#[test]
fn a_restart_keeps_the_budget_and_the_breaker() {
    let dir = temp_root("outages-restart");
    let (first, _) = ProviderOutages::open(&dir, NOW);
    let next = first.failed(outage("s", "t"), NOW).unwrap();
    first.save_held("t", "provider_outage", "{}", next);
    first.failed(outage("other", "u"), NOW).unwrap();
    drop(first);

    let (second, _) = ProviderOutages::open(&dir, NOW + 1);
    assert_eq!(
        second.view(Owner::Thread("t"), NOW + 1),
        Some(View {
            state: "waiting", attempts_used: Some(1), max_attempts: 7,
            next_attempt_at_ms: Some(next), parked: Some(false),
        })
    );
    // Nothing resumes a turn without a held prompt, so its budget is given up.
    assert_eq!(second.view(Owner::Thread("u"), NOW + 1).unwrap().parked, Some(true));
    assert_eq!(second.admit(ROUTE, "s", NOW + 1), Admission::Wait(next));
    let open_until = NOW + OUTAGE_BACKOFF_MS[1];
    assert_eq!(second.admit(ROUTE, "s", next), Admission::Wait(open_until));
    assert!(!second.degraded());
}

#[test]
fn an_open_breaker_admits_one_probe_and_success_clears_everything() {
    let dir = temp_root("outages-probe");
    let (outages, _) = ProviderOutages::open(&dir, NOW);
    outages.failed(outage("a", "ta"), NOW).unwrap();
    outages.failed(outage("b", "tb"), NOW).unwrap();
    let due = NOW + 2 * OUTAGE_BACKOFF_MS[1];
    assert_eq!(outages.admit(ROUTE, "a", due), Admission::Allow);
    assert_eq!(outages.admit(ROUTE, "b", due), Admission::Wait(due + PROBE_LEASE_MS));
    outages.release_probe(ROUTE);
    assert_eq!(outages.admit(ROUTE, "b", due), Admission::Allow);
    outages.succeeded(Some(ROUTE), Some(Owner::Thread("tb")));
    assert_eq!(outages.view(Owner::Thread("tb"), due), None);
    assert_eq!(outages.admit(ROUTE, "a", due), Admission::Allow);
    // Another route never waited.
    outages.failed(Outage { route: "codex|x", ..outage("c", "tc") }, NOW).unwrap();
    assert_eq!(outages.admit("codex|x", "c", due), Admission::Allow);
}

#[test]
fn an_unknown_or_expired_budget_is_never_replayed() {
    let dir = temp_root("outages-parked");
    let (outages, _) = ProviderOutages::open(&dir, NOW);
    assert_eq!(outages.admit(ROUTE, "missing", NOW), Admission::Parked);
    let delegate = Outage {
        owner: Owner::Delegate("d"), max_wait_ms: DELEGATE_OUTAGE_MAX_WAIT_MS, ..outage("d", "")
    };
    outages.failed(delegate, NOW).unwrap();
    let late = NOW + DELEGATE_OUTAGE_MAX_WAIT_MS + 1;
    assert_eq!(outages.admit(ROUTE, "d", late), Admission::Parked);
    assert_eq!(outages.failed(delegate, late), None);
    let view = outages.view(Owner::Delegate("d"), late).unwrap();
    assert_eq!((view.state, view.attempts_used, view.parked), ("parked", Some(1), Some(true)));
    assert_eq!(outages.view(Owner::Thread("d"), late), None);
}

#[test]
fn a_breaker_wait_past_the_deadline_parks_the_budget() {
    let dir = temp_root("outages-deadline");
    let (outages, _) = ProviderOutages::open(&dir, NOW);
    let delegate = |id: &'static str| Outage {
        owner: Owner::Delegate(id), max_wait_ms: DELEGATE_OUTAGE_MAX_WAIT_MS, ..outage(id, "")
    };
    outages.failed(outage("chat", "t"), NOW).unwrap();
    outages.failed(delegate("d"), NOW).unwrap();
    // The other owner's probe would hold the route until after the delegate's deadline.
    let due = NOW + DELEGATE_OUTAGE_MAX_WAIT_MS - PROBE_LEASE_MS + 1;
    assert_eq!(outages.admit(ROUTE, "chat", due), Admission::Allow);
    assert_eq!(outages.admit(ROUTE, "d", due), Admission::Parked);
    assert_eq!(outages.view(Owner::Delegate("d"), due).unwrap().state, "parked");
    // One that ends exactly at the deadline still waits.
    outages.release_probe(ROUTE);
    outages.failed(delegate("e"), NOW).unwrap();
    assert_eq!(outages.admit(ROUTE, "chat", due - 1), Admission::Allow);
    assert_eq!(outages.admit(ROUTE, "e", due - 1), Admission::Wait(due - 1 + PROBE_LEASE_MS));
}

#[test]
fn a_broken_store_degrades_to_memory_and_reports_unknown() {
    let dir = temp_root("outages-broken");
    std::fs::create_dir(dir.join("provider-outages.sqlite3")).unwrap();
    let (outages, held) = ProviderOutages::open(&dir, NOW);
    assert!(held.is_empty() && outages.degraded());
    let unknown = outages.view(Owner::Thread("t"), NOW).unwrap();
    assert_eq!((unknown.state, unknown.attempts_used, unknown.parked), ("unknown", None, None));
    assert!(outages.failed(outage("s", "t"), NOW).is_some());
    assert_eq!(outages.view(Owner::Thread("t"), NOW).unwrap().attempts_used, Some(1));
    assert!(outages.failed(outage("s", "t"), NOW).is_some());
    assert_eq!(outages.view(Owner::Thread("t"), NOW).unwrap().attempts_used, Some(2));
    outages.save_held("t", "provider_outage", "{}", NOW);
    assert_eq!(outages.claim_held("t"), Claim::Taken);
}

#[test]
fn only_one_daemon_claims_a_saved_prompt() {
    let dir = temp_root("outages-claim");
    let (first, _) = ProviderOutages::open(&dir, NOW);
    first.save_held("t", "provider_outage", "{}", NOW);
    let (second, held) = ProviderOutages::open(&dir, NOW);
    assert_eq!(held.len(), 1);
    assert_eq!(first.claim_held("t"), Claim::Taken);
    assert_eq!(second.claim_held("t"), Claim::Gone);
}

#[test]
fn clearing_an_owner_waits_for_a_budget_that_is_being_saved() {
    let (outages, _) = ProviderOutages::open(&temp_root("outages-clear-race"), NOW);
    assert!(outages.failed(outage("s", "t"), NOW).is_some());
    let row = lock(&outages.memory).budgets.remove("s").unwrap();
    std::thread::scope(|scope| {
        let saving = lock(&outages.updates);
        let clearing = scope.spawn(|| outages.clear_owner(Owner::Thread("t")));
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!clearing.is_finished());
        lock(&outages.memory).budgets.insert("s".into(), row);
        drop(saving);
    });
    assert_eq!(outages.view(Owner::Thread("t"), NOW), None);
}

#[test]
fn an_undecodable_budget_row_is_isolated_without_breaking_other_budgets() {
    let dir = temp_root("outages-corrupt-row");
    let (first, _) = ProviderOutages::open(&dir, NOW);
    let next = first.failed(outage("good", "tg"), NOW).unwrap();
    first.save_held("tg", "provider_outage", "{}", next);
    drop(first);

    // Insert a row whose attempts_used passes SQLite STRICT INTEGER + >=0 checks
    // but overflows u32 when decoded into Budget.
    let db = rusqlite::Connection::open(dir.join("provider-outages.sqlite3")).unwrap();
    db.execute(
        "INSERT INTO outage_budgets (scope_id, owner_kind, owner_id, route,
         first_failure_at_ms, attempts_used, next_attempt_at_ms, parked,
         deadline_at_ms, updated_at_ms, version)
         VALUES ('corrupt', 'thread', 'tc', 'claude|sonnet', ?1, 5000000000, NULL, 0, ?2, ?1, 1)",
        rusqlite::params![NOW, NOW + OUTAGE_WINDOW_MS],
    )
    .unwrap();
    drop(db);

    let (second, held) = ProviderOutages::open(&dir, NOW + 1);
    assert!(second.degraded());
    assert_eq!(held.len(), 1);
    assert_eq!(
        second.view(Owner::Thread("tg"), NOW + 1),
        Some(View {
            state: "waiting",
            attempts_used: Some(1),
            max_attempts: 7,
            next_attempt_at_ms: Some(next),
            parked: Some(false),
        })
    );
    assert_eq!(second.admit(ROUTE, "good", NOW + 1), Admission::Wait(next));
    let unknown = second.view(Owner::Thread("missing"), NOW + 1).unwrap();
    assert_eq!((unknown.state, unknown.attempts_used, unknown.parked), ("unknown", None, None));
}

#[test]
fn a_corrupt_budget_scope_fails_closed_without_granting_retries() {
    let dir = temp_root("outages-corrupt-fail-closed");
    let (first, _) = ProviderOutages::open(&dir, NOW);
    let next_good = first.failed(outage("good", "tg"), NOW).unwrap();
    first.save_held("tg", "provider_outage", "{}", next_good);
    drop(first);

    // Corrupt row present at startup.
    let db = rusqlite::Connection::open(dir.join("provider-outages.sqlite3")).unwrap();
    db.execute(
        "INSERT INTO outage_budgets (scope_id, owner_kind, owner_id, route,
         first_failure_at_ms, attempts_used, next_attempt_at_ms, parked,
         deadline_at_ms, updated_at_ms, version)
         VALUES ('corrupt', 'thread', 'tc', 'claude|sonnet', ?1, 5000000000, NULL, 0, ?2, ?1, 1)",
        rusqlite::params![NOW, NOW + OUTAGE_WINDOW_MS],
    )
    .unwrap();
    drop(db);

    let (second, _) = ProviderOutages::open(&dir, NOW + 1);
    assert!(second.degraded());
    assert_eq!(second.failed(outage("corrupt", "tc"), NOW + 2), None);
    assert_eq!(second.admit(ROUTE, "corrupt", NOW + 2), Admission::Parked);
    let view = second.view(Owner::Thread("tc"), NOW + 2).unwrap();
    assert_eq!((view.state, view.attempts_used, view.parked), ("unknown", None, None));

    // Row corrupted after open() must also fail closed without invoking next(None).
    let db = rusqlite::Connection::open(dir.join("provider-outages.sqlite3")).unwrap();
    db.execute(
        "INSERT INTO outage_budgets (scope_id, owner_kind, owner_id, route,
         first_failure_at_ms, attempts_used, next_attempt_at_ms, parked,
         deadline_at_ms, updated_at_ms, version)
         VALUES ('post-corrupt', 'thread', 'tp', 'claude|sonnet', ?1, 5000000000, NULL, 0, ?2, ?1, 1)",
        rusqlite::params![NOW, NOW + OUTAGE_WINDOW_MS],
    )
    .unwrap();
    drop(db);

    assert_eq!(second.failed(outage("post-corrupt", "tp"), NOW + 3), None);
    assert_eq!(second.admit(ROUTE, "post-corrupt", NOW + 3), Admission::Parked);
    let post_view = second.view(Owner::Thread("tp"), NOW + 3).unwrap();
    assert_eq!((post_view.state, post_view.attempts_used, post_view.parked), ("unknown", None, None));
}
