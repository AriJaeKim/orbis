use super::*;
use crate::storage::tests::{TempDir, create_dir_redirect};
use fw_http_proto::parse_head;
use std::thread;

const VALUE: &str = r#"{"value":"value-canary"}"#;
const POLL: &str = r#"{"label":"PIN","wait":false}"#;

fn post(store: &SecretPromptStore, path: &str, body: &str) -> Response {
    let empty = json!({});
    route_with_secrets_prompt(
        &auth_post(path, body),
        &Snapshot {
            status: &empty.clone().into(),
            providers: &empty,
        },
        store,
        Some(&BearerToken::new(TEST_TOKEN).unwrap()),
        Utc::now(),
    )
}

fn item(store: &SecretPromptStore, id: &str, action: &str, body: &str) -> Response {
    post(store, &format!("/v1/secrets/{id}/{action}"), body)
}

fn decode(resp: &Response) -> Value {
    assert_eq!(resp.status, 200);
    serde_json::from_slice(&resp.body).unwrap()
}

fn create(store: &SecretPromptStore, body: &str) -> (String, String) {
    let v = decode(&post(store, SECRETS_REQUEST_PATH, body));
    let claim = v["claim"].as_str().unwrap();
    assert_eq!(claim.len(), 64);
    assert!(claim.bytes().all(|b| b.is_ascii_hexdigit()));
    (
        v["request_id"].as_str().unwrap().into(),
        json!({"claim":claim}).to_string(),
    )
}

fn files(store: &SecretPromptStore) -> Vec<PathBuf> {
    fs::read_dir(spool::directory(&store.temp_dir))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect()
}

fn wait_id(store: &SecretPromptStore) -> String {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(meta) = store.list_pending().first() {
            return meta.request_id.clone();
        }
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn parked_file_is_exclusive_and_shutdown_wakes_waiters() {
    let dir = TempDir::new("path-canary");
    for stop in [false, true] {
        let store = SecretPromptStore::with_temp_dir(dir.path().into());
        thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                post(
                    &store,
                    SECRETS_REQUEST_PATH,
                    r#"{"label":"PIN","wait":true,"timeout_secs":10}"#,
                )
            });
            let id = wait_id(&store);
            assert_eq!(
                item(&store, &id, "consume", r#"{"claim":"stolen"}"#).status,
                403
            );
            if stop {
                store.notify_all();
                assert_eq!(waiter.join().unwrap().status, 503);
                assert_eq!(post(&store, SECRETS_REQUEST_PATH, POLL).status, 503);
            } else {
                let receipt = item(&store, &id, "submit", VALUE);
                assert_eq!(receipt.status, 200);
                let response = decode(&waiter.join().unwrap());
                assert!(response.get("claim").is_none());
                let path = response["file_path"].as_str().unwrap();
                assert_eq!(fs::read_to_string(path).unwrap(), "value-canary");
                assert_eq!(files(&store).len(), 1);
                spool::sweep_startup(dir.path());
                assert!(std::path::Path::new(path).exists());
            }
        });
    }
}

#[test]
fn stolen_id_wrong_cross_prompt_and_replayed_claims_never_collect() {
    let store = SecretPromptStore::new();
    let body = r#"{"label":"one","wait":false,"delivery":"token"}"#;
    let (id, claim) = create(&store, body);
    let (_, wrong) = create(&store, body);
    assert_ne!(claim, wrong);
    for submitted in [false, true] {
        if submitted {
            assert_eq!(item(&store, &id, "submit", VALUE).status, 200);
        }
        for invalid in [
            "",
            "{}",
            "[]",
            r#"{"claim":"x","claim":"y"}"#,
            r#"{"claim":"x","id":"bad"}"#,
            r#"["stolen"]"#,
        ] {
            assert_eq!(item(&store, &id, "consume", invalid).status, 400);
        }
        assert_eq!(item(&store, &id, "consume", &wrong).status, 403);
        assert_eq!(
            item(&store, &id, "consume", &json!({"claim":id}).to_string()).status,
            403
        );
        if !submitted {
            assert_eq!(
                decode(&item(&store, &id, "consume", &claim))["status"],
                "pending"
            );
        }
    }
    thread::scope(|scope| {
        let consume = || item(&store, &id, "consume", &claim);
        let first = scope.spawn(consume);
        let second = consume();
        let mut results = [first.join().unwrap(), second];
        results.sort_by_key(|r| r.status);
        assert_eq!(decode(&results[0])["value"], "value-canary");
        assert_eq!(results[1].status, 404);
    });
}

