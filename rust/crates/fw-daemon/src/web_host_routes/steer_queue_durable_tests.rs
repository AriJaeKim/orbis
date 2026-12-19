use super::*;
use crate::storage::tests::temp_root;

fn ids(items: &[PromptSteerItem]) -> Vec<String> {
    items.iter().map(|item| item.id.clone()).collect()
}

#[test]
fn mixed_targets_poll_by_admission_and_retry_only_within_the_execution() {
    let queue = Arc::new(PromptSteerQueue::new());
    let now = Utc::now();
    let separate = queue.enqueue("other_thread", "unrelated", now).unwrap().0;
    let a = queue.enqueue("thread", "A", now).unwrap().0;
    let b = queue.enqueue("prompt", "B", now).unwrap().0;
    let c = queue.enqueue("thread", "C", now).unwrap().0;
    let poll = || queue.reserve_live("prompt", Some("thread")).unwrap();
    let rejected = poll();
    assert_eq!(rejected.items, vec![a.clone()]);
    assert_eq!(poll().commit(), vec![b]);
    drop(rejected);
    assert!(queue.reserve_live("prompt", None).is_none());
    assert_eq!(poll().commit(), vec![a]);
    assert_eq!(poll().commit(), vec![c]);
    assert!(queue.reserve_live("prompt", Some("thread")).is_none());
    assert_eq!(queue.list("other_thread"), vec![separate]);
}

#[test]
fn mixed_targets_survive_restart_rejection_and_carry_over_in_admission_order() {
    let root = temp_root("steer-mixed-order");
    let now = Utc::now();
    let queue = PromptSteerQueue::durable(&root);
    let a = queue.enqueue("thread", "A", now).unwrap().0;
    let b = queue.enqueue("prompt", "B", now).unwrap().0;
    let c = queue.enqueue("thread", "C", now).unwrap().0;
    drop(queue);

    let queue = Arc::new(PromptSteerQueue::durable(&root));
    let rejected = queue.reserve_live("prompt", Some("thread")).unwrap();
    assert_eq!(rejected.items, vec![a.clone()]);
    // The clock may even step backwards between admissions.
    let earlier = now - chrono::Duration::seconds(1);
    let d = queue.enqueue("prompt", "D", earlier).unwrap().0;
    drop(rejected);
    assert_eq!(queue.carry_over("prompt", "thread"), 2);
    assert!(queue.list("prompt").is_empty());
    drop(queue);

    let queue = Arc::new(PromptSteerQueue::durable(&root));
    let mut prompt = String::new();
    let (batch, _) = queue.apply_to_prompt("thread", &WakeInbox::new(), &mut prompt);
    assert!(prompt.ends_with("- A\n- B\n- C\n- D\n"));
    assert!(batch.items.iter().all(|item| item.target_id == "thread"));
    assert_eq!(ids(&batch.commit()), [a.id, b.id, c.id, d.id]);
}

#[test]
fn mixed_targets_carry_over_while_reserved_restores_the_same_fifo_as_restart() {
    let root = temp_root("steer-carry-held");
    let queue = Arc::new(PromptSteerQueue::durable(&root));
    let now = Utc::now();
    let mut a = queue.enqueue("prompt", "A", now).unwrap().0;
    let b = queue.enqueue("thread", "B", now).unwrap().0;
    let (held, _) = queue.apply_to_prompt("thread", &WakeInbox::new(), &mut String::new());
    let c = queue.enqueue("thread", "C", now).unwrap().0;
    assert_eq!(queue.carry_over("prompt", "thread"), 1);
    a.target_id = "thread".into();
    let expected = vec![a, b, c];
    assert_eq!(PromptSteerQueue::durable(&root).list("thread"), expected);
    drop(held);
    assert_eq!(queue.list("thread"), expected);
}

