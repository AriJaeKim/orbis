use super::*;
use crate::{storage::tests::TempDir, team_collab::TeamCollabStore};
use chrono::Utc;

const BASE_MS: i64 = 1_760_000_000_000;

fn entry<'a>(topic: &'a str, author: &'a str, kind: &'a str, body: &'a str) -> NewEntry<'a> {
    NewEntry {
        topic,
        author,
        kind,
        body,
        ttl_ms: None,
    }
}

fn store_with(dir: &TempDir, config: BlackboardConfig) -> BlackboardStore {
    BlackboardStore::for_state_dir_with_config(dir.path(), config).expect("valid config")
}

#[test]
fn simhash64_is_deterministic_and_normalizes_case_and_whitespace() {
    let a = "  Build   failed on   step 2: timeout waiting for lock  ";
    let b = "build failed on step 2: timeout waiting for lock";
    let ha = simhash64(a);
    let hb = simhash64(b);
    assert_ne!(ha, 0);
    assert_eq!(ha, simhash64(a));
    assert_eq!(ha, hb);
    assert_eq!(hamming_distance(ha, hb), 0);
    assert_eq!(simhash64("   \t\n  "), 0);
}

#[test]
fn simhash64_detects_near_duplicates_and_separates_distinct_messages() {
    let base = "cargo test failed in fw-daemon collab module with timeout error on retry attempt 1";
    let near = "cargo test failed in fw-daemon collab module with timeout error on retry attempt 2";
    let distinct =
        "implemented indexed sqlite query pagination and verified all schema migrations cleanly";
    let h_base = simhash64(base);
    let h_near = simhash64(near);
    let h_distinct = simhash64(distinct);

    let near_dist = hamming_distance(h_base, h_near);
    let distinct_dist = hamming_distance(h_base, h_distinct);
    assert!(
        is_near_duplicate(h_base, h_near, SIMHASH_NEAR_DUP_MAX_BITS),
        "expected near-duplicate distance <= {SIMHASH_NEAR_DUP_MAX_BITS}, got {near_dist}"
    );
    assert!(
        !is_near_duplicate(h_base, h_distinct, SIMHASH_NEAR_DUP_MAX_BITS),
        "expected distinct distance > {SIMHASH_NEAR_DUP_MAX_BITS}, got {distinct_dist}"
    );
}

#[test]
fn simhash64_handles_short_and_unicode_inputs() {
    assert_ne!(simhash64("ok"), 0);
    assert_eq!(simhash64("OK"), simhash64("ok"));
    let u1 = simhash64("상태 업데이트: 빌드 재시도 1회 실패");
    let u2 = simhash64("상태 업데이트: 빌드 재시도 2회 실패");
    let dist = hamming_distance(u1, u2);
    assert_ne!(u1, 0);
    assert!(
        is_near_duplicate(u1, u2, SIMHASH_NEAR_DUP_MAX_BITS),
        "expected Unicode near-duplicate distance <= {SIMHASH_NEAR_DUP_MAX_BITS}, got {dist}"
    );
}

#[test]
fn missing_database_reads_return_empty_without_creating_files() {
    let dir = TempDir::new("fw-blackboard-missing");
    let store = BlackboardStore::for_state_dir(dir.path());
    assert!(!store.db_path().exists());
    assert_eq!(store.raw_count().unwrap(), 0);
    assert_eq!(store.active_count(BASE_MS).unwrap(), 0);
    assert!(store.query_topic("build", 10, BASE_MS).unwrap().is_empty());
    assert!(store.query_recent(10, BASE_MS).unwrap().is_empty());
    assert_eq!(store.purge_expired(BASE_MS).unwrap(), 0);
    let decision = store
        .check_loop_breaker("build", "agent-a", "starting compilation", BASE_MS)
        .unwrap();
    assert!(!decision.tripped);
    assert_eq!(decision.window_checked, 0);
    assert!(!store.db_path().exists());
}