#[test]
fn strict_requester_requires_direct_authorized_machine_and_no_browser() {
    use fw_auth::browser::Browser;
    let mut token = BearerToken::new(TEST_TOKEN).unwrap();
    let raw = auth_post(SECRETS_REQUEST_PATH, POLL);
    let mut head = parse_head(&raw).unwrap();
    assert!(authorize_requester(&head, Some(&token), false, true).is_ok());
    assert!(authorize_requester(&head, None, false, true).is_err());
    assert!(authorize_requester(&head, Some(&token), true, true).is_err());
    assert!(authorize_requester(&head, Some(&token), false, false).is_err());
    for browser in [
        Browser::Peer([0; 32], None),
        Browser::Paired([0; 32]),
        Browser::Session([0; 32]),
        // The digest of the presented token, so only the caller kind refuses it.
        Browser::Device(sha2::Sha256::digest(TEST_TOKEN.as_bytes()).into()),
    ] {
        token.browser = browser;
        assert!(authorize_requester(&head, Some(&token), false, true).is_err());
    }
    token.browser = Browser::Legacy;
    head.cookie = Some("session=canary");
    assert!(authorize_requester(&head, Some(&token), false, true).is_err());
    let store = SecretPromptStore::new();
    assert_eq!(respond_request(&head, &store, None, Utc::now()).status, 403);
    assert_eq!(respond_consume(&head, "bad", &store).status, 403);
    head.cookie = None;
    head.host = Some("remote.example");
    assert!(authorize_requester(&head, Some(&token), false, true).is_err());
    head.host = Some("localhost");
    head.authorization = Some("Bearer wrong");
    assert!(authorize_requester(&head, Some(&token), false, true).is_err());
}

#[test]
fn strict_object_shapes_and_only_trusted_run_metadata() {
    let store = SecretPromptStore::new();
    for key in [
        "run_id",
        "thread_id",
        "actor",
        "path",
        "callback_url",
        "t3_id",
    ] {
        let mut req = json!({"label":"PIN","wait":false});
        req[key] = json!("forged");
        assert_eq!(
            post(&store, SECRETS_REQUEST_PATH, &req.to_string()).status,
            400
        );
    }
    let raw = auth_post(SECRETS_REQUEST_PATH, POLL);
    let mut head = parse_head(&raw).unwrap();
    head.fw_run_id = Some("untrusted");
    let result = decode(&respond_request(&head, &store, None, Utc::now()));
    let id = result["request_id"].as_str().unwrap();
    assert!(store.list_pending()[0].run_id.is_none());
    for body in [
        r#"{"value":"a","value":"b"}"#,
        r#"{"value":"a","thread_id":"b"}"#,
        r#"{"value":"a"} trailing"#,
        r#"["secret"]"#,
        r#"{"value":""}"#,
    ] {
        assert_eq!(item(&store, id, "submit", body).status, 400);
    }
    for body in ["", "[]", r#"{"value":"a"}"#] {
        assert_eq!(item(&store, id, "cancel", body).status, 400);
    }
    let cancel = auth_post("/", "{}");
    assert_eq!(
        respond_cancel_guarded(&parse_head(&cancel).unwrap(), id, &store, &|| false).status,
        403
    );
    assert_eq!(item(&store, id, "cancel", "{}").status, 200);
    let active = Arc::new(AtomicBool::new(true));
    let running = active.clone();
    let context = RequestContext {
        verified_run: Some(("thread".into(), "run".into())),
        active: Arc::new(move || running.load(Ordering::Acquire)),
    };
    let created = decode(&respond_request_guarded(
        &head,
        &store,
        None,
        Utc::now(),
        context,
    ));
    let m = &store.list_pending()[0];
    assert_eq!(m.thread_id.as_deref(), Some("thread"));
    assert_eq!(m.run_id.as_deref(), Some("run"));
    active.store(false, Ordering::Release);
    assert_eq!(
        item(
            &store,
            created["request_id"].as_str().unwrap(),
            "submit",
            VALUE
        )
        .status,
        403
    );
    assert!(store.list_pending().is_empty());
}