#[test]
fn queued_steers_survive_restart_in_order() {
    let root = temp_root("steer-durable-restart");
    let queue = PromptSteerQueue::durable(&root);
    let first = queue.enqueue("prompt_a", "one", Utc::now()).unwrap().0;
    let second = queue.enqueue("prompt_a", "two", Utc::now()).unwrap().0;
    drop(queue);
    let reopened = PromptSteerQueue::durable(&root);
    assert_eq!(reopened.list("prompt_a"), vec![first, second]);
}

#[test]
fn delivered_unacked_steers_replay_after_crash_until_exact_ack() {
    let root = temp_root("steer-durable-ack");
    let queue = PromptSteerQueue::durable(&root);
    queue.enqueue("prompt_a", "one", Utc::now()).unwrap();
    queue.enqueue("prompt_a", "two", Utc::now()).unwrap();
    let delivered = ids(&queue.claim("prompt_a"));
    assert_eq!(delivered.len(), 2);
    // Crash before the browser acknowledged.
    drop(queue);

    let reopened = PromptSteerQueue::durable(&root);
    assert!(reopened.list("prompt_a").is_empty());
    assert_eq!(ids(&reopened.claim("prompt_a")), delivered);
    assert_eq!(reopened.acknowledge("prompt_a", &["steer_unknown".to_owned()]), 0);
    assert_eq!(reopened.acknowledge("prompt_a", &delivered[..1]), 1);
    drop(reopened);

    let again = PromptSteerQueue::durable(&root);
    assert_eq!(ids(&again.claim("prompt_a")), delivered[1..]);
    assert_eq!(again.acknowledge("prompt_a", &delivered[1..]), 1);
    drop(again);
    assert!(PromptSteerQueue::durable(&root).claim("prompt_a").is_empty());
}

#[test]
fn reserved_steers_persist_until_commit() {
    let root = temp_root("steer-durable-reserve");
    let queue = Arc::new(PromptSteerQueue::durable(&root));
    let item = queue.enqueue("thread_a", "one", Utc::now()).unwrap().0;
    let inbox = WakeInbox::new();
    let (reservation, _) = queue.apply_to_prompt("thread_a", &inbox, &mut String::new());
    // A later enqueue rewrites the file; the reserved steer must stay on disk.
    let later = queue.enqueue("thread_a", "two", Utc::now()).unwrap().0;
    assert_eq!(
        PromptSteerQueue::durable(&root).list("thread_a"),
        vec![item.clone(), later.clone()]
    );
    assert_eq!(reservation.commit(), vec![item]);
    assert_eq!(PromptSteerQueue::durable(&root).list("thread_a"), vec![later]);
}

#[test]
fn live_reservation_counts_toward_capacity_and_survives_until_ack() {
    let root = temp_root("steer-live-reservation");
    let queue = Arc::new(PromptSteerQueue::durable(&root));
    let first = queue.enqueue("prompt_live", "first", Utc::now()).unwrap().0;
    let live = queue.reserve_live("prompt_live", None).unwrap();
    assert_eq!(live.items, vec![first.clone()]);
    for _ in 1..MAX_QUEUED_STEERS {
        queue.enqueue("prompt_live", "later", Utc::now()).unwrap();
    }
    assert_eq!(
        queue.enqueue("prompt_live", "excess", Utc::now()),
        Err((429, "steer_queue_full"))
    );
    let restored = PromptSteerQueue::durable(&root).list("prompt_live");
    assert_eq!(restored.len(), MAX_QUEUED_STEERS);
    assert_eq!(restored[0], first);
    assert_eq!(live.commit(), vec![first]);
    assert_eq!(PromptSteerQueue::durable(&root).list("prompt_live"), restored[1..]);
    queue.enqueue("prompt_live", "space", Utc::now()).unwrap();
}

