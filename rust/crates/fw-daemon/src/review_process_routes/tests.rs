use super::*;
use crate::review_process::DEFAULT_PROFILE_ID;
use crate::storage::tests::temp_root;

const SECRET: &str = "0123456789abcdef0123456789abcdef";

fn http(
    store: &CustomProviderStore,
    method: &str,
    path: &str,
    body: &Value,
    bearer: bool,
) -> (u16, Value) {
    use crate::http::{BearerToken, Snapshot, route_with_custom_providers};
    let token = BearerToken::new(SECRET).unwrap();
    let payload = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let auth = if bearer {
        format!("Authorization: Bearer {SECRET}\r\n")
    } else {
        String::new()
    };
    let raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    let snap = Snapshot {
        status: &json!({}).into(),
        providers: &json!({}),
    };
    let r = route_with_custom_providers(
        raw.as_bytes(),
        &snap,
        Some(store),
        None,
        None,
        Some(&token),
        chrono::Utc::now(),
    );
    (
        r.status,
        serde_json::from_slice(&r.body).unwrap_or(Value::Null),
    )
}

fn call(store: &CustomProviderStore, method: &str, path: &str, body: &Value, status: u16) -> Value {
    let mut body = body.clone();
    let mut path = path.to_owned();
    if method != "GET" {
        let (_, snapshot) = http(store, "GET", ROOT, &Value::Null, true);
        if method == "DELETE" {
            path.push_str(&format!("?expected_revision={}", snapshot["revision"]));
        } else {
            body["expected_revision"] = snapshot["revision"].clone();
        }
    }
    let (got, value) = http(store, method, &path, &body, true);
    assert_eq!(got, status, "{method} {path}: {value}");
    value
}

#[test]
fn requires_bearer_and_checks_methods() {
    let store = CustomProviderStore::new(temp_root("review-process-auth"));
    assert_eq!(http(&store, "GET", ROOT, &Value::Null, false).0, 401);
    call(&store, "DELETE", ROOT, &Value::Null, 405);
    call(&store, "GET", PROFILES, &Value::Null, 405);
    call(
        &store,
        "GET",
        "/v1/review-process/profiles/..%2Fx",
        &Value::Null,
        404,
    );
    assert_eq!(Target::parse("/v1/review-process/profiles/a/b"), None);
}