#[test]
fn late_writer_cannot_override_cancel_timeout_revocation_shutdown_or_another_submission() {
    for event in ["cancel", "expire", "logout", "stop", "compete", "binding"] {
        let dir = TempDir::new("path-canary");
        let store = SecretPromptStore::with_temp_dir(dir.path().into());
        let (id, claim) = create(&store, POLL);
        let raw = auth_post("/", VALUE);
        let authorized = AtomicBool::new(true);
        let result = submit_with_writer(
            &parse_head(&raw).unwrap(),
            &id,
            &store,
            &|| authorized.load(Ordering::Acquire),
            |root, secret| {
                let file = write_private_secret_file(root, secret)?;
                assert_eq!(files(&store).len(), 1);
                assert_eq!(
                    decode(&item(&store, &id, "consume", &claim))["status"],
                    "pending"
                );
                thread::scope(|scope| {
                    scope.spawn(|| match event {
                        "cancel" => assert_eq!(item(&store, &id, "cancel", "{}").status, 200),
                        "expire" => {
                            store.lock().entries.get_mut(&id).unwrap().deadline = Instant::now()
                        }
                        "logout" => authorized.store(false, Ordering::Release),
                        "stop" => store.notify_all(),
                        "compete" => assert_eq!(item(&store, &id, "submit", VALUE).status, 409),
                        "binding" => {
                            store.lock().entries.get_mut(&id).unwrap().active = Arc::new(|| false)
                        }
                        _ => unreachable!(),
                    });
                });
                Ok(file)
            },
        );
        if event == "compete" {
            assert_eq!(result.status, 200);
            assert_eq!(item(&store, &id, "submit", VALUE).status, 409);
            assert_eq!(files(&store).len(), 1);
            assert_eq!(item(&store, &id, "cancel", "{}").status, 200);
        } else {
            assert_ne!(result.status, 200);
        }
        assert!(files(&store).is_empty());
        let response = item(&store, &id, "consume", &claim);
        if response.status == 200 {
            assert_eq!(decode(&response)["status"], "cancelled");
        } else {
            assert_eq!(response.status, 404);
        }
    }
}

#[test]
fn acl_uncertainty_and_redirects_fail_before_writing() {
    let loose = TempDir::new("loose");
    let dir = spool::directory(loose.path());
    fs::create_dir(&dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let store = SecretPromptStore::with_temp_dir(loose.path().into());
    let (id, _) = create(&store, POLL);
    assert_eq!(item(&store, &id, "submit", VALUE).status, 500);
    assert!(files(&store).is_empty());

    let root = TempDir::new("redirect");
    let dest = TempDir::new("elsewhere");
    let dir = spool::directory(root.path());
    create_dir_redirect(&dir, dest.path()).unwrap();
    let store = SecretPromptStore::with_temp_dir(root.path().into());
    let (id, _) = create(&store, POLL);
    assert_eq!(item(&store, &id, "submit", VALUE).status, 500);
    assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);
    crate::storage::tests::remove_dir_redirect(&dir);
}

