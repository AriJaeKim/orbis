use super::*;
use crate::runner::StubAgentRunner;
use crate::threads::ThreadStore;

#[test]
fn patch_accepts_unchanged_legacy_full_path_workspace_and_canonical_roots() {
    let temp = crate::storage::tests::TempDir::new("projects-patch-ws");
    let root = temp.path();
    let allowed_dir = root.join("claude-usage-watch");
    let other_allowed = root.join("orbis");
    let forbidden_dir = root.join("outside");
    for dir in [&allowed_dir, &other_allowed, &forbidden_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let legacy_path = allowed_dir.to_string_lossy().replace('\\', "/");
    let other_full_path = other_allowed.to_string_lossy().replace('\\', "/");
    let forbidden_path = forbidden_dir.to_string_lossy().replace('\\', "/");

    let mut roots = WorkspaceRoots::new();
    roots.insert("claude-usage-watch", allowed_dir.clone());
    roots.insert("orbis", other_allowed.clone());

    let docs = DesignDocStore::new(root);
    let svc = SessionService::new(
        ThreadStore::open(root).unwrap(),
        std::sync::Arc::new(StubAgentRunner::default()),
    );
    std::fs::write(
        root.join("projects.json"),
        json!([{
            "id": "cuw",
            "name": "Claude Usage Watch",
            "workspace": legacy_path,
            "priority": 2,
            "revision": 1,
            "docs": [], "timeline": [], "queue": [], "rules": [], "threads": [], "prompts": []
        }])
        .to_string(),
    )
    .unwrap();

    let call = |method: &'static str, res: Resource<'_>, payload: Value| {
        let body = serde_json::to_string(&payload).unwrap();
        let raw = format!(
            "{method} /v1/projects HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let head = parse_head(raw.as_bytes()).unwrap();
        respond(
            res,
            &head,
            Some(&docs),
            Some(&svc),
            Some(&roots),
            Some(root),
            Utc::now(),
            None,
        )
    };

    // 1. Unrelated metadata/provider PATCH without `workspace` succeeds with legacy full path.
    let r1 = call(
        "PATCH",
        Resource::Project("cuw"),
        json!({"providers": ["claude", "codex"]}),
    );
    assert_eq!(r1.status, 200, "{}", String::from_utf8_lossy(&r1.body));
    let j1: Value = serde_json::from_slice(&r1.body).unwrap();
    assert_eq!(j1["project"]["providers"], json!(["claude", "codex"]));
    assert_eq!(j1["project"]["workspace"], json!(legacy_path));

    // 2. Echoing the unchanged legacy workspace alongside priority update succeeds.
    let r2 = call(
        "PATCH",
        Resource::Project("cuw"),
        json!({"workspace": legacy_path, "priority": 5}),
    );
    assert_eq!(r2.status, 200, "{}", String::from_utf8_lossy(&r2.body));

    // 3. Changing workspace to a full path that canonicalizes to another allowed root succeeds.
    let r3 = call(
        "PATCH",
        Resource::Project("cuw"),
        json!({"workspace": other_full_path}),
    );
    assert_eq!(r3.status, 200, "{}", String::from_utf8_lossy(&r3.body));

    // 4. Changing workspace to an unallowed full path is still rejected with 403 workspace_denied.
    let r4 = call(
        "PATCH",
        Resource::Project("cuw"),
        json!({"workspace": forbidden_path}),
    );
    assert_eq!(r4.status, 403, "{}", String::from_utf8_lossy(&r4.body));
    let j4: Value = serde_json::from_slice(&r4.body).unwrap();
    assert_eq!(j4["error"]["code"], "workspace_denied");

    // 5. POST with an unallowed full path is still rejected with 403 workspace_denied.
    let r5 = call(
        "POST",
        Resource::Projects,
        json!({"id": "bad", "name": "Bad", "workspace": forbidden_path}),
    );
    assert_eq!(r5.status, 403, "{}", String::from_utf8_lossy(&r5.body));

    // 6. Unrelated PATCH still succeeds even when the existing legacy workspace is not in roots.
    let mut rows = read_projects(&root.join("projects.json")).unwrap();
    rows[0]["workspace"] = json!("C:/nonexistent/legacy-path");
    std::fs::write(
        root.join("projects.json"),
        serde_json::to_vec(&rows).unwrap(),
    )
    .unwrap();
    let r6 = call("PATCH", Resource::Project("cuw"), json!({"priority": 9}));
    assert_eq!(r6.status, 200, "{}", String::from_utf8_lossy(&r6.body));

    // 7. File-policy blocked allowed root is rejected when explicitly changing workspace to it.
    std::fs::write(
        root.join("file-policy.json"),
        json!({"allowed_roots": [], "blocked_paths": [other_allowed], "blocked_globs": []})
            .to_string(),
    )
    .unwrap();
    let r7 = call(
        "PATCH",
        Resource::Project("cuw"),
        json!({"workspace": other_full_path}),
    );
    assert_eq!(r7.status, 403, "{}", String::from_utf8_lossy(&r7.body));
}

#[test]
fn workspace_allowed_rejects_traversal_unc_redirect_and_untrimmed_paths() {
    let temp = crate::storage::tests::TempDir::new("projects-ws-hardening");
    let root = temp.path();
    let allowed_dir = root.join("orbis");
    let forbidden_dir = root.join("forbidden_dir");
    std::fs::create_dir_all(&allowed_dir).unwrap();
    std::fs::create_dir_all(&forbidden_dir).unwrap();

    let redirect_path = root.join("orbis-link");
    let _redirect = crate::storage::tests::RedirectGuard::new(redirect_path.clone(), &allowed_dir);

    let mut roots = WorkspaceRoots::new();
    roots.insert("orbis", allowed_dir.clone());
    let policy = fw_core::file_policy::FilePolicy::default();

    let allowed_str = allowed_dir.to_string_lossy().replace('\\', "/");
    let root_str = root.to_string_lossy().replace('\\', "/");
    assert!(workspace_allowed(Some(&roots), &policy, "orbis"));
    assert!(workspace_allowed(Some(&roots), &policy, &allowed_str));

    // Traversal (`forbidden_dir/../orbis` and `./` segments) rejected before filesystem probe.
    let traversal = format!("{root_str}/forbidden_dir/../orbis");
    assert!(!workspace_allowed(Some(&roots), &policy, &traversal));
    let curdir = format!("{root_str}/./orbis");
    assert!(!workspace_allowed(Some(&roots), &policy, &curdir));

    // UNC paths rejected without touching the network/filesystem.
    assert!(!workspace_allowed(
        Some(&roots),
        &policy,
        r"\\host\share\dir"
    ));
    assert!(!workspace_allowed(
        Some(&roots),
        &policy,
        "//host/share/dir"
    ));

    // Symlink/junction pointing to an allowed root is rejected.
    let redirect_str = redirect_path.to_string_lossy().replace('\\', "/");
    assert!(!workspace_allowed(Some(&roots), &policy, &redirect_str));

    // Untrimmed whitespace and control characters are rejected.
    assert!(!workspace_allowed(
        Some(&roots),
        &policy,
        &format!(" {allowed_str}")
    ));
    assert!(!workspace_allowed(
        Some(&roots),
        &policy,
        &format!("{allowed_str} ")
    ));
    assert!(!workspace_allowed(Some(&roots), &policy, " orbis "));
    assert!(!workspace_allowed(
        Some(&roots),
        &policy,
        &format!("{allowed_str}\0")
    ));
}

/// One request against a registry whose only row needs no backfill.
fn registry_call(root: &Path, method: &str, res: Resource<'_>, payload: &str) -> Response {
    let docs = DesignDocStore::new(root);
    let svc = SessionService::new(
        ThreadStore::open(root).unwrap(),
        std::sync::Arc::new(StubAgentRunner::default()),
    );
    let raw = format!(
        "{method} /v1/projects HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    let head = parse_head(raw.as_bytes()).unwrap();
    respond(
        res,
        &head,
        Some(&docs),
        Some(&svc),
        None,
        Some(root),
        Utc::now(),
        None,
    )
}

fn seed_registry(root: &Path) {
    let rows = json!([{
        "id": "cuw", "name": "Claude Usage Watch", "workspace": "cuw", "priority": 2,
        "revision": 1, "orchestrator_thread_id": "proj_cuw",
        "docs": [], "timeline": [], "queue": [], "rules": [], "threads": [], "prompts": []
    }]);
    std::fs::write(root.join("projects.json"), rows.to_string()).unwrap();
}

#[test]
fn reads_complete_while_a_mutation_holds_the_write_lock() {
    const LIMIT: Duration = Duration::from_secs(20);
    let temp = crate::storage::tests::TempDir::new("projects-read-lock");
    let root = temp.path();
    seed_registry(root);
    let held = lock_write();
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel();
        scope.spawn(move || {
            for res in [Resource::Projects, Resource::Project("cuw")] {
                let _ = tx.send(registry_call(root, "GET", res, "").status);
            }
        });
        let seen = [rx.recv_timeout(LIMIT), rx.recv_timeout(LIMIT)];
        // Release first, so a blocked reader fails the assertion and not the join.
        drop(held);
        assert_eq!(seen, [Ok(200), Ok(200)]);
    });
}

#[test]
fn a_writer_that_panicked_does_not_block_later_mutations() {
    let temp = crate::storage::tests::TempDir::new("projects-poisoned-lock");
    let root = temp.path();
    seed_registry(root);
    let panicked = std::thread::spawn(|| {
        let _guard = lock_write();
        panic!("a writer stopped halfway");
    });
    assert!(panicked.join().is_err());
    let patched = registry_call(root, "PATCH", Resource::Project("cuw"), r#"{"priority":7}"#);
    assert_eq!(
        patched.status,
        200,
        "{}",
        String::from_utf8_lossy(&patched.body)
    );
    assert!(!WRITE.is_poisoned());
    let read = registry_call(root, "GET", Resource::Projects, "");
    assert_eq!(read.status, 200);
    assert_eq!(
        read_projects(&root.join("projects.json")).unwrap()[0]["priority"],
        7
    );
}