#[test]
fn wal_pragmas_and_roundtrip_simhash_are_applied() {
    let dir = TempDir::new("fw-blackboard-pragmas");
    let store = BlackboardStore::for_state_dir(dir.path());
    let inserted = store
        .append(
            &entry("wave2", "worker-1", "status", "initialized blackboard store cleanly"),
            BASE_MS,
        )
        .unwrap();
    assert_eq!(inserted.id, 1);
    assert_eq!(inserted.simhash64, simhash64(&inserted.body));

    store
        .pool
        .read(|conn| {
            let mode: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
            let sync: i64 = conn.pragma_query_value(None, "synchronous", |r| r.get(0))?;
            let trusted: i64 = conn.pragma_query_value(None, "trusted_schema", |r| r.get(0))?;
            let secure: i64 = conn.pragma_query_value(None, "secure_delete", |r| r.get(0))?;
            let busy: i64 = conn.pragma_query_value(None, "busy_timeout", |r| r.get(0))?;
            assert_eq!(mode, "wal");
            // 1 = NORMAL in SQLite.
            assert_eq!(sync, 1);
            assert_eq!(trusted, 0);
            assert_eq!(secure, 1);
            assert_eq!(busy, 5000);
            #[cfg(windows)]
            conn.pragma_query(None, "mmap_size", |row| {
                assert_eq!(row.get::<_, i64>(0)?, 0);
                Ok(())
            })?;
            Ok(())
        })
        .unwrap()
        .unwrap();

    store.pool.write(|conn| {
        let mode: String = conn.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        assert_eq!(mode, "wal");
        for (name, expected) in [("synchronous", 1), ("busy_timeout", 5000)] {
            let actual: i64 = conn.pragma_query_value(None, name, |row| row.get(0))?;
            assert_eq!(actual, expected);
        }
        Ok(())
    }).unwrap();
    drop(store);
    let store = BlackboardStore::for_state_dir(dir.path());
    let rows = store.query_topic("wave2", DEFAULT_QUERY_LIMIT, BASE_MS).unwrap();
    assert_eq!(rows, vec![inserted]);
}

#[test]
fn queries_order_newest_first_filter_by_topic_and_since_ms() {
    let dir = TempDir::new("fw-blackboard-query");
    let store = BlackboardStore::for_state_dir(dir.path());
    let e1 = store
        .append(&entry("alpha", "a", "note", "first alpha milestone done"), BASE_MS)
        .unwrap();
    let e2 = store
        .append(&entry("beta", "b", "note", "beta started integration test"), BASE_MS + 10)
        .unwrap();
    let e3 = store
        .append(&entry("alpha", "a", "note", "second alpha review ready"), BASE_MS + 20)
        .unwrap();

    let alpha = store.query_topic("alpha", 10, BASE_MS + 30).unwrap();
    assert_eq!(alpha.iter().map(|e| e.id).collect::<Vec<_>>(), vec![e3.id, e1.id]);

    let since = store.query_topic_since("alpha", BASE_MS + 15, 10, BASE_MS + 30).unwrap();
    assert_eq!(since.iter().map(|e| e.id).collect::<Vec<_>>(), vec![e3.id]);

    let recent = store.query_recent(2, BASE_MS + 30).unwrap();
    assert_eq!(recent.iter().map(|e| e.id).collect::<Vec<_>>(), vec![e3.id, e2.id]);
    assert!(store.query_recent(0, BASE_MS + 30).unwrap().is_empty());
}

#[test]
fn ttl_expiry_hides_and_purges_expired_entries() {
    let dir = TempDir::new("fw-blackboard-ttl");
    let store = BlackboardStore::for_state_dir(dir.path());
    let short = NewEntry {
        topic: "ops",
        author: "worker-1",
        kind: "heartbeat",
        body: "short lived status update",
        ttl_ms: Some(1_000),
    };
    let long = NewEntry {
        topic: "ops",
        author: "worker-1",
        kind: "checkpoint",
        body: "long lived milestone checkpoint saved",
        ttl_ms: Some(60_000),
    };
    store.append(&short, BASE_MS).unwrap();
    let kept = store.append(&long, BASE_MS + 100).unwrap();

    // At expiry boundary `created_ms + ttl_ms == now_ms`, short entry is expired.
    assert_eq!(store.active_count(BASE_MS + 1_000).unwrap(), 1);
    let visible = store.query_topic("ops", 10, BASE_MS + 1_000).unwrap();
    assert_eq!(visible, vec![kept]);

    let removed = store.purge_expired(BASE_MS + 1_000).unwrap();
    assert_eq!(removed, 1);
    assert_eq!(store.raw_count().unwrap(), 1);
}

