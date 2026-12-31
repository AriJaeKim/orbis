use super::*;
use crate::storage::tests::temp_root;

#[test]
fn independent_writers_keep_admission_order_and_never_resurrect_acknowledged_items() {
    let root = temp_root("steer-writer-interleave");
    let first = PromptSteerQueue::durable(&root);
    let second = PromptSteerQueue::durable(&root);
    let now = Utc::now();
    let a = first.enqueue("thread_a", "first", now).unwrap().0;
    let b = second.enqueue("thread_b", "second", now).unwrap().0;
    let c = first.enqueue("thread_a", "third", now).unwrap().0;
    assert!(a.arrival() < b.arrival() && b.arrival() < c.arrival());
    assert_eq!(first.list("thread_b"), vec![b.clone()]);
    assert_eq!(second.claim("thread_a"), vec![a.clone(), c.clone()]);
    assert_eq!(first.acknowledge("thread_a", &[a.id]), 1);
    assert_eq!(second.carry_over("thread_b", "thread_a"), 1);
    let reopened = PromptSteerQueue::durable(root);
    let mut moved = b;
    moved.target_id = "thread_a".into();
    assert_eq!(reopened.claim("thread_a"), vec![c, moved]);
    assert!(reopened.list("thread_b").is_empty());
}

#[test]
fn peer_retries_do_not_duplicate_a_pending_request() {
    let root = temp_root("steer-peer-request-id");
    let first = PromptSteerQueue::durable(&root);
    let second = PromptSteerQueue::durable(&root);
    let submit = |queue: &PromptSteerQueue| {
        queue.enqueue_submission(
            "thread",
            "once",
            Utc::now(),
            Some("same_req"),
            IdleDispatchMode::Queue,
            true,
        )
    };
    let item = submit(&first).unwrap().0;
    assert_eq!(submit(&second), Err((409, "duplicate_request_id")));
    assert_eq!(second.list("thread"), vec![item]);
}

#[test]
fn failed_claim_and_ack_return_503_without_changing_ownership() {
    let root = temp_root("steer-client-retry");
    let mut cfg = WebHostConfig::new();
    cfg.prompt_steer_queue = Arc::new(PromptSteerQueue::durable(&root));
    let now = Utc::now();
    let item = cfg
        .prompt_steer_queue
        .enqueue("thread", "hold", now)
        .unwrap()
        .0;
    let claim = || respond_prompt_steer("GET", Some("id=thread&drain=1"), &[], Some(&cfg), now);
    let ack = || {
        let body = json!({"id": "thread", "ack_ids": [item.id]});
        respond_prompt_steer("POST", None, body.to_string().as_bytes(), Some(&cfg), now)
    };
    let lock = || crate::storage::store_lock(&root.join("steer_queue.lock")).unwrap();
    let guard = lock();
    assert_eq!(claim().status, 503);
    drop(guard);
    assert_eq!(cfg.prompt_steer_queue.list("thread"), vec![item.clone()]);
    assert_eq!(claim().status, 200);
    let guard = lock();
    assert_eq!(ack().status, 503);
    drop(guard);
    assert_eq!(cfg.prompt_steer_queue.claim("thread"), vec![item.clone()]);
    let response = ack();
    assert_eq!(response.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&response.body).unwrap()["acknowledged"],
        1
    );
    assert!(PromptSteerQueue::durable(&root).claim("thread").is_empty());
}

#[test]
fn a_peer_cannot_claim_a_live_reservation_and_can_still_enqueue() {
    let root = temp_root("steer-peer-inflight");
    let first = Arc::new(PromptSteerQueue::durable(&root));
    let now = Utc::now();
    let held = first.enqueue("thread", "to provider", now).unwrap().0;
    let second = Arc::new(PromptSteerQueue::durable(&root));
    let reservation = first.reserve_live("thread", None).unwrap();
    assert!(second.claim("thread").is_empty());
    assert!(second.reserve_live("thread", None).is_none());
    assert_eq!(second.carry_over("thread", "other"), 0);
    let later = second.enqueue("thread", "later", now).unwrap().0;
    let unrelated = second.enqueue("other", "different", now).unwrap().0;
    assert_eq!(second.claim("other"), vec![unrelated]);
    assert_eq!(reservation.commit(), vec![held]);
    assert_eq!(second.claim("thread"), vec![later]);
}

