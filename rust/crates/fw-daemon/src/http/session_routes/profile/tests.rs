use super::*;
use std::path::Path;
use crate::{storage::tests::TempDir, threads::ThreadStore};

fn request(root: &Path, method: &str, id: &str, route: &str, body: &str, status: u16) -> Value {
    // Reopen on every request to exercise persistence through the real HTTP dispatcher.
    let svc = SessionService::with_optional_runner(ThreadStore::open(root).unwrap(), None);
    let token = "a".repeat(32);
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
fn profile_http_roundtrip_null_reset_and_read_only_health() {
    let external = format!("t3%3amcp%3Alaunch%3A{}", "b".repeat(64));
    for (id, raw) in [
        ("main-console", "orbis:main-console"),
        (
            external.as_str(),
            &format!("t3:mcp:launch:{}", "b".repeat(64)),
        ),
    ] {
        let dir = TempDir::new("profile-http");
        let root = dir.path();
        let profiles = root.join("sessions/profiles");
        let health = || request(root, "GET", id, "health", "", 200);
        let initial = health();
        assert_eq!(initial["runtime"]["token_source"], "unknown");
        assert_eq!(initial["revision"], 0);
        assert!(!profiles.exists());
        let patch = json!({"overrides":{"auto_compact_threshold_pct":79,"auto_restore_enabled":true},
            "bindings":{"worktree_path":root.join("missing"),"role":"reviewer"}});
        let edited = request(root, "PATCH", id, "profile", &patch.to_string(), 200);
        assert_eq!(edited["thread_key"], raw);
        assert_eq!(edited["revision"], 1);
        assert_eq!(edited["effective_policy"]["auto_compact_threshold_pct"], 79);
        assert_eq!(request(root, "GET", id, "profile", "", 200), edited);
        let store = ThreadStore::open(root).unwrap();
        let key = ThreadKey::parse(raw).unwrap();
        store
            .update_thread_runtime(&key, Utc::now(), |r| {
                r.hysteresis_armed = false;
                r.last_clear = Some(Utc::now());
                r.token_source = crate::threads::profile::TokenSource::Estimated;
            })
            .unwrap();
        let path = profiles.join(format!("{}.json", key.storage_key()));
        let before = std::fs::read(&path).unwrap();
        let snapshot = health();
        assert_eq!(snapshot["warnings"], json!(["worktree_missing"]));
        assert_eq!(snapshot["effective_policy"], edited["effective_policy"]);
        assert_eq!(snapshot["runtime"]["token_source"], "estimated");
        assert_eq!(snapshot["runtime"]["hysteresis_armed"], false);
        assert!(snapshot["runtime"]["last_clear"].is_string());
        assert_eq!(before, std::fs::read(path).unwrap());
        let reset = request(
            root,
            "PATCH",
            id,
            "profile",
            r#"{"overrides":{"auto_compact_threshold_pct":null},"bindings":{"role":null}}"#,
            200,
        );
        assert_eq!(reset["revision"], 3);
        assert_eq!(reset["overrides"], json!({"auto_restore_enabled":true}));
        assert_eq!(
            reset["effective_policy"]["auto_compact_threshold_pct"],
            initial["effective_policy"]["auto_compact_threshold_pct"]
        );
        assert_eq!(
            reset["bindings"]["worktree_path"],
            patch["bindings"]["worktree_path"]
        );
        assert!(reset["bindings"].get("role").is_none());
        assert_eq!(reset["runtime"], snapshot["runtime"]);
    }
}

#[test]
fn profile_reads_and_unrelated_patches_survive_offline_bookmark_mirror() {
    let dir = TempDir::new("profile-offline");
    let root = dir.path();
    let path = root.join("mirror.md");
    let store = ThreadStore::open(root).unwrap();
    store
        .set_context_policy(crate::context_policy::ContextPolicy {
            custom_bookmark_md_path: Some(path.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .unwrap();
    std::fs::create_dir(&path).unwrap();

    let id = "main-console";
    for route in ["profile", "health"] {
        request(root, "GET", id, route, "", 200);
    }
    let patch = r#"{"overrides":{"auto_clear_enabled":true}}"#;
    let updated = request(root, "PATCH", id, "profile", patch, 200);
    assert_eq!(updated["effective_policy"]["auto_clear_enabled"], true);
    let broken = json!({"overrides":{"custom_bookmark_md_path":path}});
    request(root, "PATCH", id, "profile", &broken.to_string(), 400);
    request(root, "PATCH", id, "profile", r#"{"overrides":null}"#, 200);
}

#[test]
fn profile_http_rejects_bad_keys_unsafe_paths_and_runtime_edits() {
    let dir = TempDir::new("profile-invalid");
    let root = dir.path();
    for bad in ["orbis%3Abad%3Aid", "t3%3Abad%2Fid", "t3%3Aa%253Ab", "t3%3A"] {
        request(root, "GET", bad, "profile", "", 400);
    }
    for bad in [
        r#"{"runtime":{"hysteresis_armed":false}}"#,
        r#"{"overrides":{"auto_compact_threshold_pct":1}}"#,
        r#"{"overrides":{"custom_bookmark_md_path":"relative.md"}}"#,
        r#"{"bindings":{"unknown":1}}"#,
        r#"{"overrides":null,"overrides":{}}"#,
        "{}",
    ] {
        request(root, "PATCH", "orbis%3Amain-console", "profile", bad, 400);
    }
    request(root, "PATCH", "main-console", "health", "{}", 405);
    assert!(!root.join("sessions/profiles").exists());
}

#[test]
fn profile_patch_reconciles_inherited_watermarks() {
    let dir = TempDir::new("profile-thresholds");
    for pct in [55, 95] {
        let patch = json!({"overrides":{"auto_compact_threshold_pct":pct}});
        let profile = request(dir.path(), "PATCH", "main-console", "profile", &patch.to_string(), 200);
        let p = &profile["effective_policy"];
        assert_eq!(p["auto_compact_threshold_pct"], pct);
        assert!(p["compact_rearm_pct"].as_u64().unwrap() < pct);
        assert!(p["auto_clear_threshold_pct"].as_u64().is_none_or(|n| n > pct));
    }
}