#[test]
fn bounded_retention_enforces_per_topic_and_global_caps() {
    let dir = TempDir::new("fw-blackboard-retention");
    let cfg = BlackboardConfig {
        max_entries: 4,
        max_entries_per_topic: 2,
        ..BlackboardConfig::default()
    };
    let store = store_with(&dir, cfg);

    let bodies = [
        "alpha phase one parser implemented",
        "alpha phase two indexer compiled",
        "alpha phase three cache warmed",
        "beta schema migration verified",
        "gamma final verification receipt generated",
        "delta release archive checksum checked",
    ];
    store.append(&entry("alpha", "w", "log", bodies[0]), BASE_MS).unwrap();
    store.append(&entry("alpha", "w", "log", bodies[1]), BASE_MS + 1).unwrap();
    store.append(&entry("alpha", "w", "log", bodies[2]), BASE_MS + 2).unwrap();
    assert_eq!(store.query_topic("alpha", 10, BASE_MS + 10).unwrap().len(), 2);

    store.append(&entry("beta", "w", "log", bodies[3]), BASE_MS + 3).unwrap();
    store.append(&entry("gamma", "w", "log", bodies[4]), BASE_MS + 4).unwrap();
    store.append(&entry("delta", "w", "log", bodies[5]), BASE_MS + 5).unwrap();

    assert_eq!(store.raw_count().unwrap(), 4);
    let recent = store.query_recent(10, BASE_MS + 10).unwrap();
    assert_eq!(
        recent.iter().map(|e| e.body.as_str()).collect::<Vec<_>>(),
        vec![bodies[5], bodies[4], bodies[3], bodies[2]]
    );
}

#[test]
fn loop_breaker_trips_on_repeats_allows_other_authors_and_recovers_after_progress() {
    let dir = TempDir::new("fw-blackboard-loop");
    let store = BlackboardStore::for_state_dir(dir.path());
    let repeat_1 = "retrying cargo build in fw-daemon failed with lock contention attempt 1";
    let repeat_2 = "retrying cargo build in fw-daemon failed with lock contention attempt 2";
    let repeat_3 = "retrying cargo build in fw-daemon failed with lock contention attempt 3";

    assert!(store.append(&entry("ci", "agent-a", "status", repeat_1), BASE_MS).is_ok());
    assert!(store.append(&entry("ci", "agent-a", "status", repeat_2), BASE_MS + 10).is_ok());

    let check = store.check_loop_breaker("ci", "agent-a", repeat_3, BASE_MS + 20).unwrap();
    assert!(check.tripped);
    assert_eq!(check.near_dup_matches, 2);

    let err = store
        .append(&entry("ci", "agent-a", "status", repeat_3), BASE_MS + 20)
        .unwrap_err();
    match err {
        BlackboardError::LoopBreakerTripped(decision) => {
            assert!(decision.tripped);
            assert_eq!(decision.near_dup_matches, 2);
            assert_eq!(decision.threshold_count, LOOP_BREAKER_THRESHOLD_COUNT);
        }
        other => panic!("expected LoopBreakerTripped, got {other:?}"),
    }
    assert_eq!(store.raw_count().unwrap(), 2);

    // Different author on the same topic is tracked independently.
    assert!(store.append(&entry("ci", "agent-b", "status", repeat_3), BASE_MS + 25).is_ok());
    // Different topic by the same author is tracked independently.
    assert!(store.append(&entry("docs", "agent-a", "status", repeat_3), BASE_MS + 26).is_ok());

    // Distinct progress updates pass immediately and eventually slide the old repeats out.
    let progress = [
        "root cause identified stale target lock held by terminated helper process",
        "terminated orphaned compiler worker and cleared stale lock metadata safely",
        "restarted clean build with two jobs and compiled dependencies without warnings",
        "executed unit test suite covering blackboard storage and query indexes",
        "verified clippy lints passed cleanly across every daemon target binary",
        "regenerated architecture checks and prepared concise handoff summary notes",
    ];
    for (idx, body) in progress.iter().enumerate() {
        store
            .append(&entry("ci", "agent-a", "progress", body), BASE_MS + 100 + idx as i64)
            .expect("distinct progress must be allowed");
    }

    // After a full sliding window of distinct updates, the earlier phrase is allowed again.
    let recovered = store
        .check_loop_breaker("ci", "agent-a", repeat_3, BASE_MS + 200)
        .unwrap();
    assert!(!recovered.tripped);
    assert_eq!(recovered.near_dup_matches, 0);
    assert!(store.append(&entry("ci", "agent-a", "status", repeat_3), BASE_MS + 200).is_ok());
}

