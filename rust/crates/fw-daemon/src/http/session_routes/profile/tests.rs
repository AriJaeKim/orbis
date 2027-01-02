use super::*;
use std::path::Path;
use crate::{storage::tests::TempDir, threads::ThreadStore};

fn request(root: &Path, method: &str, id: &str, route: &str, body: &str, status: u16) -> Value {
    // Reopen on every request to exercise persistence through the real HTTP dispatcher.
    let svc = SessionService::with_optional_runner(ThreadStore::open(root).unwrap(), None);
    let token = "a".repeat(32);
    let auth = BearerToken::new(&token).unwrap();
    let suffix = if route.is_empty() { String::new() } else { format!("/{route}") };
    let raw = format!(
        "{method} /v1/threads/{id}{suffix} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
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
        assert!(p["auto_clear_threshold_pct"].as_u64().is_none_or(|n| n < pct));
    }
}

#[test]
fn main_model_patch_roundtrip_and_ml_exclusion() {
    use crate::threads::{NewThread, NewMessage};
    let dir = TempDir::new("main-model");
    let root = dir.path();
    let store = ThreadStore::open(root).unwrap();
    seed_routes(&store);
    let id = "investigation";
    store.create_thread(NewThread {
        id: Some(id.into()), title: "Links".into(), provider: "agy".into(),
        model: "gemini-helium".into(), project_id: None,
    }, Utc::now()).unwrap();
    let patch = |data: Value, status| request(root, "PATCH", id, "", &data.to_string(), status);
    let claude = json!({"provider":"claude","model":"claude-opus-5-5"});
    patch(claude.clone(), 200);
    let saved = patch(json!({"provider":"codex","model":"gpt-6.3-astra"}), 200);
    assert_eq!(saved["thread"]["model"], "gpt-6.3-astra");
    assert_eq!(saved["thread"]["provider"], "codex");
    let fetched = request(root, "GET", id, "", "", 200);
    assert_eq!(fetched["thread"]["model"], "gpt-6.3-astra");
    for t in [store.get_thread(id).unwrap(), store.list_threads().unwrap().into_iter().find(|t| t.id == id).unwrap()] {
        assert_eq!((t.provider.as_str(), t.model.as_str()), ("codex", "gpt-6.3-astra"));
    }
    for invalid in [json!({"model":""}), json!({"provider":"agy"}), json!({"provider":"bad"}),
                    json!({"model":"gemini-4-neon"}), json!({"model":"gpt invalid"}), json!({"model":"gpt-nonexistent-999"})] {
        patch(invalid, 400);
    }
    let path = store.threads_dir().join("investigation.preferences");
    let before = std::fs::read(&path).unwrap();
    let mut rename = claude.clone();
    rename["title"] = json!("Qwen benchmark");
    assert_eq!(patch(rename, 409)["error"]["code"], "claude_ml_context_excluded");
    let profile = |flag| {
        let body = json!({"bindings":{"ml_claude_excluded":flag}});
        request(root, "PATCH", id, "profile", &body.to_string(), 200)
    };
    profile(true);
    assert_eq!(patch(claude.clone(), 409)["error"]["code"], "claude_ml_context_excluded");
    profile(false);
    let inbox = crate::wake_inbox::WakeInbox::open(root).unwrap();
    assert!(inbox.push_account_batch(
        &crate::storage::nonce().unwrap(), id, "2026-12-12T00:00:00Z",
        vec![json!({"account":"example","source":"x_watch","source_kind":"github_atom",
                    "id":"a1","title":"New embeddings","url":null})],
    ));
    assert_eq!(patch(claude.clone(), 409)["error"]["code"], "claude_ml_context_excluded");
    inbox.mark_applied_to_prompt(&inbox.pending_for_prompt(id).iter().map(|w| w.sequence).collect());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    patch(claude.clone(), 200);
    patch(json!({"provider":"codex","model":"gpt-6.3-astra"}), 200);
    store.append_message(id, NewMessage {
        id: None, role: "user".into(), content: "Review the Qwen embeddings".into(),
        finish_reason: None, partial: false,
    }, Utc::now()).unwrap();
    assert_eq!(patch(claude, 409)["error"]["code"], "claude_ml_context_excluded");
    assert_eq!(std::fs::read(path).unwrap(), before);
}

