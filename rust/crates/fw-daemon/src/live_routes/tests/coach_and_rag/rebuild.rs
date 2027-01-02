use super::*;

#[test]
fn rag_rebuild_authenticates_and_replaces_only_search_rows() {
    const URL: &str = "/v1/rag/rebuild";
    const TEST_TIMEOUT: Duration = Duration::from_secs(5);
    const POLL_INTERVAL: Duration = Duration::from_millis(10);
    let root = crate::storage::tests::temp_root("rag-rebuild");
    let path = root.join("symbols.sqlite3");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE symbols(id INTEGER PRIMARY KEY,name_words,alias_words,signature,decorators,doc_summary,file);
        INSERT INTO symbols VALUES(42,'needle','alias','fn','attr','summary','example.rs');
        CREATE VIRTUAL TABLE symbols_fts USING fts5(name,signature,doc_summary,path);
        INSERT INTO symbols_fts(name) VALUES('obsolete');").unwrap();
    let services = LiveServices::new().with_daemon_dir(&root).with_rag(Arc::new(LocalRagBackend::new(&path)));
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let route = |raw: Vec<u8>| {
        route_with_live_services(&raw, &snap, Some(&services), Some(&token), Utc::now())
    };
    assert_eq!(route(http_post(URL, b"{}", "")).status, 401);
    crate::estop::engage(&root, None, Utc::now()).unwrap();
    let stopped = route(http_post(URL, b"{}", &auth_hdr()));
    assert_eq!(stopped.status, 503);
    assert_eq!(serde_json::from_slice::<Value>(&stopped.body).unwrap()["error"]["code"], crate::estop::BLOCKED);
    assert_eq!(route(http_get(URL, &auth_hdr())).status, 200);
    crate::estop::clear(&root).unwrap();
    assert_eq!(
        route(http_post(URL, br#"{"path":"other"}"#, &auth_hdr())).status,
        400
    );
    let status = || {
        let resp = route(http_get("/v1/rag/rebuild", &auth_hdr()));
        assert_eq!(resp.status, 200);
        serde_json::from_slice::<Value>(&resp.body).unwrap()
    };
    assert_eq!(status()["state"], "idle");
    let run = || {
        let resp = route(http_post(URL, b"{}", &auth_hdr()));
        assert_eq!(resp.status, 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&resp.body).unwrap()["state"],
            "running"
        );
        let start = Instant::now();
        loop {
            let current = status();
            if current["state"] != "running" {
                break current;
            }
            assert!(start.elapsed() < TEST_TIMEOUT);
            std::thread::sleep(POLL_INTERVAL);
        }
    };
    let result = run();
    assert_eq!(result["state"], "complete", "{result}");
    assert_eq!(result["symbols"], 1);
    let hits = || {
        db.query_row(
            "SELECT rowid FROM symbols_fts WHERE symbols_fts MATCH 'alias'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    assert_eq!(hits(), 42);
    db.execute("DELETE FROM symbols", []).unwrap();
    assert_eq!(run()["error"], "empty_symbol_inventory");
    assert_eq!(hits(), 42, "failed rebuild rolls back");
}