#[test]
fn loop_breaker_ignores_expired_entries() {
    let dir = TempDir::new("fw-blackboard-loop-ttl");
    let store = BlackboardStore::for_state_dir(dir.path());
    let body = "waiting for remote preview server readiness probe timeout retry";
    let short = NewEntry {
        topic: "deploy",
        author: "agent-x",
        kind: "status",
        body,
        ttl_ms: Some(500),
    };
    store.append(&short, BASE_MS).unwrap();
    store.append(&short, BASE_MS + 10).unwrap();

    // Before expiry, the 3rd identical post trips the breaker.
    assert!(store.check_loop_breaker("deploy", "agent-x", body, BASE_MS + 100).unwrap().tripped);
    // After expiry, those prior rows no longer count toward the window.
    let after = store.check_loop_breaker("deploy", "agent-x", body, BASE_MS + 1_000).unwrap();
    assert!(!after.tripped);
    assert_eq!(after.near_dup_matches, 0);
    assert!(store.append(&short, BASE_MS + 1_000).is_ok());
}

#[test]
fn validation_rejects_invalid_fields_and_configs() {
    let dir = TempDir::new("fw-blackboard-validate");
    let bad_cfg = BlackboardConfig {
        max_entries: 2,
        max_entries_per_topic: 3,
        ..BlackboardConfig::default()
    };
    assert_eq!(
        BlackboardStore::for_state_dir_with_config(dir.path(), bad_cfg).unwrap_err(),
        BlackboardError::InvalidConfig
    );

    let store = BlackboardStore::for_state_dir(dir.path());
    assert_eq!(
        store.append(&entry(" ", "a", "k", "body"), BASE_MS).unwrap_err(),
        BlackboardError::InvalidTopic
    );
    assert_eq!(
        store.append(&entry("t", "bad\nauthor", "k", "body"), BASE_MS).unwrap_err(),
        BlackboardError::InvalidAuthor
    );
    assert_eq!(
        store.append(&entry("t", "a", "", "body"), BASE_MS).unwrap_err(),
        BlackboardError::InvalidKind
    );
    assert_eq!(
        store.append(&entry("t", "a", "k", "   "), BASE_MS).unwrap_err(),
        BlackboardError::InvalidBody
    );
    let too_long_body = "x".repeat(MAX_BODY_BYTES + 1);
    assert_eq!(
        store.append(&entry("t", "a", "k", &too_long_body), BASE_MS).unwrap_err(),
        BlackboardError::InvalidBody
    );
    let bad_ttl = NewEntry {
        ttl_ms: Some(0),
        ..entry("t", "a", "k", "valid body")
    };
    assert_eq!(store.append(&bad_ttl, BASE_MS).unwrap_err(), BlackboardError::InvalidTtl);
    let huge_ttl = NewEntry {
        ttl_ms: Some(MAX_TTL_MS + 1),
        ..entry("t", "a", "k", "valid body")
    };
    assert_eq!(store.append(&huge_ttl, BASE_MS).unwrap_err(), BlackboardError::InvalidTtl);
    assert_eq!(
        store.append(&entry("t", "a", "k", "valid body"), -1).unwrap_err(),
        BlackboardError::InvalidTimestamp
    );
}

#[test]
fn coexists_with_legacy_team_collab_json_store() {
    let dir = TempDir::new("fw-blackboard-coexist");
    let team = TeamCollabStore::load(dir.path()).unwrap();
    let now = Utc::now();
    let invite = team.invite("Alex", "ts:alex-pc", "Reviewer", None, now).unwrap();
    let blackboard = BlackboardStore::for_state_dir(dir.path());
    blackboard
        .append(&entry("team", "fw-daemon", "note", "blackboard initialized alongside roster"), BASE_MS)
        .unwrap();

    assert!(dir.path().join("team_collab.json").exists());
    assert!(dir.path().join(BLACKBOARD_DB_FILE_NAME).exists());
    assert_eq!(team.roster(now).len(), 1);
    assert_eq!(team.entries(now)[0].id, invite.id);
    assert_eq!(blackboard.active_count(BASE_MS).unwrap(), 1);
}