#[test]
fn toggle_edit_create_delete_and_reset_round_trip() {
    let store = CustomProviderStore::new(temp_root("review-process-crud"));
    let empty = Value::Null;
    let initial = call(&store, "GET", ROOT, &empty, 200);
    assert_eq!(initial["enabled"], false);
    assert_eq!(initial["enforcement"], "advisory_only");
    assert_eq!(initial["storage"]["persisted"], false);
    assert_eq!(
        initial["resolved"]["plan"]["reason"],
        "review_process_disabled"
    );
    assert_eq!(
        initial["profiles"][0]["reviewers"][0]["model"],
        "gpt-6.3-astra"
    );
    assert_eq!(initial["limits"]["max_weight"], MAX_WEIGHT);
    assert_eq!(initial["enabled_weights"][DEFAULT_PROFILE_ID], 3.25);

    // Global on/off plus a per-scope override.
    let on = json!({"enabled": true, "default_profile": DEFAULT_PROFILE_ID,
                    "scope_overrides": {"pr_low_risk": {"enabled": false}}});
    let doc = call(&store, "PUT", ROOT, &on, 200);
    assert_eq!(doc["revision"], 1);
    assert_eq!(doc["enforcement"], "advisory_only");
    assert_eq!(doc["resolved"]["plan"]["profile_id"], DEFAULT_PROFILE_ID);
    assert_eq!(doc["resolved"]["pr_low_risk"]["reason"], "scope_disabled");
    let mut bad = on.clone();
    bad["default_profile"] = json!("missing");
    let err = call(&store, "PUT", ROOT, &bad, 400);
    assert_eq!(err["error"]["field"], "default_profile");

    // Built-in profiles are editable; client cannot flip built_in.
    let one = format!("{PROFILE_PREFIX}{DEFAULT_PROFILE_ID}");
    let mut seed = doc["profiles"][0].clone();
    seed["quorum_required"] = json!(3);
    seed["reviewers"][2]["weight"] = json!(2.5);
    seed["built_in"] = json!(false);
    let edited = call(&store, "PUT", &one, &seed, 200);
    assert_eq!(edited["profiles"][0]["quorum_required"], 3);
    assert_eq!(edited["profiles"][0]["built_in"], true);
    seed["reviewers"][0]["enabled"] = json!(false);
    let err = call(&store, "PUT", &one, &seed, 400);
    assert_eq!(err["error"]["field"], "quorum_required");

    // Custom profiles can be created, pinned to a scope, then deleted.
    let mut custom = doc["profiles"][0].clone();
    custom["id"] = json!("fast-pair");
    custom["name"] = json!("Fast pair");
    custom["blind_mode"] = json!(false);
    custom["quorum_required"] = json!(1);
    custom["scopes"] = json!(["hotfix"]);
    call(&store, "POST", PROFILES, &custom, 200);
    call(&store, "POST", PROFILES, &custom, 409);
    let mut pinned = on.clone();
    pinned["scope_overrides"]["release"] = json!({"enabled": true, "profile_id": "fast-pair"});
    let doc = call(&store, "PUT", ROOT, &pinned, 200);
    assert_eq!(doc["resolved"]["release"]["profile_id"], "fast-pair");
    assert_eq!(doc["resolved"]["hotfix"]["profile_id"], "fast-pair");
    let custom_path = format!("{PROFILE_PREFIX}fast-pair");
    call(&store, "PUT", &one, &custom, 400);
    call(&store, "DELETE", &custom_path, &empty, 409);
    call(&store, "PUT", ROOT, &on, 200);
    let doc = call(&store, "DELETE", &custom_path, &empty, 200);
    assert_eq!(doc["profiles"].as_array().unwrap().len(), 1);
    call(&store, "DELETE", &custom_path, &empty, 404);

    // Deleting a built-in resets it to the seed.
    let reset = call(&store, "DELETE", &one, &empty, 200);
    assert_eq!(reset["profiles"], initial["profiles"]);
    assert_eq!(reset["storage"]["persisted"], true);

    // What GET shows is what is on disk.
    let disk: Value =
        serde_json::from_slice(&std::fs::read(store.state_dir().join(FILE)).unwrap()).unwrap();
    let again = call(&store, "GET", ROOT, &empty, 200);
    assert_eq!(disk["revision"], again["revision"]);
    assert_eq!(disk["profiles"], again["profiles"]);
    assert_eq!(disk["schema_version"], SCHEMA_VERSION);
}

#[test]
fn rejects_bad_bodies_and_unknown_schema() {
    let store = CustomProviderStore::new(temp_root("review-process-bad"));
    let mut custom = json!(seeded_profiles()[0]);
    custom["id"] = json!("x");
    custom["unknown"] = json!(0);
    call(&store, "POST", PROFILES, &custom, 400);
    assert_eq!(
        respond(
            Some(&store),
            "POST",
            Target::Profiles,
            None,
            &vec![b' '; MAX_BODY_BYTES + 1]
        )
        .status,
        413
    );
    let mut future = json!(default_document());
    future["schema_version"] = json!(SCHEMA_VERSION + 1);
    std::fs::create_dir_all(store.state_dir()).unwrap();
    std::fs::write(store.state_dir().join(FILE), future.to_string()).unwrap();
    let (status, value) = http(&store, "GET", ROOT, &Value::Null, true);
    assert_eq!(
        (status, value["error"]["code"].as_str()),
        (503, Some("review_process_schema_unsupported"))
    );
    assert_eq!(respond(None, "GET", Target::Root, None, b"").status, 503);
}