#[test]
fn peer_release_restores_order_before_a_concurrent_arrival() {
    let root = temp_root("steer-peer-rollback");
    let first = Arc::new(PromptSteerQueue::durable(&root));
    let second = PromptSteerQueue::durable(&root);
    let original = first.enqueue("thread", "original", Utc::now()).unwrap().0;
    let (batch, _) = first.apply_to_prompt("thread", &WakeInbox::new(), &mut String::new());
    let later = second.enqueue("thread", "later", Utc::now()).unwrap().0;
    drop(batch);
    assert_eq!(second.claim("thread"), vec![original, later]);
}

#[test]
fn busy_stream_skips_unrelated_input_then_observes_peer_delivery() {
    let root = temp_root("steer-live-idle-probe");
    let now = Utc::now();
    // Other prompts may already have many pending messages. A stream of output
    // frames on this turn must never drain them or hide a subsequent peer write.
    let journal = SteerJournal::new(root.clone());
    let mut targets = Vec::new();
    for t in 0..8 {
        let target_id = format!("other_{t}");
        let pending = (0..MAX_QUEUED_STEERS)
            .map(|i| PromptSteerItem {
                id: format!("steer_test_{}", t * MAX_QUEUED_STEERS + i + 1),
                target_id: target_id.clone(),
                request_id: None,
                message: "x".repeat(512),
                status: "waiting".to_owned(),
                created_at: now.to_rfc3339(),
            })
            .collect();
        targets.push(SteerTargetSnapshot {
            target_id,
            pending,
            delivered: Vec::new(),
        });
    }
    let guard = journal.begin().unwrap();
    journal.save(&guard, &targets).unwrap();
    drop(guard);
    let active = Arc::new(PromptSteerQueue::durable(&root));
    let peer = PromptSteerQueue::durable(&root);
    assert!(active.reserve_live("prompt", Some("thread")).is_none());
    let mut nanos = Vec::new();
    for _ in 0..201 {
        let start = Instant::now();
        assert!(active.reserve_live("prompt", Some("thread")).is_none());
        nanos.push(start.elapsed().as_nanos());
    }
    nanos.sort_unstable();
    eprintln!(
        "steer idle 201 frames, 128 unrelated pending items: median={}ns p95={}ns",
        nanos[100], nanos[190]
    );
    let item = peer.enqueue("thread", "new message", now).unwrap().0;
    let live = active.reserve_live("prompt", Some("thread")).unwrap();
    assert_eq!(live.commit(), vec![item]);
    assert!(peer.list("thread").is_empty());
    assert_eq!(peer.list("other_0"), targets[0].pending);
}

