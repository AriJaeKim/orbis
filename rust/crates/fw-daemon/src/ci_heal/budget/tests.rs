use super::*;
use crate::storage::tests::temp_root;

const PR: &str = "https://github.com/Acme/Widgets/pull/42";
const PR_LOWER: &str = "https://github.com/acme/widgets/pull/42/";
const SHA_1: &str = "1111111111111111111111111111111111111111";
const SHA_2: &str = "2222222222222222222222222222222222222222";
const SHA_3: &str = "3333333333333333333333333333333333333333";

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-25T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

#[test]
fn rerun_budget_enforces_once_per_job_per_sha_across_restart_and_normalizes_keys() {
    let root = temp_root("ci-heal-rerun-restart");
    let first = BudgetStore::new(Some(&root)).unwrap();
    let sha_upper = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";
    let sha_lower = "abcdef0123456789abcdef0123456789abcdef01";

    let d1 = first.try_consume_rerun(PR, sha_upper, "rust-test", now()).unwrap();
    assert_eq!(
        d1,
        BudgetDecision::Allowed {
            remaining_for_scope: 0,
            cancelled_previous: 0
        }
    );
    let d_other = first.try_consume_rerun(PR_LOWER, sha_lower, "clippy", now()).unwrap();
    assert!(d_other.is_allowed());
    drop(first);

    let reloaded = BudgetStore::new(Some(&root)).unwrap();
    let d2 = reloaded
        .try_consume_rerun(PR_LOWER, sha_lower, "rust-test", now())
        .unwrap();
    assert_eq!(
        d2,
        BudgetDecision::Denied {
            reason: DenialReason::RerunBudgetExhausted
        }
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn consume_never_advances_sha_and_stale_sha_after_advance_is_rejected() {
    let root = temp_root("ci-heal-stale-sha");
    let store = BudgetStore::new(Some(&root)).unwrap();

    assert!(store.try_consume_rerun(PR, SHA_1, "rust-test", now()).unwrap().is_allowed());
    // Consuming with a new SHA before observe_head_sha must be denied as StaleHeadSha.
    assert_eq!(
        store.try_consume_rerun(PR, SHA_2, "rust-test", now()).unwrap(),
        BudgetDecision::Denied {
            reason: DenialReason::StaleHeadSha
        }
    );
    assert_eq!(
        store.try_consume_repair(PR, SHA_2, "rust-test", now()).unwrap(),
        BudgetDecision::Denied {
            reason: DenialReason::StaleHeadSha
        }
    );
    assert_eq!(store.state_for(PR).unwrap().unwrap().head_sha, SHA_1);

    let adv = store.observe_head_sha(PR, SHA_2, now()).unwrap();
    assert!(adv.changed && !adv.stale && adv.cancelled_active == 1);
    assert!(store.try_consume_rerun(PR, SHA_2, "rust-test", now()).unwrap().is_allowed());

    // Late SHA_1 arrival must NOT rewind head_sha, grant another rerun, or cancel SHA_2.
    let late_obs = store.observe_head_sha(PR, SHA_1, now()).unwrap();
    assert!(!late_obs.changed && late_obs.stale && late_obs.new_sha == SHA_2);
    assert_eq!(
        store.try_consume_rerun(PR, SHA_1, "rust-test", now()).unwrap(),
        BudgetDecision::Denied {
            reason: DenialReason::StaleHeadSha
        }
    );
    let state = store.state_for(PR).unwrap().unwrap();
    assert_eq!(state.head_sha, SHA_2);
    assert!(state.active_attempts.contains_key("rust-test"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn concurrent_active_attempts_per_pr_are_tracked_and_completed_independently() {
    let store = BudgetStore::new(None).unwrap();
    assert!(store.try_consume_rerun(PR, SHA_1, "job-a", now()).unwrap().is_allowed());
    assert!(store.try_consume_rerun(PR, SHA_1, "job-b", now()).unwrap().is_allowed());

    let state = store.state_for(PR).unwrap().unwrap();
    assert_eq!(state.active_attempts.len(), 2);
    assert!(store.complete_active(PR, SHA_1, "job-a", AttemptKind::Rerun, now()).unwrap());
    assert!(!store.complete_active(PR, SHA_1, "job-a", AttemptKind::Rerun, now()).unwrap());
    let state = store.state_for(PR).unwrap().unwrap();
    assert_eq!(state.active_attempts.len(), 1);
    assert!(state.active_attempts.contains_key("job-b"));

    // Advancing SHA cancels remaining active job-b.
    let report = store.observe_head_sha(PR, SHA_2, now()).unwrap();
    assert_eq!(report.cancelled_active, 1);
    assert!(!store.complete_active(PR, SHA_1, "job-b", AttemptKind::Rerun, now()).unwrap());
}

#[test]
fn repair_budget_caps_at_two_per_pr_even_across_sha_advances_and_restarts() {
    let root = temp_root("ci-heal-repair-cap");
    let store = BudgetStore::new(Some(&root)).unwrap();

    assert_eq!(
        store.try_consume_repair(PR, SHA_1, "clippy", now()).unwrap(),
        BudgetDecision::Allowed {
            remaining_for_scope: 1,
            cancelled_previous: 0
        }
    );
    let adv2 = store.observe_head_sha(PR, SHA_2, now()).unwrap();
    assert!(adv2.changed && adv2.cancelled_active == 1);
    assert_eq!(
        store.try_consume_repair(PR, SHA_2, "rust-test", now()).unwrap(),
        BudgetDecision::Allowed {
            remaining_for_scope: 0,
            cancelled_previous: 0
        }
    );
    drop(store);

    let reloaded = BudgetStore::new(Some(&root)).unwrap();
    let adv3 = reloaded.observe_head_sha(PR, SHA_3, now()).unwrap();
    assert!(adv3.changed && adv3.cancelled_active == 1);
    assert_eq!(
        reloaded.try_consume_repair(PR, SHA_3, "rust-test", now()).unwrap(),
        BudgetDecision::Denied {
            reason: DenialReason::RepairBudgetExhausted
        }
    );
    let state = reloaded.state_for(PR).unwrap().unwrap();
    assert_eq!(state.head_sha, SHA_3);
    assert_eq!(state.repair_attempts, 2);
    assert_eq!(state.cancelled_attempts, 2);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn fails_closed_at_capacity_without_evicting_active_prs() {
    let store = BudgetStore::new(None).unwrap();
    for i in 0..MAX_TRACKED_PRS {
        let key = format!("https://github.com/acme/repo/pull/{}", i + 1);
        assert!(store.try_consume_rerun(&key, SHA_1, "test", now()).unwrap().is_allowed());
    }
    let overflow = "https://github.com/acme/repo/pull/999";
    assert_eq!(
        store.try_consume_rerun(overflow, SHA_1, "test", now()).unwrap_err(),
        BudgetError::CapacityReached
    );
    // Existing PR #1 still retains its spent budget.
    assert_eq!(
        store
            .try_consume_rerun("https://github.com/acme/repo/pull/1", SHA_1, "test", now())
            .unwrap(),
        BudgetDecision::Denied {
            reason: DenialReason::RerunBudgetExhausted
        }
    );
    // Removing a closed PR frees capacity.
    assert!(store.remove_pr("https://github.com/acme/repo/pull/1").unwrap());
    assert!(store.try_consume_rerun(overflow, SHA_1, "test", now()).unwrap().is_allowed());
}

#[test]
fn validates_hex_sha_and_untrusted_inputs() {
    let store = BudgetStore::new(None).unwrap();
    assert_eq!(
        store.try_consume_rerun("", SHA_1, "job", now()).unwrap_err(),
        BudgetError::InvalidInput("invalid_pr_key")
    );
    for bad_sha in ["short", "abcdef1", "zzzzzzz", "1234567!", &"a".repeat(39), &"a".repeat(41)] {
        assert_eq!(
            store.try_consume_rerun(PR, bad_sha, "job", now()).unwrap_err(),
            BudgetError::InvalidInput("invalid_head_sha"),
            "{bad_sha}"
        );
    }
    assert_eq!(
        store.try_consume_rerun(PR, SHA_1, "job\n", now()).unwrap_err(),
        BudgetError::InvalidInput("invalid_job_name")
    );
}

/// A PID that belonged to a process which has already exited.
fn exited_pid() -> u32 {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--list")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    child.wait().unwrap();
    child.id()
}

/// Rewrite the owner of every persisted attempt, as if another process had started it.
fn set_owner(root: &Path, owner: Option<AttemptOwner>) {
    let path = root.join(STATE_FILE);
    let mut file: PersistedBudget = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for attempt in file.prs.values_mut().flat_map(|pr| pr.active_attempts.values_mut()) {
        attempt.owner = owner.clone();
    }
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
}

#[test]
fn restart_clears_attempts_of_a_dead_owner_and_keeps_their_spent_budget() {
    let root = temp_root("ci-heal-orphan");
    let store = BudgetStore::new(Some(&root)).unwrap();
    assert!(store.try_consume_rerun(PR, SHA_1, "rust-test", now()).unwrap().is_allowed());
    assert!(store.try_consume_repair(PR, SHA_1, "clippy", now()).unwrap().is_allowed());
    drop(store);
    set_owner(&root, Some(AttemptOwner { pid: exited_pid(), start_s: Some(1) }));

    let reloaded = BudgetStore::new(Some(&root)).unwrap();
    let state = reloaded.state_for(PR).unwrap().unwrap();
    assert!(state.active_attempts.is_empty(), "{state:?}");
    assert_eq!(state.orphaned_attempts, 2);
    assert_eq!(state.repair_attempts, 1);
    assert_eq!(state.job_reruns["rust-test"], 1);
    assert_eq!(
        reloaded.try_consume_rerun(PR, SHA_1, "rust-test", now()).unwrap(),
        BudgetDecision::Denied { reason: DenialReason::RerunBudgetExhausted }
    );
    assert_eq!(reloaded.reconcile_orphans(now()).unwrap(), 0);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn reconciliation_keeps_live_and_unowned_attempts() {
    let root = temp_root("ci-heal-live-owner");
    let store = BudgetStore::new(Some(&root)).unwrap();
    assert!(store.try_consume_rerun(PR, SHA_1, "rust-test", now()).unwrap().is_allowed());
    let started = store.state_for(PR).unwrap().unwrap().active_attempts["rust-test"].clone();
    assert_eq!(started.owner.as_ref().unwrap().pid, std::process::id());
    assert_eq!(store.reconcile_orphans(now()).unwrap(), 0);

    // An attempt without an owner has no evidence of death, so it stays.
    set_owner(&root, None);
    assert_eq!(store.reconcile_orphans(now()).unwrap(), 0);
    let state = store.state_for(PR).unwrap().unwrap();
    assert_eq!(state.active_attempts.len(), 1);
    assert_eq!(state.orphaned_attempts, 0);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn refund_returns_an_unused_rerun_but_never_a_repair_or_a_settled_attempt() {
    let store = BudgetStore::new(None).unwrap();
    assert!(store.try_consume_rerun(PR, SHA_1, "job-a", now()).unwrap().is_allowed());
    assert!(store.refund_rerun(PR, SHA_1, "job-a", now()).unwrap());
    assert!(!store.refund_rerun(PR, SHA_1, "job-a", now()).unwrap());
    assert!(store.try_consume_rerun(PR, SHA_1, "job-a", now()).unwrap().is_allowed());
    assert!(store.complete_active(PR, SHA_1, "job-a", AttemptKind::Rerun, now()).unwrap());
    assert!(!store.refund_rerun(PR, SHA_1, "job-a", now()).unwrap());

    assert!(store.try_consume_repair(PR, SHA_1, "job-b", now()).unwrap().is_allowed());
    assert!(!store.refund_rerun(PR, SHA_1, "job-b", now()).unwrap());
    let state = store.state_for(PR).unwrap().unwrap();
    assert_eq!(state.job_reruns["job-a"], 1);
    assert_eq!(state.repair_attempts, 1);
    assert!(state.active_attempts.contains_key("job-b"));
}

#[test]
fn a_live_attempt_blocks_a_second_one_and_only_its_own_kind_completes_it() {
    let store = BudgetStore::new(None).unwrap();
    let in_flight = BudgetDecision::Denied { reason: DenialReason::AttemptInFlight };
    let complete = |kind| store.complete_active(PR, SHA_1, "job", kind, now()).unwrap();
    let state = || store.state_for(PR).unwrap().unwrap();

    assert!(store.try_consume_rerun(PR, SHA_1, "job", now()).unwrap().is_allowed());
    assert_eq!(store.try_consume_repair(PR, SHA_1, "job", now()).unwrap(), in_flight);
    assert_eq!(state().repair_attempts, 0);
    assert!(!complete(AttemptKind::Repair));
    assert_eq!(state().active_attempts["job"].kind, AttemptKind::Rerun);
    assert!(complete(AttemptKind::Rerun));

    assert!(store.try_consume_repair(PR, SHA_1, "job", now()).unwrap().is_allowed());
    assert_eq!(store.try_consume_repair(PR, SHA_1, "job", now()).unwrap(), in_flight);
    assert_eq!(state().repair_attempts, 1);
    assert!(!complete(AttemptKind::Rerun));
    assert_eq!(state().active_attempts["job"].kind, AttemptKind::Repair);
    assert!(complete(AttemptKind::Repair));

    // A rerun may not replace a live repair either.
    assert!(store.try_consume_repair(PR, SHA_1, "other", now()).unwrap().is_allowed());
    assert_eq!(store.try_consume_rerun(PR, SHA_1, "other", now()).unwrap(), in_flight);
    assert!(!state().job_reruns.contains_key("other"));
}

#[test]
fn capacity_evicts_only_the_oldest_stale_idle_entry() {
    let store = BudgetStore::new(None).unwrap();
    let key = |i: usize| format!("https://github.com/acme/repo/pull/{i}");
    for i in 1..=MAX_TRACKED_PRS {
        // PR 1 is oldest but has a live attempt. PR 2 is the oldest idle one.
        let at = now() + chrono::Duration::seconds(i64::try_from(i).unwrap());
        store.observe_head_sha(&key(i), SHA_1, at).unwrap();
    }
    assert!(store.try_consume_rerun(&key(1), SHA_1, "job", now()).unwrap().is_allowed());

    let extra = key(MAX_TRACKED_PRS + 1);
    let fresh = now() + chrono::Duration::days(STALE_ENTRY_DAYS);
    assert_eq!(
        store.observe_head_sha(&extra, SHA_1, fresh).unwrap_err(),
        BudgetError::CapacityReached
    );
    let later = fresh + chrono::Duration::days(1);
    store.observe_head_sha(&extra, SHA_1, later).unwrap();
    let tracked = |i| store.state_for(&key(i)).unwrap().is_some();
    assert!(tracked(1) && !tracked(2) && tracked(3) && tracked(MAX_TRACKED_PRS + 1));
}

#[test]
fn advance_sha_accounts_dead_owners_as_orphaned_and_trims_oversized_superseded_list() {
    let root = temp_root("ci-heal-advance-dead-owner");
    let store = BudgetStore::new(Some(&root)).unwrap();
    assert!(store.try_consume_rerun(PR, SHA_1, "dead-job", now()).unwrap().is_allowed());
    assert!(store.try_consume_rerun(PR, SHA_1, "live-job", now()).unwrap().is_allowed());
    drop(store);

    // Mark dead-job's owner as exited and inject > MAX_SUPERSEDED_SHAS entries on disk.
    let path = root.join(STATE_FILE);
    let mut file: PersistedBudget = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let entry = file.prs.get_mut(&normalize_pr_key(PR).unwrap()).unwrap();
    entry.active_attempts.get_mut("dead-job").unwrap().owner =
        Some(AttemptOwner { pid: exited_pid(), start_s: Some(1) });
    entry.superseded_shas = (0..(MAX_SUPERSEDED_SHAS + 4))
        .map(|i| format!("{i:040x}"))
        .collect();
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

    // Open with a fresh struct without running reconcile_orphans first by writing directly
    // after open (simulate a race where another daemon crashed right before SHA advance).
    let store = BudgetStore::new(Some(&root)).unwrap();
    // Re-inject the dead owner right before observe_head_sha (simulating race after startup).
    let mut file: PersistedBudget = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let entry = file.prs.get_mut(&normalize_pr_key(PR).unwrap()).unwrap();
    entry.active_attempts.insert(
        "dead-job".to_owned(),
        ActiveAttempt {
            kind: AttemptKind::Rerun,
            head_sha: SHA_1.to_owned(),
            job_name: "dead-job".to_owned(),
            started_at: now().to_rfc3339(),
            owner: Some(AttemptOwner { pid: exited_pid(), start_s: Some(1) }),
        },
    );
    entry.superseded_shas = (0..(MAX_SUPERSEDED_SHAS + 4))
        .map(|i| format!("{i:040x}"))
        .collect();
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

    let adv = store.observe_head_sha(PR, SHA_2, now()).unwrap();
    assert!(adv.changed && !adv.stale);
    assert_eq!(adv.cancelled_active, 1);
    let state = store.state_for(PR).unwrap().unwrap();
    assert_eq!(state.cancelled_attempts, 1);
    assert_eq!(state.orphaned_attempts, 2); // 1 on reload + 1 on SHA advance
    assert_eq!(state.superseded_shas.len(), MAX_SUPERSEDED_SHAS);
    assert_eq!(state.superseded_shas.last().map(String::as_str), Some(SHA_1));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn settle_rejects_mismatched_entry_head_and_refund_rejects_non_owned_or_dead_attempts() {
    let root = temp_root("ci-heal-settle-guards");
    let store = BudgetStore::new(Some(&root)).unwrap();
    assert!(store.try_consume_rerun(PR, SHA_1, "job-a", now()).unwrap().is_allowed());

    // Simulate a stale active attempt left on disk whose SHA differs from entry.head_sha.
    let path = root.join(STATE_FILE);
    let mut file: PersistedBudget = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let entry = file.prs.get_mut(&normalize_pr_key(PR).unwrap()).unwrap();
    entry.head_sha = SHA_2.to_owned();
    entry.job_reruns.insert("job-a".to_owned(), 1);
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

    assert!(!store.refund_rerun(PR, SHA_1, "job-a", now()).unwrap());
    assert!(!store.complete_active(PR, SHA_1, "job-a", AttemptKind::Rerun, now()).unwrap());
    assert_eq!(store.state_for(PR).unwrap().unwrap().job_reruns["job-a"], 1);

    // Dead owner or unowned attempt cannot be refunded (rerun stays spent).
    let mut file: PersistedBudget = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let entry = file.prs.get_mut(&normalize_pr_key(PR).unwrap()).unwrap();
    entry.head_sha = SHA_1.to_owned();
    entry.active_attempts.get_mut("job-a").unwrap().owner =
        Some(AttemptOwner { pid: exited_pid(), start_s: Some(1) });
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    assert!(!store.refund_rerun(PR, SHA_1, "job-a", now()).unwrap());
    assert_eq!(store.state_for(PR).unwrap().unwrap().job_reruns["job-a"], 1);

    set_owner(&root, None);
    assert!(!store.refund_rerun(PR, SHA_1, "job-a", now()).unwrap());
    assert_eq!(store.state_for(PR).unwrap().unwrap().job_reruns["job-a"], 1);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn capacity_evicts_stale_entry_with_only_dead_owner_attempts() {
    let root = temp_root("ci-heal-capacity-dead");
    let store = BudgetStore::new(Some(&root)).unwrap();
    let key = |i: usize| format!("https://github.com/acme/repo/pull/{i}");
    for i in 1..=MAX_TRACKED_PRS {
        store.observe_head_sha(&key(i), SHA_1, now()).unwrap();
    }
    let path = root.join(STATE_FILE);
    let mut file: PersistedBudget = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file.prs.get_mut(&key(1)).unwrap().active_attempts.insert(
        "dead-job".to_owned(),
        ActiveAttempt {
            kind: AttemptKind::Rerun,
            head_sha: SHA_1.to_owned(),
            job_name: "dead-job".to_owned(),
            started_at: now().to_rfc3339(),
            owner: Some(AttemptOwner { pid: exited_pid(), start_s: Some(1) }),
        },
    );
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

    let later = now() + chrono::Duration::days(STALE_ENTRY_DAYS + 1);
    let extra = key(MAX_TRACKED_PRS + 1);
    store.observe_head_sha(&extra, SHA_1, later).unwrap();
    assert!(store.state_for(&key(1)).unwrap().is_none());
    assert!(store.state_for(&extra).unwrap().is_some());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn ltl3_oscillation_halt_is_absorbing_false_for_subsequent_hashes_and_restarts() {
    use crate::ci_heal::Ltl3Verdict;

    let root = temp_root("ci-heal-ltl3-absorbing-false");
    let store = BudgetStore::new(Some(&root)).unwrap();

    // A -> B -> A triggers Ltl3Verdict::False and sets oscillation_halted = true.
    assert_eq!(
        store.record_failed_repair_state(PR, SHA_1, "hash_a", now()).unwrap(),
        Ltl3Verdict::Inconclusive
    );
    assert_eq!(
        store.record_failed_repair_state(PR, SHA_1, "hash_b", now()).unwrap(),
        Ltl3Verdict::Inconclusive
    );
    assert_eq!(
        store.record_failed_repair_state(PR, SHA_1, "hash_a", now()).unwrap(),
        Ltl3Verdict::False
    );
    assert!(store.state_for(PR).unwrap().unwrap().oscillation_halted);

    // Validation and stale-head checks still execute before the absorbing-False short-circuit.
    assert_eq!(
        store.record_failed_repair_state(PR, SHA_1, "", now()).unwrap_err(),
        BudgetError::InvalidInput("invalid_state_hash")
    );
    assert_eq!(
        store.record_failed_repair_state(PR, SHA_2, "hash_c", now()).unwrap_err(),
        BudgetError::InvalidInput("stale_head_sha")
    );

    // Recording a brand-new hash C after an A -> B -> A halt MUST stay Ltl3Verdict::False.
    assert_eq!(
        store.record_failed_repair_state(PR, SHA_1, "hash_c", now()).unwrap(),
        Ltl3Verdict::False
    );
    drop(store);

    // Reload across restart and advance head SHA: absorbing False persists.
    let reloaded = BudgetStore::new(Some(&root)).unwrap();
    assert_eq!(
        reloaded.record_failed_repair_state(PR, SHA_1, "hash_d", now()).unwrap(),
        Ltl3Verdict::False
    );
    reloaded.observe_head_sha(PR, SHA_2, now()).unwrap();
    assert_eq!(
        reloaded.record_failed_repair_state(PR, SHA_2, "hash_e", now()).unwrap(),
        Ltl3Verdict::False
    );
    assert_eq!(
        reloaded.try_consume_repair(PR, SHA_2, "rust-test", now()).unwrap(),
        BudgetDecision::Denied { reason: DenialReason::OscillationHalted }
    );
    let _ = std::fs::remove_dir_all(root);
}