#[test]
fn get_does_not_create_state_or_a_lock() {
    let dir = temp_root("review-process-read").join("absent");
    let store = CustomProviderStore::new(&dir);
    let doc = call(&store, "GET", ROOT, &Value::Null, 200);
    assert_eq!(doc["storage"]["persisted"], false);
    assert!(!dir.try_exists().unwrap());
    std::fs::create_dir(&dir).unwrap();
    call(&store, "GET", ROOT, &Value::Null, 200);
    assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
}

fn switches(revision: u64) -> Value {
    json!({"enabled": true, "default_profile": DEFAULT_PROFILE_ID, "expected_revision": revision})
}

#[test]
fn every_write_requires_a_matching_revision_and_preserves_the_winner() {
    let store = CustomProviderStore::new(temp_root("review-process-conflict"));
    let one = format!("{PROFILE_PREFIX}{DEFAULT_PROFILE_ID}");
    let mut custom = json!(seeded_profiles()[0]);
    custom["id"] = json!("custom");
    let mut edit = json!(seeded_profiles()[0]);
    edit["name"] = json!("stale");
    let settings = json!(default_document().settings);
    for (method, path, body) in [
        ("PUT", ROOT, &settings),
        ("POST", PROFILES, &custom),
        ("PUT", &one, &edit),
        ("DELETE", &one, &Value::Null),
    ] {
        let (status, data) = http(&store, method, path, body, true);
        assert_eq!(status, 400, "{method} {path}");
        assert_eq!(data["error"]["code"], "invalid_expected_revision");
    }
    assert!(!store.state_dir().join(FILE).exists());
    let start = default_document().revision;
    let (status, winner) = http(&store, "PUT", ROOT, &switches(start), true);
    assert_eq!(status, 200);
    let disk = || std::fs::read(store.state_dir().join(FILE)).unwrap();
    let saved = disk();
    custom["expected_revision"] = json!(start);
    edit["expected_revision"] = json!(start);
    let stale_delete = format!("{one}?expected_revision={start}");
    for (method, path, body) in [
        ("PUT", ROOT, &switches(start)),
        ("POST", PROFILES, &custom),
        ("PUT", &one, &edit),
        ("DELETE", &stale_delete, &Value::Null),
    ] {
        let (status, data) = http(&store, method, path, body, true);
        assert_eq!(status, 409, "{method} {path}");
        assert_eq!(data["error"]["code"], "review_process_revision_conflict");
        assert_eq!(data["revision"], winner["revision"]);
    }
    for value in [json!(null), json!(-1), json!("1"), json!(1.5)] {
        let mut bad = switches(start);
        bad["expected_revision"] = value;
        assert_eq!(http(&store, "PUT", ROOT, &bad, true).0, 400);
    }
    for suffix in ["", "-1", "1&expected_revision=1", "1&other=2", "+1"] {
        let path = format!("{one}?expected_revision={suffix}");
        assert_eq!(http(&store, "DELETE", &path, &Value::Null, true).0, 400);
    }
    assert_eq!(saved, disk());
}

#[test]
fn revision_exhaustion_cannot_repeat_a_write() {
    let store = CustomProviderStore::new(temp_root("review-process-overflow"));
    let path = store.state_dir().join(FILE);
    let mut doc = default_document();
    doc.revision = u64::MAX - 1;
    std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    let (status, saved) = http(&store, "PUT", ROOT, &switches(doc.revision), true);
    assert_eq!(status, 200);
    assert_eq!(saved["revision"], u64::MAX);
    let prior = std::fs::read(&path).unwrap();
    let mut overflow = switches(u64::MAX);
    overflow["enabled"] = json!(false);
    let (status, data) = http(&store, "PUT", ROOT, &overflow, true);
    assert_eq!(status, 503);
    assert_eq!(data["error"]["code"], "review_process_revision_overflow");
    assert_eq!(std::fs::read(path).unwrap(), prior);
}