#[test]
fn concurrent_daemons_preserve_every_delivery_in_one_order() {
    let root = temp_root("steer-real-writers");
    let start = std::sync::Barrier::new(4);
    let mut expected = std::thread::scope(|scope| {
        let jobs: Vec<_> = (0..4)
            .map(|worker| {
                let start = &start;
                let queue = PromptSteerQueue::durable(&root);
                scope.spawn(move || {
                    start.wait();
                    (0..3)
                        .map(|i| {
                            queue
                                .enqueue("thread", &format!("message_{worker}_{i}"), Utc::now())
                                .unwrap()
                                .0
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        jobs.into_iter()
            .flat_map(|job| job.join().unwrap())
            .collect::<Vec<_>>()
    });
    expected.sort_by_key(PromptSteerItem::arrival);
    assert_eq!(
        expected
            .iter()
            .map(PromptSteerItem::arrival)
            .collect::<Vec<_>>(),
        (1..=12).collect::<Vec<_>>()
    );
    assert_eq!(PromptSteerQueue::durable(&root).claim("thread"), expected);
}

#[test]
fn an_invalid_post_edit_snapshot_does_not_publish_an_ack() {
    let root = temp_root("steer-late-failure");
    let queue = PromptSteerQueue::durable(&root);
    queue.enqueue("thread", "one", Utc::now()).unwrap();
    queue.enqueue("thread", "two", Utc::now()).unwrap();
    let expected = queue.claim("thread");
    let failed = queue.transact(true, |staged| {
        let delivered = &mut staged.buckets.get_mut("thread").unwrap().awaiting_ack;
        delivered.pop_front();
        delivered[0].message.clear(); // rejected by the journal just before replacement
        Ok(())
    });
    assert_eq!(failed, Err((503, "steer_store_unavailable")));
    assert_eq!(
        queue.inner.lock().unwrap().buckets["thread"].awaiting_ack,
        expected
    );
    assert_eq!(PromptSteerQueue::durable(&root).claim("thread"), expected);
}

#[test]
fn provider_acceptance_retries_the_save_without_resending_the_instruction() {
    let root = temp_root("steer-late-commit");
    let queue = Arc::new(PromptSteerQueue::durable(&root));
    let first = queue
        .enqueue("thread", "provider accepted this", Utc::now())
        .unwrap()
        .0;
    let live = queue.reserve_live("prompt", Some("thread")).unwrap();
    let guard = crate::storage::store_lock(&root.join("steer_queue.lock")).unwrap();
    let accepted = live.commit();
    drop(guard);
    // A different host can append but must not replay the provider's input.
    let peer = PromptSteerQueue::durable(&root);
    let second = peer.enqueue("thread", "next", Utc::now()).unwrap().0;
    assert!(peer.claim("thread").is_empty());
    assert_eq!(accepted, vec![first]);
    let delivery = queue.reserve_live("prompt", Some("thread")).unwrap();
    assert_eq!(delivery.commit(), vec![second]);
    assert!(peer.claim("thread").is_empty());
}

#[test]
fn provider_acceptance_crash_after_failed_save_does_not_replay_on_restart() {
    let root = temp_root("steer-commit-crash");
    let queue = Arc::new(PromptSteerQueue::durable(&root));
    let first = queue
        .enqueue("thread", "already accepted before crash", Utc::now())
        .unwrap()
        .0;
    let live = queue.reserve_live("prompt", Some("thread")).unwrap();
    let guard = crate::storage::store_lock(&root.join("steer_queue.lock")).unwrap();
    let accepted = live.commit();
    assert_eq!(accepted, vec![first]);
    // Simulate process crash before any subsequent transaction can retry the save.
    drop(queue);
    drop(guard);
    let restarted = Arc::new(PromptSteerQueue::durable(&root));
    assert!(restarted.claim("thread").is_empty());
    assert!(restarted.reserve_live("prompt", Some("thread")).is_none());
}

#[test]
fn a_written_instruction_bypasses_the_idle_hint_even_with_identical_metadata() {
    let root = temp_root("steer-idle-hint");
    let queue = Arc::new(PromptSteerQueue::durable(&root));
    let item = queue.enqueue("thread", "local", Utc::now()).unwrap().0;
    assert!(!queue.live_idle("prompt", Some("thread")));
    assert_eq!(
        queue
            .reserve_live("prompt", Some("thread"))
            .unwrap()
            .commit(),
        vec![item]
    );
    let peer = PromptSteerQueue::durable(&root);
    let next = peer.enqueue("thread", "remote", Utc::now()).unwrap().0;
    // Simulate a coarse filesystem clock with a stamp indistinguishable from our
    // last negative lookup. The bounded hint must still expire without a sleep.
    let stamp = queue.journal.as_ref().unwrap().stamp().unwrap();
    queue.inner.lock().unwrap().last_read = Some((Instant::now() - Duration::from_secs(1), stamp));
    assert_eq!(
        queue
            .reserve_live("prompt", Some("thread"))
            .unwrap()
            .commit(),
        vec![next]
    );
}
