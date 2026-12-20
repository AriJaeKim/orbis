use super::*;
use crate::{storage::tests::TempDir, threads::ThreadStore};
use std::path::Path;

fn request(root: &Path, method: &str, id: &str, route: &str, body: &str, status: u16) -> Value {
    let svc = SessionService::with_optional_runner(ThreadStore::open(root).unwrap(), None);
    let token = "b".repeat(32);
    let auth = BearerToken::new(&token).unwrap();
    let raw = format!(
        "{method} /v1/threads/{id}/{route} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let empty = json!({});
    let snap = Snapshot {
        status: &empty,
        providers: &empty,
    };
    let r = route_with_sessions(raw.as_bytes(), &snap, Some(&svc), Some(&auth), Utc::now());
    assert_eq!(
        r.status,
        status,
        "{method} {route} {body}: {}",
        String::from_utf8_lossy(&r.body)
    );
    serde_json::from_slice(&r.body).unwrap()
}

#[test]
fn bookmark_and_restore_http_roundtrip_for_native_and_t3_keys() {
    let external = format!("t3%3amcp%3Alaunch%3A{}", "c".repeat(64));
    let secret = format!("{}{}", "sk-ant-api03-", "q".repeat(36));
    for (id, canonical) in [
        ("main-console", "orbis:main-console"),
        (
            external.as_str(),
            &format!("t3:mcp:launch:{}", "c".repeat(64)),
        ),
    ] {
        let dir = TempDir::new("bookmark-http");
        let root = dir.path();

        // Initial GET returns empty bookmark with restore_state.needs_restore = false.
        let initial = request(root, "GET", id, "bookmark", "", 200);
        assert_eq!(initial["thread_key"], canonical);
        assert!(initial["bookmark"].is_null());
        assert_eq!(initial["restore_state"]["needs_restore"], false);

        // Restore before any bookmark exists -> 404.
        request(root, "POST", id, "restore", "{}", 404);

        // POST /bookmark saves dual .json + .md and returns verified SHA & paths.
        let payload = json!({
            "source": "external_hook",
            "summary": format!("Handoff summary without {secret}"),
            "active_goals": ["Finish Wave 1B"],
            "pending_tasks": ["Check restore endpoint"],
            "open_files": ["rust/crates/fw-daemon/src/threads/bookmark.rs"],
            "key_decisions": ["Fail closed on digest mismatch"],
            "next_step": "Verify profile last_restore_sha"
        });
        let saved = request(root, "POST", id, "bookmark", &payload.to_string(), 200);
        assert_eq!(saved["thread_key"], canonical);
        assert_eq!(saved["bookmark"]["source"], "external_hook");
        assert_eq!(saved["bookmark"]["generation"], 0);
        for source in ["auto_clear", "auto_compact", "pre_failover"] {
            let bad = json!({"source": source, "summary": "test"});
            request(root, "POST", id, "bookmark", &bad.to_string(), 400);
        }
        assert_eq!(saved["bookmark"]["revision"], 1);
        let sha = saved["content_sha256"].as_str().unwrap().to_owned();
        assert_eq!(sha.len(), 64);
        assert!(!saved["bookmark"]["summary"].as_str().unwrap().contains(&secret));
        assert!(saved["markdown_preview"].as_str().unwrap().contains(&sha));
        assert!(Path::new(saved["paths"]["json_path"].as_str().unwrap()).is_file());
        assert!(Path::new(saved["paths"]["markdown_path"].as_str().unwrap()).is_file());

        // GET /bookmark reflects saved bookmark and needs_restore = true.
        let fetched = request(root, "GET", id, "bookmark", "", 200);
        assert_eq!(fetched["content_sha256"], sha);
        assert_eq!(fetched["bookmark"], saved["bookmark"]);
        assert_eq!(fetched["restore_state"]["last_bookmark_sha"], sha);
        assert_eq!(fetched["restore_state"]["needs_restore"], true);

        // POST /restore with wrong SHA precondition -> 409.
        let bad_sha = json!({"expected_sha256": "0".repeat(64)});
        request(root, "POST", id, "restore", &bad_sha.to_string(), 409);

        // POST /restore returns verified restore bundle and records last_restore_sha in profile.
        let restored = request(root, "POST", id, "restore", "", 200);
        assert_eq!(restored["thread_key"], canonical);
        assert_eq!(restored["content_sha256"], sha);
        assert_eq!(restored["last_restore_sha"], sha);
        assert!(restored["restore_prompt"].as_str().unwrap().contains(&sha));

        let profile = request(root, "GET", id, "profile", "", 200);
        assert_eq!(profile["runtime"]["last_restore_sha"], sha);
        assert_eq!(profile["runtime"]["restored_bookmark_sha"], sha);
        assert_eq!(profile["runtime"]["last_bookmark_sha"], sha);

        let after = request(root, "GET", id, "bookmark", "", 200);
        assert_eq!(after["restore_state"]["last_restore_sha"], sha);
        assert_eq!(after["restore_state"]["needs_restore"], false);
    }
}

#[test]
fn bookmark_and_restore_http_reject_bad_keys_bodies_and_methods() {
    let dir = TempDir::new("bookmark-http-invalid");
    let root = dir.path();

    for bad in ["orbis%3Abad%3Aid", "t3%3Abad%2Fid", "t3%3Aa%253Ab", "t3%3A"] {
        request(root, "GET", bad, "bookmark", "", 400);
        request(root, "POST", bad, "restore", "{}", 400);
    }
    for bad in [
        r#"{"summary":"   "}"#,
        r#"{"summary":"ok","source":"bogus"}"#,
        r#"{"summary":"ok","generation":999}"#,
        r#"{"summary":"ok","unknown_field":true}"#,
        "{}",
    ] {
        request(root, "POST", "orbis%3Amain-console", "bookmark", bad, 400);
    }
    request(root, "DELETE", "main-console", "bookmark", "", 405);
    request(root, "PATCH", "main-console", "bookmark", "{}", 405);
    request(root, "GET", "main-console", "restore", "", 405);
}