#[test]
fn writer_waits_for_another_process_before_loading_the_schema() {
    use std::{
        env,
        io::{BufRead, BufReader, Write},
        process::{Command, Stdio},
        sync::mpsc,
        time::Duration,
    };
    const CHILD_DIR: &str = "FW_TEST_REVIEW_PROCESS_LOCK_DIR";
    const LOCKED: &str = "review lock acquired";
    const BLOCK_WINDOW: Duration = Duration::from_millis(250);

    // The child owns the lock until its parent closes stdin, even on a test panic.
    if let Some(dir) = env::var_os(CHILD_DIR) {
        let _guard = lock_writer(Path::new(&dir)).unwrap();
        println!("{LOCKED}");
        io::stdout().flush().unwrap();
        io::stdin().read_line(&mut String::new()).unwrap();
        return;
    }
    let dir = temp_root("review-process-shared");
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", "review_process_routes::tests::writer_waits_for_another_process_before_loading_the_schema", "--nocapture"])
        .env(CHILD_DIR, &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    assert!(
        (&mut output)
            .lines()
            .any(|line| line.unwrap().contains(LOCKED))
    );
    let store = CustomProviderStore::new(&dir);
    let (send, recv) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let result = http(
            &store,
            "PUT",
            ROOT,
            &switches(default_document().revision),
            true,
        );
        send.send(result).unwrap();
    });
    assert_eq!(
        recv.recv_timeout(BLOCK_WINDOW),
        Err(mpsc::RecvTimeoutError::Timeout)
    );
    let path = dir.join(FILE);
    let future = json!({"schema_version": SCHEMA_VERSION + 1}).to_string();
    atomic(&path, future.as_bytes(), None).unwrap();
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    worker.join().unwrap();
    let (status, data) = recv.recv().unwrap();
    assert_eq!(status, 503);
    assert_eq!(data["error"]["code"], "review_process_schema_unsupported");
    assert_eq!(std::fs::read_to_string(path).unwrap(), future);
}

#[test]
fn blind_review_commit_and_reveal_bind_identity_head_verdict_and_nonce() {
    use sha2::{Digest, Sha256};
    let dir = temp_root("review-receipts");
    let post = |path: &str, value: &Value| {
        http(&CustomProviderStore::new(&dir), "POST", path, value, true)
    };
    let store = CustomProviderStore::new(&dir);
    let get = || {
        http(
            &store,
            "GET",
            "/v1/review-process/receipts/review-1",
            &Value::Null,
            true,
        )
    };
    let head = "a".repeat(40);
    let nonce = "independent-random-test-nonce";
    let payload = format!(r#"["review-1","{head}","codex","gemini","ACCEPT"]{nonce}"#);
    let mut commit = json!({
        "review_id": "review-1", "pr_or_head_sha": head,
        "author_family": "gpt-6.3-astra", "reviewer_family": "codex",
        "verdict_commitment_sha256": hex::encode(Sha256::digest(payload))
    });
    assert_eq!(
        http(&store, "POST", receipts::COMMIT, &commit, false).0,
        401
    );
    assert_eq!(post(receipts::COMMIT, &commit).0, 409);
    commit["reviewer_family"] = json!("unknown");
    assert_eq!(post(receipts::COMMIT, &commit).0, 400);
    assert_eq!(get().0, 404);
    commit["reviewer_family"] = json!("gemini-4-neon");
    let (status, saved) = post(receipts::COMMIT, &commit);
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["receipt"]["author_family"], "codex");
    assert_eq!(saved["receipt"]["reviewer_family"], "gemini");
    assert!(saved["receipt"].get("verdict").is_none());
    assert!(saved["receipt"].get("nonce").is_none());
    assert_eq!(post(receipts::COMMIT, &commit).0, 409);
    let mut reveal = json!({"review_id":"review-1","verdict":"REVISE","nonce":nonce});
    assert_eq!(post(receipts::REVEAL, &reveal).0, 409);
    reveal["verdict"] = json!("ACCEPT");
    reveal["nonce"] = json!("wrong");
    assert_eq!(post(receipts::REVEAL, &reveal).0, 409);
    assert_eq!(get().1, saved);
    reveal["nonce"] = json!(nonce);
    let (status, result) = post(receipts::REVEAL, &reveal);
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["receipt"]["verdict"], "ACCEPT");
    assert_eq!(
        result["receipt"]["receipt_sha256"].as_str().unwrap().len(),
        64
    );
    assert_eq!(post(receipts::REVEAL, &reveal).0, 409);
    assert_eq!(get().1, result);
    crate::toggles::ToggleStore::new(&dir)
        .apply_patch(
            &serde_json::from_value(
                json!({"safety_guardrails":{"commit_reveal_blind_review_receipts":false}}),
            )
            .unwrap(),
            chrono::Utc::now().timestamp_millis(),
        )
        .unwrap();
    assert_eq!(
        post(receipts::COMMIT, &commit).1["error"]["code"],
        "blind_review_receipts_disabled"
    );
    assert_eq!(get().1, result);
}

