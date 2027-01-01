use std::sync::mpsc;

fn hold_refresh(cache: &Arc<Cache>) -> (mpsc::Sender<()>, std::thread::JoinHandle<Vec<Host>>) {
    let first = cache.clone();
    let (started, ready) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let blocked = std::thread::spawn(move || {
        first.read(vec![peer("busy")], move |_, _| {
            started.send(()).unwrap();
            wait.lock().unwrap().recv_timeout(UI_WAIT * 3).unwrap();
            Some((200, reply()))
        })
    });
    ready.recv_timeout(UI_WAIT).unwrap();
    (release, blocked)
}

#[test]
fn busy_peer_does_not_block_a_later_refresh_with_free_slots() {
    let cache = Arc::new(Cache::default());
    let (release, blocked) = hold_refresh(&cache);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let hosts = cache.read(vec![peer("busy"), peer("healthy")], move |p, _| {
        count.fetch_add(1, Ordering::SeqCst);
        assert_eq!(p.name, "healthy");
        Some((200, reply()))
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(hosts[0].status, "pending");
    assert_eq!(hosts[1].status, "online");
    release.send(()).unwrap();
    blocked.join().unwrap();
}

#[test]
fn late_refresh_cannot_overwrite_a_relinked_peer() {
    let cache = Arc::new(Cache::default());
    let (release, blocked) = hold_refresh(&cache);
    let mut new = peer("busy");
    new.session = Some(Arc::new(BearerToken::new(&"c".repeat(48)).unwrap()));
    let hosts = cache.read(vec![new.clone()], |_, _| Some((403, vec![])));
    assert_eq!(hosts[0].status, "unauthorized");
    release.send(()).unwrap();
    blocked.join().unwrap();
    let cached = cache.read(vec![new], |_, _| Some((200, reply())));
    assert_eq!(cached[0].status, "unauthorized");
}

mod refresh {
    use super::*;

    #[test]
    fn opted_in_jsonl_thread_connector_surfaces_scrubbed_threads() {
        let dir = TempDir::new("fleet-connector");
        let source = dir.path().join("external");
        std::fs::create_dir(&source).unwrap();
        let external = |id: &str, title: &str, status: &str, updated: &str| {
            json!({"connector_id":"spoofed", "adapter":"t3_code", "external_id":id, "title":title,
                "provider":"claude", "model":"opus", "status":status, "created_at":updated,
                "updated_at":updated, "messages":[]})
        };
        let write = |name: &str, thread: Value| {
            std::fs::write(source.join(name), thread.to_string()).unwrap();
        };
        let at = "2026-12-01T10:00:00Z";
        write("a.json", external("run", "Deploy api_key=not-a-public-value", "running", at));
        write("b.json", external("old", "Notes", "done", at));
        let live = LiveServices::new().with_daemon_dir(dir.path());
        let host = |query| {
            let res = respond(query, None, Some(&live), None, None, None);
            let mut data: Value = serde_json::from_slice(&res.body).unwrap();
            data["hosts"][0].take()
        };
        let config = |changes: Value| {
            let mut entry = json!({"id":"notes", "adapter":"jsonl_dir", "enabled":true,
                "read_only":true, "redact_on_ingest":true, "source_dir":source});
            entry.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
            let path = dir.path().join("thread-connectors.json");
            std::fs::write(path, json!([entry]).to_string()).unwrap();
        };
        let shown = |host: &Value| {
            let count = |key: &str| host[key].as_array().unwrap().len();
            (count("threads") + count("recent"), host["partial"] == true)
        };

        // Off without the file, and off until the entry is enabled.
        assert_eq!(shown(&host(None)), (0, false));
        config(json!({"enabled": false}));
        assert_eq!(shown(&host(None)), (0, false));

        config(json!({}));
        let seen = host(None);
        assert_eq!(shown(&seen), (2, false));
        let (open, recent) = (&seen["threads"][0], &seen["recent"][0]);
        assert_eq!((&open["source"], &open["status"]), (&json!("connector"), &json!("running")));
        assert_eq!((&open["thread_id"], &recent["thread_id"]), (&json!("notes:run"), &json!("notes:old")));
        assert!(open["title"].as_str().unwrap().starts_with("Deploy"));
        assert!(!seen.to_string().contains("not-a-public-value"));
        // A linked machine does not know this source, so it is not told.
        assert_eq!(shown(&host(Some("local_only=1"))), (0, false));

        // A thread without a usable time is reported as missing, not shown.
        write("c.json", external("bad", "Broken", "running", "zzz"));
        assert_eq!(shown(&host(None)), (2, true));
        // So is a file that cannot be read as a thread. Files of other types are ignored.
        let too_long = vec![b' '; fw_core::thread_connectors::MAX_CONNECTOR_FILE_BYTES as usize + 1];
        for skipped in [b"{not json".as_slice(), b"\xff\xfe", b"{}", &too_long] {
            std::fs::write(source.join("c.json"), skipped).unwrap();
            assert_eq!(shown(&host(None)), (2, true));
        }
        std::fs::remove_file(source.join("c.json")).unwrap();
        std::fs::write(source.join("notes.txt"), "not a thread").unwrap();
        assert_eq!(shown(&host(None)), (2, false));

        for refused in [
            json!({"redact_on_ingest": false}),
            json!({"read_only": false}),
            json!({"source_dir": "../external"}),
            json!({"source_dir": dir.path().join("missing")}),
            json!({"id": "t3-code"}),
            json!({"adapter": "codex"}),
            json!({"unknown_option": 1}),
        ] {
            config(refused.clone());
            assert_eq!(shown(&host(None)), (0, true), "{refused}");
        }
    }
}