#[test]
fn maintain_store_skips_missing_and_prunes_expired_rows() {
    use crate::ports::maintenance::StoreOutcome;

    let missing = TempDir::new("fw-blackboard-maint-missing");
    assert_eq!(
        super::maintain_store(missing.path()),
        StoreOutcome::SkippedMissing
    );
    assert!(!missing.path().join(BLACKBOARD_DB_FILE_NAME).exists());

    let dir = TempDir::new("fw-blackboard-maint-prune");
    let store = BlackboardStore::for_state_dir(dir.path());
    let now_ms = Utc::now().timestamp_millis();
    let past_ms = now_ms - 60_000;
    let fresh = NewEntry {
        ttl_ms: Some(120_000),
        ..entry("ops", "worker-b", "note", "fresh active entry kept during maintenance")
    };
    store.append(&fresh, past_ms).unwrap();
    let expired = NewEntry {
        ttl_ms: Some(1_000),
        ..entry("ops", "worker-a", "note", "stale entry ready for maintenance purge")
    };
    store.append(&expired, past_ms).unwrap();

    assert_eq!(store.raw_count().unwrap(), 2);
    assert!(matches!(
        super::maintain_store(dir.path()),
        StoreOutcome::Maintained(_)
    ));
    assert_eq!(store.raw_count().unwrap(), 1);
    let kept = store.query_topic("ops", 10, now_ms).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].author, "worker-b");
}

#[test]
fn append_scrubs_secrets_in_body_and_labels_before_simhash_and_insert() {
    let dir = TempDir::new("fw-blackboard-scrub");
    let store = BlackboardStore::for_state_dir(dir.path());
    let secret = ["sk-", "ant-api03-A1b2C3d4E5f6G7h8I9j0"].concat();
    let topic_raw = format!("topic-{secret}");
    let author_raw = format!("Bearer {secret}");
    let kind_raw = format!("token={secret}");
    let body_raw = format!("Authorization: Bearer {secret} failed");

    let inserted = store
        .append(
            &entry(&topic_raw, &author_raw, &kind_raw, &body_raw),
            BASE_MS,
        )
        .unwrap();
    assert!(!inserted.topic.contains(&secret));
    assert!(!inserted.author.contains(&secret));
    assert!(!inserted.kind.contains(&secret));
    assert!(!inserted.body.contains(&secret));
    assert_eq!(inserted.simhash64, simhash64(&inserted.body));

    let rows = store.query_recent(10, BASE_MS).unwrap();
    assert_eq!(rows, vec![inserted.clone()]);

    // Query helpers apply the same topic scrubbing as `append()` so both raw and scrubbed topics match.
    assert_eq!(store.query_topic(&topic_raw, 10, BASE_MS).unwrap(), vec![inserted.clone()]);
    assert_eq!(
        store.query_topic_since(&topic_raw, BASE_MS, 10, BASE_MS).unwrap(),
        vec![inserted.clone()]
    );
    assert_eq!(store.query_topic(&inserted.topic, 10, BASE_MS).unwrap(), vec![inserted]);
}

#[test]
fn append_scrubs_orbis_scoped_tokens_and_pairing_codes() {
    let dir = TempDir::new("fw-blackboard-orbis-creds");
    let store = BlackboardStore::for_state_dir(dir.path());
    let scoped = ["orb_v1.", "payloadABCDEF12.sig98765432"].concat();
    let inserted = store
        .append(
            &entry(
                "pair-topic",
                "worker-1",
                "status",
                &format!("token {scoped} pairing_code=847291 pair_code: 918273"),
            ),
            BASE_MS,
        )
        .unwrap();
    assert!(!inserted.body.contains("payloadABCDEF12"), "{}", inserted.body);
    assert!(!inserted.body.contains("sig98765432"), "{}", inserted.body);
    assert!(!inserted.body.contains("847291"), "{}", inserted.body);
    assert!(!inserted.body.contains("918273"), "{}", inserted.body);
}