fn seed_routes(store: &ThreadStore) {
    store.registry.ingest_catalog([
        ("claudeAgent", "claude-opus-5-5", Default::default()),
        ("codex", "gpt-6.3-astra", Default::default()),
        ("antigravity", "gemini-helium", Default::default()),
    ], Utc::now()).unwrap();
}

#[test]
fn main_model_guards_leave_preferences_untouched() {
    use crate::threads::{NewThread, NewMessage};
    use crate::wake_inbox::{DelegateBatch, WakeInbox};
    for case in ["bookmark", "metadata", "batch", "rename", "project", "lead"] {
        let dir = TempDir::new(case);
        let root = dir.path();
        let store = ThreadStore::open(root).unwrap();
        seed_routes(&store);
        let id = "links";
        store.create_thread(NewThread {
            id: Some(id.into()), title: "Links".into(), provider: "agy".into(),
            model: "gemini-helium".into(), project_id: (case == "project").then(|| "qwen".into()),
        }, Utc::now()).unwrap();
        let patch = |data: Value, status| request(root, "PATCH", id, "", &data.to_string(), status);
        let mut change = json!({"provider":"claude","model":"claude-opus-5-5"});
        patch(json!({"pinned":true}), 200);
        match case {
            "rename" => {
                patch(change, 200);
                change = json!({"title":"Qwen benchmark"});
            }
            "bookmark" | "metadata" => {
                let (msg, _) = store.append_message_with_metadata(id, NewMessage {
                    id: None, role: "user".into(), content: "Read notes".into(),
                    finish_reason: None, partial: false,
                }, (case == "metadata").then(|| json!({"tool_output":"Qwen embeddings"})), Utc::now()).unwrap();
                if case == "bookmark" {
                    store.clear_with_handoff(id, &msg.id, "Routine notes", Utc::now()).unwrap();
                    request(root, "POST", id, "bookmark", r#"{"summary":"Qwen embeddings"}"#, 200);
                }
            }
            "batch" => {
                let inbox = WakeInbox::open(root).unwrap();
                let group = DelegateBatch::from_fields(Some("group".into()), Some(2)).unwrap().unwrap();
                inbox.register_batch_member(id, &group, "run", || Ok::<_, ()>(())).unwrap();
                inbox.complete_delegate(id, "run", json!({"result":"Qwen embeddings"}), "now".into()).unwrap();
                assert!(inbox.pending_for_prompt(id).is_empty());
            }
            "lead" => std::fs::write(root.join("projects.json"),
                json!([{"id":"demo","orchestrator_thread_id":id,"target":{"provider":"codex"}}]).to_string()).unwrap(),
            _ => {}
        }
        let path = store.threads_dir().join("links.preferences");
        let before = std::fs::read(&path).unwrap();
        if case == "lead" {
            assert_eq!(patch(change, 400)["error"]["code"], "invalid_request");
        } else {
            assert_eq!(patch(change, 409)["error"]["code"], "claude_ml_context_excluded", "{case}");
        }
        assert_eq!(std::fs::read(path).unwrap(), before, "{case}");
    }
}

fn request_with_policy(
    root: &Path,
    policy: Option<&Path>,
    method: &str,
    path: &str,
    body: &str,
    status: u16,
) -> Value {
    let mut svc = SessionService::with_optional_runner(ThreadStore::open(root).unwrap(), None);
    if let Some(p) = policy {
        svc.managed_policy_path = p.to_path_buf();
    }
    let token = "a".repeat(32);
    let auth = BearerToken::new(&token).unwrap();
    let raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let empty = json!({});
    let snap = Snapshot { status: &empty.clone().into(), providers: &empty };
    let r = route_with_sessions(raw.as_bytes(), &snap, Some(&svc), Some(&auth), Utc::now());
    assert_eq!(r.status, status, "{method} {path} {body}: {}", String::from_utf8_lossy(&r.body));
    serde_json::from_slice(&r.body).unwrap()
}

#[test]
fn permission_ceiling_patch_roundtrip_validation_and_policy_ceiling() {
    use crate::threads::NewThread;
    let dir = TempDir::new("perm-ceiling");
    let root = dir.path();
    let store = ThreadStore::open(root).unwrap();
    let id = "link-investigation-triage";
    store.create_thread(NewThread {
        id: Some(id.into()), title: "Links".into(), provider: "agy".into(),
        model: "gemini-helium".into(), project_id: None,
    }, Utc::now()).unwrap();

    let missing_policy = root.join("no-policy.json");
    let req = |policy: Option<&Path>, method: &str, path: &str, body: &str, status: u16| {
        request_with_policy(root, policy.or(Some(missing_policy.as_path())), method, path, body, status)
    };
    let get_one = req(None, "GET", &format!("/v1/threads/{id}"), "", 200);
    assert_eq!(get_one["thread"]["permission_ceiling"], "supervised");
    assert_eq!(get_one["thread"]["permission_ceiling_user_selected"], false);
    let listed = req(None, "GET", "/v1/threads", "", 200);
    assert_eq!(
        listed["threads"].as_array().unwrap().iter().find(|t| t["id"] == id).unwrap()["permission_ceiling"],
        "supervised"
    );
    // Both lists carry the flag, so a client can tell the default from a chosen limit.
    let selected = |view: &str, expected: bool| {
        let rows = req(None, "GET", &format!("/v1/threads{view}"), "", 200);
        let row = rows["threads"].as_array().unwrap().iter().find(|t| t["id"] == id).unwrap().clone();
        assert_eq!(row["permission_ceiling_user_selected"], expected, "{view}");
    };
    selected("", false);
    selected("?view=summary", false);
    let summary = req(None, "GET", "/v1/threads?view=summary", "", 200);
    assert_eq!(
        summary["threads"].as_array().unwrap().iter().find(|t| t["id"] == id).unwrap()["permission_ceiling"],
        "supervised"
    );

    for mode in ["read_only", "auto_accept_edits", "auto", "full_access", "supervised"] {
        let patched = req(
            None,
            "PATCH",
            &format!("/v1/threads/{id}"),
            &json!({"permission_ceiling": mode}).to_string(),
            200,
        );
        assert_eq!(patched["thread"]["permission_ceiling"], mode);
        assert_eq!(patched["thread"]["permission_ceiling_user_selected"], true, "{mode}");
        selected("", true);
        selected("?view=summary", true);
        assert_eq!(store.permission_ceiling(id).unwrap(), mode);
        let fetched = req(None, "GET", &format!("/v1/threads/{id}"), "", 200);
        assert_eq!(fetched["thread"]["permission_ceiling"], mode);
        assert_eq!(fetched["thread"]["permission_ceiling_user_selected"], true, "{mode}");
    }

    // Invalid ceiling returns 400 invalid_permission_ceiling and leaves persisted state intact.
    for bad in ["", "bogus", "bypass"] {
        let err = req(
            None,
            "PATCH",
            &format!("/v1/threads/{id}"),
            &json!({"permission_ceiling": bad}).to_string(),
            400,
        );
        assert_eq!(err["error"]["code"], "invalid_permission_ceiling");
        assert_eq!(store.permission_ceiling(id).unwrap(), "supervised");
    }

    // Managed policy ceiling enforces 403 runtime_mode_ceiling_exceeded fail-closed.
    let policy_path = root.join("managed-policy.json");
    std::fs::write(&policy_path, json!({
        "schema_version": 1,
        "organization": "Example",
        "limits": { "max_runtime_mode": "auto-accept-edits" }
    }).to_string()).unwrap();
    for forbidden in ["auto", "full_access"] {
        let err = req(
            Some(&policy_path),
            "PATCH",
            &format!("/v1/threads/{id}"),
            &json!({"permission_ceiling": forbidden}).to_string(),
            403,
        );
        assert_eq!(err["error"]["code"], "runtime_mode_ceiling_exceeded");
        assert_eq!(store.permission_ceiling(id).unwrap(), "supervised");
    }
    let allowed = req(
        Some(&policy_path),
        "PATCH",
        &format!("/v1/threads/{id}"),
        &json!({"permission_ceiling": "auto_accept_edits"}).to_string(),
        200,
    );
    assert_eq!(allowed["thread"]["permission_ceiling"], "auto_accept_edits");
    assert_eq!(store.permission_ceiling(id).unwrap(), "auto_accept_edits");

    // T3 external threads cannot update permission_ceiling.
    let t3_err = req(
        None,
        "PATCH",
        "/v1/threads/t3%3Aext-chat",
        &json!({"permission_ceiling": "full_access"}).to_string(),
        400,
    );
    assert_eq!(t3_err["error"]["code"], "invalid_request");

    // Corrupt managed policy file fails closed with 503 managed_policy_unavailable.
    let corrupt_policy = root.join("corrupt-policy.json");
    std::fs::write(&corrupt_policy, b"{not valid json").unwrap();
    let err = req(
        Some(&corrupt_policy),
        "PATCH",
        &format!("/v1/threads/{id}"),
        &json!({"permission_ceiling": "full_access"}).to_string(),
        503,
    );
    assert_eq!(err["error"]["code"], crate::managed::UNAVAILABLE);
    assert_eq!(store.permission_ceiling(id).unwrap(), "auto_accept_edits");
}

#[test]
fn permission_ceiling_sidecar_fails_closed_and_invalidates_listing_cache() {
    use crate::{runner::PermissionMode, storage::tests::RedirectGuard, threads::NewThread};
    let dir = TempDir::new("perm-ceiling-fail-closed");
    let root = dir.path();
    let store = ThreadStore::open(root).unwrap();
    let id = "ceiling-cache";
    store
        .create_thread(
            NewThread {
                id: Some(id.into()),
                title: "Cache".into(),
                provider: "agy".into(),
                model: "gemini-helium".into(),
                project_id: None,
            },
            Utc::now(),
        )
        .unwrap();
    let sidecar = root
        .join("sessions")
        .join("permission-ceilings")
        .join(format!("{id}.json"));
    let stored = || serde_json::from_slice::<Value>(&std::fs::read(&sidecar).unwrap()).unwrap();
    // Older daemons reject unknown keys, so the flag is written only when it is needed.
    assert_eq!(stored(), json!({"schema_version": 1, "permission_ceiling": "supervised"}));
    store.set_permission_ceiling(id, PermissionMode::Auto).unwrap();
    assert_eq!(stored(), json!({"schema_version": 1, "permission_ceiling": "auto"}));
    store.set_permission_ceiling(id, PermissionMode::Supervised).unwrap();
    assert_eq!(
        stored(),
        json!({"schema_version": 1, "permission_ceiling": "supervised", "user_selected": true})
    );
    let listed_ceiling = || {
        store
            .list_threads()
            .unwrap()
            .into_iter()
            .find(|t| t.id == id)
            .unwrap()
            .permission_ceiling
            .unwrap()
            .to_string()
    };
    let summary_ceiling = || {
        store
            .list_summaries(None, None)
            .unwrap()
            .into_iter()
            .find(|t| t.id == id)
            .unwrap()
            .permission_ceiling
            .unwrap()
            .to_string()
    };

    // Warm ListingCache with initial "supervised".
    assert_eq!(listed_ceiling(), "supervised");
    assert_eq!(summary_ceiling(), "supervised");

    // 1. Corrupt sidecar invalidates ListingCache and fails closed to "read_only".
    std::fs::write(&sidecar, br#"{"schema_version":1,"permission_ceiling":"full"}"#).unwrap();
    let invalid = store.get_thread(id).unwrap().permission_ceiling.unwrap();
    assert_eq!(&*invalid, "read_only");
    assert!(!invalid.permission_ceiling_user_selected);
    std::fs::write(&sidecar, b"{corrupt").unwrap();
    assert_eq!(listed_ceiling(), "read_only");
    assert_eq!(summary_ceiling(), "read_only");
    assert_eq!(store.get_thread(id).unwrap().permission_ceiling.as_deref(), Some("read_only"));
    assert!(store.permission_ceiling(id).is_err());

    // 2. Updating sidecar invalidates ListingCache to the new ceiling.
    store.set_permission_ceiling(id, PermissionMode::FullAccess).unwrap();
    assert_eq!(listed_ceiling(), "full_access");
    assert_eq!(summary_ceiling(), "full_access");

    // 3. Missing sidecar invalidates ListingCache and fails closed to "read_only".
    std::fs::remove_file(&sidecar).unwrap();
    assert_eq!(listed_ceiling(), "read_only");
    assert_eq!(summary_ceiling(), "read_only");
    assert!(store.permission_ceiling(id).is_err());

    // 4. Symlinked / redirected sidecar invalidates ListingCache and fails closed to "read_only".
    store.set_permission_ceiling(id, PermissionMode::AutoAcceptEdits).unwrap();
    assert_eq!(summary_ceiling(), "auto_accept_edits");
    std::fs::remove_file(&sidecar).unwrap();
    let target = TempDir::new("perm-ceiling-redir-target");
    let _guard = RedirectGuard::new(sidecar.clone(), target.path());
    assert_eq!(listed_ceiling(), "read_only");
    assert_eq!(summary_ceiling(), "read_only");
    assert_eq!(store.get_thread(id).unwrap().permission_ceiling.as_deref(), Some("read_only"));
    assert!(store.permission_ceiling(id).is_err());
}

#[test]
fn mixed_metadata_and_failing_ceiling_patch_is_atomic() {
    use crate::threads::{NewThread, ThreadPatch};
    let dir = TempDir::new("mixed-patch-atomic");
    let root = dir.path();
    let mut store = ThreadStore::open(root).unwrap();
    let id = "atomic-chat";
    store
        .create_thread(
            NewThread {
                id: Some(id.into()),
                title: "Original".into(),
                provider: "agy".into(),
                model: "gemini-helium".into(),
                project_id: None,
            },
            Utc::now(),
        )
        .unwrap();
    let missing_policy = root.join("no-policy.json");
    request_with_policy(
        root,
        Some(&missing_policy),
        "PATCH",
        &format!("/v1/threads/{id}"),
        &json!({"pinned": true}).to_string(),
        200,
    );
    let prefs_path = store.threads_dir().join(format!("{id}.preferences"));
    let prefs_before = std::fs::read(&prefs_path).unwrap();

    // 1. Failing ceiling write leaves preferences untouched (directory at sidecar fails atomic rename on both Linux and Windows).
    let sidecar = root
        .join("sessions")
        .join("permission-ceilings")
        .join(format!("{id}.json"));
    std::fs::remove_file(&sidecar).unwrap();
    std::fs::create_dir(&sidecar).unwrap();
    request_with_policy(
        root,
        Some(&missing_policy),
        "PATCH",
        &format!("/v1/threads/{id}"),
        &json!({"title": "Half Applied", "starred": true, "permission_ceiling": "full_access"})
            .to_string(),
        500,
    );
    assert_eq!(std::fs::read(&prefs_path).unwrap(), prefs_before);
    let unchanged = store.get_thread(id).unwrap();
    assert_eq!(unchanged.title, "Original");
    assert!(!unchanged.starred);
    std::fs::remove_dir(&sidecar).unwrap();

    // 2. A failed preference commit must leave the supervised sidecar untouched.
    store
        .set_permission_ceiling(id, crate::runner::PermissionMode::Supervised)
        .unwrap();
    // A rewrite followed by rollback would restore the bytes but replace this timestamp.
    std::fs::File::options()
        .write(true)
        .open(&sidecar)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();
    let modified = || std::fs::metadata(&sidecar).unwrap().modified().unwrap();
    let untouched = modified();
    let ceiling_before = std::fs::read(&sidecar).unwrap();
    store.fail_preferences_write = true;
    let prefs_err = store
        .patch_thread(
            id,
            ThreadPatch {
                starred: Some(true),
                permission_ceiling: Some("full_access".into()),
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
    assert!(
        prefs_err.contains("injected preferences write failure"),
        "expected preferences write error, got: {prefs_err}"
    );
    assert!(
        !prefs_err.contains("rollback failed"),
        "unexpected rollback failure: {prefs_err}"
    );
    assert_eq!(modified(), untouched);
    assert_eq!(std::fs::read(&sidecar).unwrap(), ceiling_before);
    assert_eq!(store.permission_ceiling(id).unwrap(), "supervised");
    assert_eq!(std::fs::read(&prefs_path).unwrap(), prefs_before);
    assert!(!store.get_thread(id).unwrap().starred);
    store.fail_preferences_write = false;

    // 3. A failed ceiling write on a combined archive+ceiling PATCH must not archive task memory.
    let memory = crate::project_memory::Store::new(dir.path());
    crate::project_memory::routine::Capture::parse(
        Some(dir.path()),
        "for this task, i prefer concise",
        Some("demo"),
        Some(id),
    )
    .unwrap()
    .save(1_700_000_000_000, None)
    .unwrap();
    std::fs::remove_file(&sidecar).unwrap();
    std::fs::create_dir(&sidecar).unwrap();
    let archive_err = store
        .patch_thread(
            id,
            ThreadPatch {
                archived: Some(true),
                permission_ceiling: Some("full_access".into()),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(!archive_err.to_string().is_empty());
    assert!(!store.get_thread(id).unwrap().archived);
    let routines = memory.routines(Some("demo"), Some(id), false, "").unwrap();
    assert_eq!(routines.len(), 1);
    assert_eq!(routines[0]["status"], "active");
    std::fs::remove_dir(&sidecar).unwrap();

    // 4. A failed archive_task commit must roll back both permission_ceiling and archived preference.
    store
        .set_permission_ceiling(id, crate::runner::PermissionMode::Supervised)
        .unwrap();
    let wal_blocker = dir.path().join("index").join("docs.sqlite3-wal");
    std::fs::create_dir(&wal_blocker).unwrap();
    let task_archive_err = store
        .patch_thread(
            id,
            ThreadPatch {
                archived: Some(true),
                permission_ceiling: Some("full_access".into()),
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
    assert!(
        task_archive_err.contains("task archive unavailable"),
        "expected task archive error, got: {task_archive_err}"
    );
    assert_eq!(store.permission_ceiling(id).unwrap(), "supervised");
    assert!(!store.get_thread(id).unwrap().archived);
    std::fs::remove_dir(&wal_blocker).unwrap();

    // 5. Fault-injected ceiling write failure must roll back preferences even if ceiling rollback also fails.
    for fail_rollback in [false, true] {
        store.fail_ceiling = (true, fail_rollback);
        let err = store
            .patch_thread(
                id,
                ThreadPatch {
                    starred: Some(true),
                    permission_ceiling: Some("full_access".into()),
                    ..Default::default()
                },
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("injected ceiling write failure"), "got: {err}");
        assert_eq!(
            err.contains("permission ceiling rollback failed"),
            fail_rollback,
            "got: {err}"
        );
        assert!(!store.get_thread(id).unwrap().starred);
        assert_eq!(store.permission_ceiling(id).unwrap(), "supervised");
    }
    store.fail_ceiling = (false, false);
}