#[test]
fn startup_only_reaps_unlocked_broker_files_and_timer_runs_without_traffic() {
    let root = TempDir::new("spool");
    let store = SecretPromptStore::with_temp_dir(root.path().into());
    let (id, _) = create(&store, POLL);
    assert_eq!(item(&store, &id, "submit", VALUE).status, 200);
    let live = files(&store).pop().unwrap();
    let stale = live.with_file_name(format!("fw-secret-{}.pending", nonce().unwrap()));
    let unrelated = live.with_file_name("unrelated.pending");
    fs::write(&unrelated, "retain").unwrap();
    // Simulate a crashed writer by releasing the lock without unlinking.
    let orphan = write_private_secret_file(root.path(), &SecretBuf(b"stale".to_vec())).unwrap();
    let other = files(&store)
        .into_iter()
        .find(|p| p != &live && p != &unrelated)
        .unwrap();
    fs::rename(&other, &stale).unwrap();
    drop(orphan);
    assert!(stale.exists());
    drop(SecretPromptStore::with_temp_dir(root.path().into()));
    assert!(live.exists() && unrelated.exists() && !stale.exists());
    if let EntryState::FulfilledFile { resolved_at, .. } =
        &mut store.lock().entries.get_mut(&id).unwrap().state
    {
        *resolved_at = Instant::now() - UNCONSUMED_TTL;
    } else {
        panic!("expected file")
    }
    let end = Instant::now() + Duration::from_secs(5);
    while live.exists() && Instant::now() < end {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(!live.exists());
    assert!(unrelated.exists());
    let (id, _) = create(&store, POLL);
    assert_eq!(item(&store, &id, "submit", VALUE).status, 200);
    store.notify_all();
    assert_eq!(files(&store), [unrelated]);
}

#[test]
fn cleanup_does_not_unlink_a_replacement() {
    let root = TempDir::new("identity");
    let store = SecretPromptStore::with_temp_dir(root.path().into());
    let (id, _) = create(&store, POLL);
    assert_eq!(item(&store, &id, "submit", VALUE).status, 200);
    let path = files(&store).pop().unwrap();
    fs::rename(&path, path.with_extension("moved")).unwrap();
    fs::write(&path, "other").unwrap();
    store.notify_all();
    assert_eq!(fs::read_to_string(path).unwrap(), "other");
}

#[test]
fn no_canaries_in_metadata_debug_errors_or_receipts() {
    let dir = TempDir::new("path-canary");
    let store = SecretPromptStore::with_temp_dir(dir.path().into());
    let (id, body) = create(&store, POLL);
    let claim: Value = serde_json::from_str(&body).unwrap();
    let secret: RawSecretSubmit = serde_json::from_str(VALUE).unwrap();
    let pending = serde_json::to_string(&store.list_pending()).unwrap();
    let receipt = item(&store, &id, "submit", VALUE);
    let denied = item(&store, &id, "consume", r#"{"claim":"wrong-canary"}"#);
    let bad = item(
        &store,
        &id,
        "submit",
        r#"{"value":"value-canary","extra":true}"#,
    );
    let path = files(&store).pop().unwrap();
    let report = format!(
        "{store:?} {:?} {pending} {receipt:?} {denied:?} {bad:?} {} {} {}",
        secret.value,
        String::from_utf8_lossy(&receipt.body),
        String::from_utf8_lossy(&denied.body),
        String::from_utf8_lossy(&bad.body)
    );
    for needle in [
        "canary",
        claim["claim"].as_str().unwrap(),
        path.file_name().unwrap().to_str().unwrap(),
        TEST_TOKEN,
    ] {
        assert!(!report.contains(needle));
    }
}

#[test]
fn pending_and_retained_results_have_independent_limits() {
    let store = SecretPromptStore::new();
    for _ in 0..MAX_SECRET_ENTRIES / MAX_PENDING_SECRET_REQUESTS {
        let ids: Vec<_> = (0..MAX_PENDING_SECRET_REQUESTS)
            .map(|_| create(&store, POLL).0)
            .collect();
        assert_eq!(post(&store, SECRETS_REQUEST_PATH, POLL).status, 429);
        for id in ids {
            assert_eq!(item(&store, &id, "cancel", "{}").status, 200);
        }
    }
    assert!(store.list_pending().is_empty());
    assert_eq!(post(&store, SECRETS_REQUEST_PATH, POLL).status, 429);
}

#[test]
fn owning_http_dispatch_clears_credentials_and_body_on_success_and_error() {
    let store = SecretPromptStore::new();
    let (id, _) = create(&store, r#"{"label":"one","wait":false,"delivery":"token"}"#);
    for (mut raw, status) in [
        (b"malformed value-canary".to_vec(), 400),
        (auth_post("/", r#"{"value":"value-canary","bad":1}"#), 400),
        (auth_post("/", VALUE), 200),
    ] {
        let response = with_secret_head(&mut raw, |head| {
            respond_submit_guarded(head, &id, &store, &|| true)
        });
        assert_eq!(response.status, status);
        assert!(raw.is_empty());
        assert!(!String::from_utf8_lossy(&response.body).contains("canary"));
    }
}

#[test]
fn blocking_waiter_limit_and_targeted_cancel() {
    let store = SecretPromptStore::new();
    thread::scope(|scope| {
        let mut waiters = Vec::new();
        for _ in 0..MAX_CONCURRENT_SECRET_WAITS {
            waiters.push(scope.spawn(|| {
                post(
                    &store,
                    SECRETS_REQUEST_PATH,
                    r#"{"label":"PIN","timeout_secs":10}"#,
                )
            }));
        }
        let end = Instant::now() + Duration::from_secs(5);
        while store.list_pending().len() < MAX_CONCURRENT_SECRET_WAITS {
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            post(
                &store,
                SECRETS_REQUEST_PATH,
                r#"{"label":"extra","timeout_secs":1}"#
            )
            .status,
            429
        );
        let id = wait_id(&store);
        assert_eq!(item(&store, &id, "cancel", "{}").status, 200);
        while !waiters.iter().any(|w| w.is_finished()) {
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(5));
        }
        store.notify_all();
        let completed: Vec<_> = waiters
            .into_iter()
            .map(|w| w.join().unwrap())
            .filter(|r| r.status == 200)
            .collect();
        assert_eq!(completed.len(), 1);
        let response = decode(&completed[0]);
        assert_eq!(response["status"], "cancelled");
        assert_eq!(response["request_id"], id);
    });
}
