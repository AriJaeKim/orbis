use super::*;
use crate::{
    http::{BearerToken, Snapshot, route_with_secrets_prompt},
    storage::tests::temp_root,
};
use serde_json::Value;
use std::fs;
use std::sync::Arc;

const TEST_TOKEN: &str = "secrets-prompt-test-token-1234567890abcdef";

fn auth_post(path: &str, body: &str) -> Vec<u8> {
    format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
}

fn auth_get(path: &str) -> Vec<u8> {
    format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\n\r\n")
        .into_bytes()
}

#[test]
fn file_delivery_writes_private_temp_file_and_pending_never_exposes_secret() {
    let dir = temp_root("fw-secret-file-test");
    let store = Arc::new(SecretPromptStore::with_temp_dir(dir.clone()));
    let token = BearerToken::new(TEST_TOKEN).unwrap();
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };

    // 1. Create non-blocking request with delivery=file
    let create_resp = route_with_secrets_prompt(
        &auth_post(
            SECRETS_REQUEST_PATH,
            r#"{"label":"Sudo password","hint":"Enter local sudo password","delivery":"file","timeout_secs":30,"wait":false}"#,
        ),
        &snap,
        &store,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(create_resp.status, 200);
    let created: Value = serde_json::from_slice(&create_resp.body).unwrap();
    assert_eq!(created["status"], "pending");
    let claim = json!({"claim":created["claim"]}).to_string();
    let req_id = created["request_id"].as_str().unwrap().to_owned();
    assert!(is_valid_request_id(&req_id));

    // 2. Pending endpoint returns metadata only
    let pend_resp = route_with_secrets_prompt(
        &auth_get(SECRETS_PENDING_PATH),
        &snap,
        &store,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(pend_resp.status, 200);
    let pend: Value = serde_json::from_slice(&pend_resp.body).unwrap();
    assert_eq!(pend["count"], 1);
    assert_eq!(pend["pending"][0]["request_id"], req_id);
    assert_eq!(pend["pending"][0]["label"], "Sudo password");
    assert!(pend["pending"][0].get("value").is_none());
    assert!(pend["pending"][0].get("file_path").is_none());

    // 3. Submit secret value
    let secret_val = "s3cr3t-p@ssphrase-unit-test";
    let submit_resp = route_with_secrets_prompt(
        &auth_post(
            &format!("/v1/secrets/{req_id}/submit"),
            &json!({"value": secret_val}).to_string(),
        ),
        &snap,
        &store,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(submit_resp.status, 200);
    let submit_raw = String::from_utf8(submit_resp.body).unwrap();
    assert!(!submit_raw.contains(secret_val));
    assert!(!submit_raw.contains("file_path"));

    // 4. Pending list is now empty
    let pend_after = route_with_secrets_prompt(
        &auth_get(SECRETS_PENDING_PATH),
        &snap,
        &store,
        Some(&token),
        Utc::now(),
    );
    let pend_after_json: Value = serde_json::from_slice(&pend_after.body).unwrap();
    assert_eq!(pend_after_json["count"], 0);

    // 5. Consume delivers file_path and removes entry (one-shot)
    let consume_resp = route_with_secrets_prompt(
        &auth_post(&format!("/v1/secrets/{req_id}/consume"), &claim),
        &snap,
        &store,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(consume_resp.status, 200);
    let consumed: Value = serde_json::from_slice(&consume_resp.body).unwrap();
    assert_eq!(consumed["status"], "fulfilled");
    assert_eq!(consumed["delivery"], "file");
    let file_path = PathBuf::from(consumed["file_path"].as_str().unwrap());
    assert!(file_path.starts_with(&dir));
    assert_eq!(fs::read_to_string(&file_path).unwrap(), secret_val);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&file_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Second consume fails with 404
    let second = route_with_secrets_prompt(
        &auth_post(&format!("/v1/secrets/{req_id}/consume"), &claim),
        &snap,
        &store,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(second.status, 404);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn token_delivery_is_one_shot_and_cancel_wakes_waiter() {
    let store = Arc::new(SecretPromptStore::new());
    let token = BearerToken::new(TEST_TOKEN).unwrap();
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };

    // Token delivery blocking wait test across two threads
    let store_waiter = Arc::clone(&store);
    let waiter = std::thread::spawn(move || {
        let empty_local = json!({});
        let snap_local = Snapshot {
            status: &empty_local.clone().into(),
            providers: &empty_local,
        };
        let tok = BearerToken::new(TEST_TOKEN).unwrap();
        route_with_secrets_prompt(
            &auth_post(
                SECRETS_REQUEST_PATH,
                r#"{"label":"API pairing code","hint":"6-digit code","delivery":"token","timeout_secs":10,"wait":true}"#,
            ),
            &snap_local,
            &store_waiter,
            Some(&tok),
            Utc::now(),
        )
    });

    let req_id = loop {
        let pending = store.list_pending();
        if let Some(first) = pending.first() {
            break first.request_id.clone();
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    let submit = route_with_secrets_prompt(
        &auth_post(
            &format!("/v1/secrets/{req_id}/submit"),
            r#"{"value":"PAIR-998877"}"#,
        ),
        &snap,
        &store,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(submit.status, 200);

    let waiter_resp = waiter.join().unwrap();
    assert_eq!(waiter_resp.status, 200);
    let waiter_json: Value = serde_json::from_slice(&waiter_resp.body).unwrap();
    assert_eq!(waiter_json["status"], "fulfilled");
    assert_eq!(waiter_json["delivery"], "token");
    assert_eq!(waiter_json["value"], "PAIR-998877");
    assert!(store.list_pending().is_empty());

    // Cancel flow
    let create_cancel = route_with_secrets_prompt(
        &auth_post(
            SECRETS_REQUEST_PATH,
            r#"{"label":"Deploy PIN","delivery":"token","wait":false}"#,
        ),
        &snap,
        &store,
        Some(&token),
        Utc::now(),
    );
    let created: Value = serde_json::from_slice(&create_cancel.body).unwrap();
    let cancel_id = created["request_id"].as_str().unwrap().to_owned();
    let cancel_resp = route_with_secrets_prompt(
        &auth_post(&format!("/v1/secrets/{cancel_id}/cancel"), "{}"),
        &snap,
        &store,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(cancel_resp.status, 200);
    let consumed_cancel = route_with_secrets_prompt(
        &auth_post(
            &format!("/v1/secrets/{cancel_id}/consume"),
            &json!({"claim":created["claim"]}).to_string(),
        ),
        &snap,
        &store,
        Some(&token),
        Utc::now(),
    );
    let cc: Value = serde_json::from_slice(&consumed_cancel.body).unwrap();
    assert_eq!(cc["ok"], false);
    assert_eq!(cc["status"], "cancelled");
}

#[test]
fn an_expired_wait_swept_by_another_reader_reports_timed_out() {
    let store = Arc::new(SecretPromptStore::new());
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Listing sweeps expired entries, so this usually removes the entry first.
    let sweeper = std::thread::spawn({
        let (store, done) = (Arc::clone(&store), Arc::clone(&done));
        move || {
            while !done.load(Ordering::Acquire) {
                store.list_pending();
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    });
    let empty = json!({});
    let response = route_with_secrets_prompt(
        &auth_post(
            SECRETS_REQUEST_PATH,
            r#"{"label":"PIN","delivery":"token","timeout_secs":1,"wait":true}"#,
        ),
        &Snapshot {
            status: &empty.clone().into(),
            providers: &empty,
        },
        &store,
        Some(&BearerToken::new(TEST_TOKEN).unwrap()),
        Utc::now(),
    );
    done.store(true, Ordering::Release);
    sweeper.join().unwrap();
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(
        (&body["ok"], &body["status"]),
        (&json!(false), &json!("timed_out"))
    );
}

#[test]
fn enforces_auth_validation_and_redacts_secret_in_metadata() {
    let store = Arc::new(SecretPromptStore::new());
    let token = BearerToken::new(TEST_TOKEN).unwrap();
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };

    // Unauthenticated fails closed with 401
    let unauth = route_with_secrets_prompt(
        b"GET /v1/secrets/pending HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        &snap,
        &store,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(unauth.status, 401);

    // No token configured also fails closed with 401
    let no_tok = route_with_secrets_prompt(
        b"GET /v1/secrets/pending HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        &snap,
        &store,
        None,
        Utc::now(),
    );
    assert_eq!(no_tok.status, 401);

    // Invalid delivery mode rejected
    let bad_delivery = route_with_secrets_prompt(
        &auth_post(
            SECRETS_REQUEST_PATH,
            r#"{"label":"Key","delivery":"stdout","wait":false}"#,
        ),
        &snap,
        &store,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(bad_delivery.status, 400);

    // Invalid ID rejected
    let bad_id = route_with_secrets_prompt(
        &auth_post("/v1/secrets/not-a-valid-id/submit", r#"{"value":"abc"}"#),
        &snap,
        &store,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(bad_id.status, 400);

    // Redacts accidental raw secret in label/hint metadata
    let leaked = ["sk", "-ant-", "secretvalue1234567890abcdef"].concat();
    let req_resp = route_with_secrets_prompt(
        &auth_post(
            SECRETS_REQUEST_PATH,
            &json!({
                "label": format!("Replace {leaked}"),
                "hint": format!("Old key {leaked}"),
                "delivery": "file",
                "wait": false
            })
            .to_string(),
        ),
        &snap,
        &store,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(req_resp.status, 200);
    let raw_text = String::from_utf8(req_resp.body).unwrap();
    assert!(!raw_text.contains(&leaked));
}

mod hardening;