#[test]
fn full_ledger_rotates_only_revealed_receipts_and_preserves_lookup() {
    use sha2::{Digest, Sha256};
    let dir = temp_root("review-rotation");
    let store = CustomProviderStore::new(&dir);
    let post = |path, body: &Value| http(&store, "POST", path, body, true);
    let digest = Sha256::digest(br##"["old","#42","gemini","codex","REVISE"]nonce"##);
    let mut commit = json!({"review_id":"old","pr_or_head_sha":"#42",
        "author_family":"gemini","reviewer_family":"codex",
        "verdict_commitment_sha256":hex::encode(digest)});
    assert_eq!(post(receipts::COMMIT, &commit).0, 200);
    let path = dir.join("blind-review-receipts.json");
    let mut ledger: Value = serde_json::from_slice(&read(&path, MAX_BODY_BYTES).unwrap()).unwrap();
    let pending = ledger["records"]["old"].clone();
    for index in 1..crate::reviews::MAX_RECEIPTS {
        let id = format!("pending-{index}");
        let mut row = pending.clone();
        row["commit"]["review_id"] = json!(id);
        ledger["records"][&id] = row;
    }
    atomic(&path, ledger.to_string().as_bytes(), None).unwrap();
    commit["review_id"] = json!("new");
    assert_eq!(post(receipts::COMMIT, &commit).1["error"]["code"], "review_receipt_limit");
    let reveal = json!({"review_id":"old","verdict":"REVISE","nonce":"nonce"});
    let result = post(receipts::REVEAL, &reveal);
    assert_eq!(result.0, 200);
    let before_rotation = read(&path, 8 << 20).unwrap();
    assert_eq!(post(receipts::COMMIT, &commit).0, 200);
    // Simulate interruption after publishing the archive but before replacing the ledger.
    atomic(&path, &before_rotation, None).unwrap();
    assert_eq!(post(receipts::COMMIT, &commit).0, 200);
    let active: Value = serde_json::from_slice(&read(&path, 8 << 20).unwrap()).unwrap();
    assert!(active["records"].get("old").is_none());
    assert!(active["records"].get("new").is_some());
    assert_eq!(active["records"].as_object().unwrap().len(), crate::reviews::MAX_RECEIPTS);
    let reopened = CustomProviderStore::new(&dir);
    assert_eq!(http(&reopened, "GET", "/v1/review-process/receipts/old", &Value::Null, true), result);
    commit["review_id"] = json!("old");
    assert_eq!(post(receipts::COMMIT, &commit).1["error"]["code"], "review_already_committed");
    assert_eq!(post(receipts::REVEAL, &reveal).1["error"]["code"], "review_already_revealed");
    let archive = dir.join(format!("blind-review-archive-{}.json", hex::encode(Sha256::digest(b"old"))));
    let mut row: Value = serde_json::from_slice(&read(&archive, MAX_BODY_BYTES).unwrap()).unwrap();
    row["revealed"]["verdict"] = json!("ACCEPT");
    atomic(&archive, row.to_string().as_bytes(), None).unwrap();
    assert_eq!(http(&reopened, "GET", "/v1/review-process/receipts/old", &Value::Null, true).0, 503);
    assert_eq!(post(receipts::COMMIT, &commit).0, 503);
}

#[test]
fn archived_receipt_lookup_handles_serialized_record_over_request_body_cap() {
    use sha2::{Digest, Sha256};
    let dir = temp_root("review-rotation-large");
    let store = CustomProviderStore::new(&dir);
    let post = |path, body: &Value| http(&store, "POST", path, body, true);
    let padded_pr = format!("#{}42", "0".repeat(3800));
    let payload = format!(r#"["big","{padded_pr}","gemini","codex","ACCEPT"]nonce"#);
    let digest = Sha256::digest(payload.as_bytes());
    let mut commit = json!({"review_id":"big","pr_or_head_sha":padded_pr,
        "author_family":"gemini","reviewer_family":"codex",
        "verdict_commitment_sha256":hex::encode(digest)});
    assert_eq!(post(receipts::COMMIT, &commit).0, 200);
    let reveal = json!({"review_id":"big","verdict":"ACCEPT","nonce":"nonce"});
    let revealed = post(receipts::REVEAL, &reveal);
    assert_eq!(revealed.0, 200);
    let path = dir.join("blind-review-receipts.json");
    let mut ledger: Value = serde_json::from_slice(&read(&path, 8 << 20).unwrap()).unwrap();
    let template = ledger["records"]["big"].clone();
    for index in 1..crate::reviews::MAX_RECEIPTS {
        let id = format!("pending-{index}");
        let mut row = template.clone();
        row["commit"]["review_id"] = json!(id);
        row["commit"]["pr_or_head_sha"] = json!("#42");
        row["revealed"] = Value::Null;
        ledger["records"][&id] = row;
    }
    atomic(&path, ledger.to_string().as_bytes(), None).unwrap();
    commit["review_id"] = json!("next");
    commit["pr_or_head_sha"] = json!("#43");
    assert_eq!(post(receipts::COMMIT, &commit).0, 200);
    let archive = dir.join(format!("blind-review-archive-{}.json", hex::encode(Sha256::digest(b"big"))));
    assert!(std::fs::metadata(&archive).unwrap().len() as usize > crate::reviews::MAX_REVIEW_BODY_BYTES);
    assert_eq!(http(&store, "GET", "/v1/review-process/receipts/big", &Value::Null, true), revealed);
}

#[test]
fn corrupted_blind_receipts_fail_closed_on_reopen() {
    use sha2::{Digest, Sha256};
    let dir = temp_root("review-receipts-corrupt");
    let store = CustomProviderStore::new(&dir);
    let digest = Sha256::digest(br##"["r2","#42","gemini","codex","REVISE"]nonce"##);
    let commit = json!({"review_id":"r2","pr_or_head_sha":"#42",
        "author_family":"neon","reviewer_family":"codex",
        "verdict_commitment_sha256":hex::encode(digest)});
    let reveal = json!({"review_id":"r2","verdict":"REVISE","nonce":"nonce"});
    assert_eq!(http(&store, "POST", receipts::COMMIT, &commit, true).0, 200);
    assert_eq!(http(&store, "POST", receipts::REVEAL, &reveal, true).0, 200);
    let path = dir.join("blind-review-receipts.json");
    let mut ledger: Value = serde_json::from_slice(&read(&path, MAX_BODY_BYTES).unwrap()).unwrap();
    ledger["records"]["r2"]["revealed"]["verdict"] = json!("ACCEPT");
    let corrupt = ledger.to_string();
    atomic(&path, corrupt.as_bytes(), None).unwrap();
    assert_eq!(http(&store, "POST", receipts::REVEAL, &reveal, true).0, 503);
    assert_eq!(read(&path, MAX_BODY_BYTES).unwrap(), corrupt.as_bytes());
}

#[test]
fn review_route_modules_forbid_unsafe_code() {
    for source in [
        include_str!("../review_process_routes.rs"),
        include_str!("receipts.rs"),
    ] {
        assert!(source.lines().any(|line| line.trim() == "#![forbid(unsafe_code)]"));
    }
}