#[test]
fn retry_of_durable_request_never_enqueues_a_second_copy() {
    let root = temp_root("steer-live-request-id");
    let submit = |queue: &PromptSteerQueue| {
        queue.enqueue_submission(
            "prompt_live", "once", Utc::now(), Some("request_123"), IdleDispatchMode::Queue, true,
        )
    };
    let first = submit(&PromptSteerQueue::durable(&root)).unwrap().0;
    let queue = Arc::new(PromptSteerQueue::durable(&root));
    let duplicate = Err((409, "duplicate_request_id"));
    assert_eq!(submit(&queue), duplicate);
    let live = queue.reserve_live("prompt_live", None).unwrap();
    assert_eq!(submit(&queue), duplicate);
    drop(live);
    let delivered = queue.claim("prompt_live");
    assert_eq!(delivered, vec![first]);
    assert_eq!(serde_json::to_value(&delivered).unwrap()[0]["requestId"], "request_123");
    let reopened = PromptSteerQueue::durable(&root);
    assert_eq!(submit(&reopened), duplicate);
    assert_eq!(reopened.claim("prompt_live"), delivered);
    let legacy = reopened.enqueue("prompt_live", "old client", Utc::now()).unwrap().0;
    assert!(serde_json::to_value(legacy).unwrap().get("requestId").is_none());
}

#[test]
fn corrupt_store_refuses_new_steers_and_is_not_overwritten() {
    let root = temp_root("steer-durable-corrupt");
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(super::super::steer_journal::STEER_QUEUE_FILE_NAME);
    std::fs::write(&path, b"{not json").unwrap();
    let queue = PromptSteerQueue::durable(&root);
    assert_eq!(
        queue.enqueue("prompt_a", "one", Utc::now()),
        Err((503, "steer_store_unavailable"))
    );
    assert!(queue.list("prompt_a").is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), b"{not json");
}

#[test]
fn startup_moves_steers_of_finished_prompts_to_their_thread() {
    let root = temp_root("steer-durable-reconcile");
    std::fs::create_dir_all(&root).unwrap();
    let journal = durable_turn::Journal::open(&root).unwrap();
    journal.insert_for_test("prompt_done", "thread_a", "completed");
    journal.insert_for_test("prompt_live", "thread_b", "running");
    let queue = PromptSteerQueue::durable(&root);
    let done = queue.enqueue("prompt_done", "late", Utc::now()).unwrap().0;
    queue.enqueue("prompt_live", "now", Utc::now()).unwrap();
    drop(queue);

    let reopened = PromptSteerQueue::durable(&root);
    assert_eq!(reopened.reconcile_finished(&journal), 1);
    assert!(reopened.list("prompt_done").is_empty());
    assert_eq!(reopened.list("thread_a")[0].id, done.id);
    assert_eq!(reopened.list("prompt_live").len(), 1);
    drop(reopened);
    assert_eq!(PromptSteerQueue::durable(&root).list("thread_a")[0].id, done.id);
}

#[test]
fn steer_to_finished_prompt_is_rejected_with_thread_hint() {
    let root = temp_root("steer-durable-finished");
    std::fs::create_dir_all(&root).unwrap();
    let journal = durable_turn::Journal::open(&root).unwrap();
    journal.insert_for_test("prompt_done", "thread_a", "completed");
    journal.insert_for_test("prompt_live", "thread_b", "running");
    let mut cfg = WebHostConfig::new();
    cfg.journal = Some(Arc::new(journal));
    let send = |body: Value| {
        respond_prompt_steer("POST", None, body.to_string().as_bytes(), Some(&cfg), Utc::now())
    };

    let refused = send(json!({"prompt_id": "prompt_done", "message": "too late"}));
    assert_eq!(refused.status, 409);
    let body: Value = serde_json::from_slice(&refused.body).unwrap();
    assert_eq!(body["error"]["code"], "run_finished");
    assert_eq!(body["thread_id"], "thread_a");
    assert!(cfg.prompt_steer_queue.list("prompt_done").is_empty());

    assert_eq!(send(json!({"id": "prompt_live", "message": "in time"})).status, 200);
    assert_eq!(send(json!({"thread_id": "thread_a", "message": "next turn"})).status, 200);
}
