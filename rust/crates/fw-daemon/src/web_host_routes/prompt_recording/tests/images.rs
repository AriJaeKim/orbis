use super::*;

pub(super) const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

#[test]
fn accepted_images_survive_readback_restart_and_replay_with_original_text() {
    let (root, mut cfg, executor) = fixture();
    let uploads = root.path().join("uploads");
    let now = Utc::now();
    let old = save_attachment(&uploads, PNG, now).unwrap();
    let first = old.file_name().unwrap().to_str().unwrap();
    let text = "  compare these\nplease  ";
    let snap = Snapshot {
        status: &json!({}).into(),
        providers: &json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}}),
    };
    let body = json!({
        "prompt":text, "thread_id":ID, "record_in_thread":true, "async":true,
        "prompt_id":"photo-turn", "client_request_id":"photo-replay",
        "attachments":[
            {"upload_id":first, "name":"private.png"},
            {"saved_path":"att-forged.png"},
            {"data_url":"data:text/plain;base64,dGVzdA==", "name":"fake.png"},
            {"data_url":PNG, "upload_id":"att-spoof.png"}
        ]
    })
    .to_string();

    // The caller can reload as soon as it sees 202, before the provider runs.
    let (tx, rx) = std::sync::mpsc::channel();
    let dir = root.path().to_owned();
    cfg.journal = Some(Arc::new(durable_turn::Journal::open(&dir).unwrap()));
    cfg.accept_prompt = Some(Arc::new(move |response| {
        assert_eq!(response.status, 202);
        let saved = ThreadStore::open(&dir).unwrap().get_thread(ID).unwrap();
        assert_eq!(saved.messages.len(), 1);
        tx.send(saved.messages[0].clone()).unwrap();
    }));
    let send = |config: &WebHostConfig| {
        respond_api_prompt(None, body.as_bytes(), &snap, Some(config), now)
    };
    let result = send(&cfg);
    assert_eq!(
        result.status,
        200,
        "{}",
        String::from_utf8_lossy(&result.body)
    );
    let accepted = rx.try_recv().unwrap();
    assert_eq!(accepted.content, text);
    let meta = accepted.metadata.as_ref().unwrap();
    let second = meta["upload_ids"][1].as_str().unwrap();
    assert_ne!(second, first);
    assert_eq!(meta, &json!({"upload_ids":[first, second]}));
    let staged = crate::attachments_routes::resolve_upload_id(&uploads, second).unwrap();
    assert_eq!(fs::read(staged).unwrap(), fs::read(&old).unwrap());
    assert_eq!(run_record(root.path())["id"], accepted.id);

    drop(cfg);
    let store = ThreadStore::open(root.path()).unwrap();
    store.reconcile_interrupted_runs(now).unwrap();
    let tail = store
        .get_thread_tail_page(ID, MAX_PROMPT_BODY_BYTES, None)
        .unwrap();
    assert_eq!(tail.thread.messages[0], accepted);
    assert_eq!(recent_thread_history(&tail.thread)[0]["content"], text);
    let store = Arc::new(Mutex::new(store));
    for id in [first, second] {
        fs::File::options().write(true).open(uploads.join(id)).unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
    }
    expire_uploads(&uploads, &store, &[]);
    for id in [first, second] {
        assert!(uploads.join(id).is_file(), "metadata-only image removed after restart");
    }
    let mut restarted = WebHostConfig::new()
        .with_prompt_threads(store.clone())
        .with_prompt_executor(executor.clone())
        .with_uploads_dir(uploads.clone());
    restarted.journal = Some(Arc::new(durable_turn::Journal::open(root.path()).unwrap()));
    restarted.accept_prompt = Some(Arc::new(|_| panic!("duplicate acceptance")));
    let replay = send(&restarted);
    assert_eq!(
        serde_json::from_slice::<Value>(&replay.body).unwrap()["replayed"],
        true
    );
    assert_eq!(executor.0.lock().unwrap().len(), 1);
    assert_eq!(fs::read_dir(uploads).unwrap().count(), 3);
    let thread = store.lock().unwrap().get_thread(ID).unwrap();
    assert_eq!(thread.messages.len(), 2);
    assert_eq!(thread.messages[0], accepted);
}

#[test]
fn rejected_upload_after_inline_image_leaves_no_recording_or_staged_files() {
    let (root, cfg, executor) = fixture();
    let snap = Snapshot {
        status: &json!({}).into(),
        providers: &json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}}),
    };
    let body = json!({
        "prompt":"look", "thread_id":ID, "record_in_thread":true,
        "attachments":[{"data_url":PNG},{"upload_id":"../att-invalid.png"}]
    })
    .to_string();
    let response = respond_api_prompt(None, body.as_bytes(), &snap, Some(&cfg), Utc::now());
    assert_eq!(response.status, 400);
    assert!(executor.0.lock().unwrap().is_empty());
    let store = ThreadStore::open(root.path()).unwrap();
    assert!(store.get_thread(ID).unwrap().messages.is_empty());
    assert!(store.recorded_run(ID).unwrap().is_none());
    assert_eq!(
        fs::read_dir(root.path().join("uploads")).unwrap().count(),
        0
    );
}
