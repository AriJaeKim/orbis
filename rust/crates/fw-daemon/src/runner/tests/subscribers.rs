use super::*;

#[test]
fn blocking_output_subscriber_does_not_stall_other_subscribers_or_completion() {
    use std::time::{Duration, Instant};

    struct BlockingOutputSink {
        entered: Mutex<Option<mpsc::Sender<()>>>,
        release: Mutex<mpsc::Receiver<()>>,
        completions: Mutex<Vec<CompletionEvent>>,
    }

    impl CompletionSink for BlockingOutputSink {
        fn emit(&self, event: CompletionEvent) {
            if let Ok(mut guard) = self.completions.lock() {
                guard.push(event);
            }
        }

        fn emit_output(&self, _event: OutputChunk) {
            if let Ok(mut guard) = self.entered.lock()
                && let Some(tx) = guard.take()
            {
                let _ = tx.send(());
            }
            if let Ok(rx) = self.release.lock() {
                let _ = rx.recv();
            }
        }
    }

    struct HealthyOutputSink {
        chunks_tx: Mutex<mpsc::Sender<OutputChunk>>,
        completions_tx: Mutex<mpsc::Sender<CompletionEvent>>,
    }

    impl CompletionSink for HealthyOutputSink {
        fn emit(&self, event: CompletionEvent) {
            if let Ok(tx) = self.completions_tx.lock() {
                let _ = tx.send(event);
            }
        }

        fn emit_output(&self, event: OutputChunk) {
            if let Ok(tx) = self.chunks_tx.lock() {
                let _ = tx.send(event);
            }
        }
    }

    let root = temp_root("fw-runner-blocking-sub");
    let store = ThreadStore::open(&root).unwrap();
    let stub = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(store, stub.clone());
    let now = Utc::now();

    let (entered_tx, entered_rx) = mpsc::channel();
    let (unblock_tx, release_rx) = mpsc::channel();
    let blocking = Arc::new(BlockingOutputSink {
        entered: Mutex::new(Some(entered_tx)),
        release: Mutex::new(release_rx),
        completions: Mutex::new(Vec::new()),
    });
    svc.subscribe(blocking.clone());

    let (healthy_chunks_tx, healthy_chunks_rx) = mpsc::channel();
    let (healthy_done_tx, healthy_done_rx) = mpsc::channel();
    let healthy = Arc::new(HealthyOutputSink {
        chunks_tx: Mutex::new(healthy_chunks_tx),
        completions_tx: Mutex::new(healthy_done_tx),
    });
    svc.subscribe(healthy);

    svc.create_thread(
        NewThread {
            id: Some("p-block".into()),
            title: "Parent".into(),
            provider: "codex".into(),
            model: "gpt-5.3-codex".into(),
            project_id: None,
        },
        now,
    )
    .unwrap();
    svc.create_delegate(
        StartDelegateRequest {
            id: Some("del-block-1".into()),
            parent_thread_id: "p-block".into(),
            provider: "codex".into(),
            model: "gpt-5.3-codex".into(),
            prompt: "Stream output".into(),
            worktree: None,
            ..Default::default()
        },
        now,
    )
    .unwrap();

    let sink = svc.coordinated_sink();
    // Send first chunk and wait until the blocking subscriber is stuck inside emit_output.
    sink.emit_output(OutputChunk {
        run_id: "del-block-1".into(),
        parent_thread_id: "p-block".into(),
        stream: OutputStream::Stdout,
        text: "chunk-0\n".into(),
    });
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("blocking subscriber entered emit_output");

    // Push past SUBSCRIBER_OUTPUT_QUEUE_CAPACITY while subscriber 1 is permanently
    // blocked. The healthy subscriber is drained in lockstep: its own queue is
    // bounded too, so a burst while its worker is starved of CPU would (correctly)
    // drop chunks and make "receives every chunk" depend on scheduling.
    let total_chunks = SUBSCRIBER_OUTPUT_QUEUE_CAPACITY + 20;
    let mut emit_time = Duration::ZERO;
    for idx in 0..total_chunks {
        if idx > 0 {
            let started = Instant::now();
            sink.emit_output(OutputChunk {
                run_id: "del-block-1".into(),
                parent_thread_id: "p-block".into(),
                stream: OutputStream::Stdout,
                text: format!("chunk-{idx}\n"),
            });
            emit_time += started.elapsed();
        }
        // Healthy subscriber keeps receiving every chunk, in order, while subscriber 1 is stuck.
        let chunk = healthy_chunks_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("healthy subscriber chunk");
        assert_eq!(chunk.text, format!("chunk-{idx}\n"));
    }
    assert!(
        emit_time < Duration::from_secs(1),
        "CoordinatedSink::emit_output must remain non-blocking, took {emit_time:?}"
    );
    // chunk-0 is held inside the blocked emit_output and the next CAPACITY chunks
    // fill its queue; every later chunk is dropped for it and none for the healthy one.
    let expected_dropped = (total_chunks - 1 - SUBSCRIBER_OUTPUT_QUEUE_CAPACITY) as u64;
    assert_eq!(
        svc.dropped_output_chunks(),
        expected_dropped,
        "only the blocked subscriber may drop chunks"
    );

    // Completion finishes cleanly even while subscriber 1 is still blocked in emit_output.
    let event = stub.finish_success("del-block-1", "done").unwrap();
    assert_eq!(event.state, DelegateState::Completed);
    let done = healthy_done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("healthy subscriber completion");
    assert_eq!(done.run_id, "del-block-1");
    assert_eq!(blocking.completions.lock().unwrap().len(), 1);

    // Release blocked worker thread before test exit.
    let _ = unblock_tx.send(());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn durable_failed_outbox_still_notifies_live_subscribers_and_retries() {
    let dir = temp_root("outbox-retry");
    let store = ThreadStore::open(&dir).unwrap();
    let stub = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(store.clone(), stub.clone());
    parent_thread(&svc, "parent");
    let (tx, rx) = mpsc::channel();
    svc.subscribe(Arc::new(ChannelSink::new(tx)));
    svc.create_delegate(delegate_request("delivery", "parent"), Utc::now())
        .unwrap();
    let path = dir.join("completion-outbox.json");
    fs::write(&path, "bad").unwrap();
    stub.finish_success("delivery", "done").unwrap();
    assert_eq!(rx.try_recv().unwrap().state, DelegateState::Completed);
    assert!(store.delivery_pending("delivery").unwrap());
    assert_eq!(svc.wake_inbox().latest_sequence(), 0);
    fs::rename(&path, dir.join("bad-outbox")).unwrap();
    svc.recover_completions().unwrap();
    assert!(!store.delivery_pending("delivery").unwrap());
    assert_eq!(svc.wake_inbox().latest_sequence(), 1);
    assert_eq!(delegate_messages(&svc, "parent").len(), 1);
    assert!(rx.try_recv().is_err());
}