#[test]
fn duplicate_keys_race_across_writers_and_survive_restart() {
    let dir = TempDir::new("board-retry");
    let store = BlackboardStore::for_state_dir(dir.path());
    let post = entry("topic", "worker", "note", "only once");
    let gate = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let handles = [0, 1].map(|n| {
            let other = BlackboardStore::for_state_dir(dir.path());
            let gate = &gate;
            scope.spawn(move || {
                gate.wait();
                other.append_idempotent(&post, BASE_MS+n, "post-key").unwrap()
            })
        });
        let [a, b] = handles.map(|handle| handle.join().unwrap());
        assert_eq!(a, b);
        for i in 2..6 {
            let retry = store.append_idempotent(&post, BASE_MS+i, "post-key").unwrap();
            assert_eq!(retry, a);
        }
    });
    assert_eq!(store.raw_count().unwrap(), 1);
    assert_eq!(store.append_idempotent(&post, BASE_MS, " "), Err(BlackboardError::InvalidIdempotencyKey));
    store.purge_expired(BASE_MS + DEFAULT_TTL_MS + 1).unwrap();
    assert_eq!(store.append_idempotent(&post, BASE_MS, "post-key").unwrap().id, 2);
}

#[test]
fn keyset_pages_include_concurrent_ties_and_late_timestamps_once() {
    let dir = TempDir::new("board-pages");
    let store = BlackboardStore::for_state_dir(dir.path());
    let post = |n, time| {
        let board = BlackboardStore::for_state_dir(dir.path());
        board.append(&entry("topic", &format!("worker-{n}"), "note", "posted"), time).unwrap().id
    };
    let mut expected: Vec<_> = (0..5).map(|n| post(n, BASE_MS)).collect();
    let mut seen = Vec::new();
    let mut after = BlackboardCursor::default();
    for page in 0..5 {
        let rows = store.query_topic_after("topic", after, 2, BASE_MS+1).unwrap();
        for row in rows {
            assert!(row.cursor > after);
            after = row.cursor;
            seen.push(row.entry.id);
        }
        if page == 0 {
            std::thread::scope(|scope| {
                let ids = [BASE_MS, BASE_MS-100, BASE_MS+1].map(|time| {
                    let post = &post;
                    scope.spawn(move || post(time, time))
                });
                expected.extend(ids.map(|id| id.join().unwrap()));
            });
        }
    }
    expected.sort_unstable();
    assert_eq!(seen, expected);
    assert_eq!(after.updated_ms, BASE_MS+1);
    store.purge_expired(BASE_MS + DEFAULT_TTL_MS + 1).unwrap();
    let id = post(9, BASE_MS-1);
    let page = store.query_topic_after("topic", after, 1, BASE_MS).unwrap();
    assert_eq!(page[0].entry.id, id);
    assert!(page[0].cursor > after);
}

#[test]
fn acknowledgements_are_monotonic_scoped_and_durable_across_upgrade() {
    let dir = TempDir::new("board-cursor");
    let store = BlackboardStore::for_state_dir(dir.path());
    assert_eq!(store.read_cursor("topic", "me").unwrap(), BlackboardCursor::default());
    assert!(!store.db_path().exists());
    let old = Connection::open(store.db_path()).unwrap();
    old.execute_batch(SCHEMA).unwrap();
    old.execute("INSERT INTO blackboard_entries VALUES(1,'topic','a','note','legacy',0,?,500)", [BASE_MS]).unwrap();
    drop(old);
    let first = store.query_topic_after("topic", Default::default(), 1, BASE_MS).unwrap()[0].cursor;
    assert_eq!(store.ack("topic", "me", first).unwrap(), first);
    for author in ["a", "b"] {
        store.append(&entry("topic", author, "note", "new"), BASE_MS).unwrap();
    }
    let page = store.query_topic_after("topic", first, 10, BASE_MS).unwrap();
    assert_eq!(page.len(), 2);
    let last = page[1].cursor;
    assert_eq!(store.ack("topic", "me", last).unwrap(), last);
    drop(store);
    let store = BlackboardStore::for_state_dir(dir.path());
    assert_eq!(store.ack("topic", "me", last).unwrap(), last);
    for older in [first, page[0].cursor] {
        assert_eq!(store.ack("topic", "me", older), Err(BlackboardError::InvalidCursor));
    }
    assert_eq!(store.ack("other", "me", last), Err(BlackboardError::InvalidCursor));
    let future = BlackboardCursor { seq: 999, ..last };
    assert_eq!(store.ack("topic", "me", future), Err(BlackboardError::InvalidCursor));
    assert_eq!(store.read_cursor("topic", "me").unwrap(), last);
    assert_eq!(store.read_cursor("topic", "you").unwrap(), BlackboardCursor::default());
}

#[test]
fn retry_key_conflicts_with_changed_topic_or_payload() {
    let dir = TempDir::new("board-key-conflict");
    let board = BlackboardStore::for_state_dir(dir.path());
    let post = entry("topic", "a", "note", "original");
    let saved = board.append_idempotent(&post, BASE_MS, "key").unwrap();
    for changed in [NewEntry { topic: "other", ..post }, NewEntry { body: "changed", ..post }] {
        assert_eq!(board.append_idempotent(&changed, BASE_MS + 1, "key"),
                   Err(BlackboardError::IdempotencyConflict));
    }
    assert_eq!(board.append_idempotent(&post, BASE_MS + 2, "key").unwrap(), saved);
    assert_eq!(board.raw_count().unwrap(), 1);
}

#[test]
fn acknowledgements_survive_ttl_and_retention_but_require_exact_topic_and_position() {
    let dir = TempDir::new("board-pruned-ack");
    let board = store_with(&dir, BlackboardConfig { max_entries_per_topic: 1, ..Default::default() });
    let post = entry("topic", "a", "note", "first");
    board.append(&post, BASE_MS).unwrap();
    let first = board.query_topic_after("topic", Default::default(), 1, BASE_MS).unwrap()[0].cursor;
    board.append(&entry("topic", "b", "note", "second"), BASE_MS).unwrap();
    assert_eq!(board.raw_count().unwrap(), 1);
    let second = board.query_topic_after("topic", first, 1, BASE_MS).unwrap()[0].cursor;
    assert_eq!(board.ack("topic", "reader", first).unwrap(), first);
    assert_eq!(board.purge_expired(BASE_MS + DEFAULT_TTL_MS).unwrap(), 1);
    drop(board);
    let board = BlackboardStore::for_state_dir(dir.path());
    assert_eq!(board.ack("other", "reader", second), Err(BlackboardError::InvalidCursor));
    for invalid in [
        BlackboardCursor { updated_ms: BASE_MS + 1, ..second },
        BlackboardCursor { seq: -1, ..second },
        BlackboardCursor { seq: second.seq + 1, ..second },
    ] {
        assert_eq!(board.ack("topic", "reader", invalid), Err(BlackboardError::InvalidCursor));
    }
    assert_eq!(board.read_cursor("topic", "reader").unwrap(), first);
    assert_eq!(board.ack("topic", "reader", second).unwrap(), second);
    assert_eq!(board.read_cursor("topic", "reader").unwrap(), second);
}

#[test]
fn reader_watermarks_evict_the_oldest_advance_at_the_global_cap() {
    let dir = TempDir::new("board-reader-limit");
    let board = BlackboardStore::for_state_dir(dir.path());
    board.append(&entry("topic", "a", "note", "post"), BASE_MS).unwrap();
    let pos = board.query_topic_after("topic", Default::default(), 1, BASE_MS).unwrap()[0].cursor;
    board.ack("topic", "oldest", pos).unwrap();
    let conn = Connection::open(board.db_path()).unwrap();
    conn.execute(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<?)
         INSERT INTO blackboard_ack SELECT 'topic',cast(i AS BLOB),?,?,i+1 FROM n",
        params![cursor::MAX_READER_ACKS as i64 - 1, pos.updated_ms, pos.seq],
    ).unwrap();
    for reader in ["new", "newer"] {
        assert_eq!(board.ack("topic", reader, pos).unwrap(), pos);
        let count: i64 = conn.query_row("SELECT count(*) FROM blackboard_ack", [], |r| r.get(0)).unwrap();
        assert_eq!(count, cursor::MAX_READER_ACKS as i64);
    }
    assert_eq!(board.read_cursor("topic", "oldest").unwrap(), BlackboardCursor::default());
    assert_eq!(board.read_cursor("topic", "new").unwrap(), pos);
}
