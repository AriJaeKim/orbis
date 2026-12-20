use super::*;
use crate::threads::{NewMessage, NewThread};

#[test]
#[ignore = "local timing fixture with 24 transcripts and a WAL writer"]
fn hotpath_wal() {
    let dir = crate::storage::tests::temp_root("rag-hotpath");
    let db = dir.join("symbols.sqlite3");
    crate::rag_sqlite::tests::build_realistic_symbols_db(&db, 10_000, &dir);
    let writer = rusqlite::Connection::open(&db).unwrap();
    writer
        .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE live(n); INSERT INTO live VALUES(1)")
        .unwrap();
    let store = ThreadStore::open(&dir).unwrap();
    let now = chrono::Utc::now();
    for i in 0..24 {
        let id = format!("bench-{i}");
        store
            .create_thread(
                NewThread {
                    id: Some(id.clone()),
                    title: format!("Budget review {i}"),
                    provider: "codex".into(),
                    model: "m".into(),
                    project_id: Some("demo-repo".into()),
                },
                now,
            )
            .unwrap();
        store
            .append_message(
                &id,
                NewMessage {
                    id: Some("first".into()),
                    role: "user".into(),
                    content: format!(
                        "enforce_token_budget {i} {}",
                        "reviewed the context ceiling and handler changes in this module. "
                            .repeat(8)
                    ),
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();
        let path = store.threads_dir().join(format!("{id}.messages.jsonl"));
        let line = std::fs::read_to_string(&path).unwrap();
        let log: String = (0..40)
            .map(|j| line.replace("first", &format!("message-{j}")))
            .collect();
        std::fs::write(path, log).unwrap();
        let meta = store.threads_dir().join(format!("{id}.json"));
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&meta).unwrap()).unwrap();
        record["message_count"] = 40.into();
        std::fs::write(meta, serde_json::to_vec(&record).unwrap()).unwrap();
        assert_eq!(store.get_thread(&id).unwrap().messages.len(), 40);
    }
    let retriever = CompositeLocalRagRetriever::new()
        .with_thread_state_dir(&dir)
        .with_rag_backend(Arc::new(crate::live_routes::LocalRagBackend::new(&db)));
    let measure = || {
        let start = Instant::now();
        let result = retriever.retrieve(
            RagEngineKind::Hybrid,
            "enforce_token_budget",
            Some("demo-repo"),
            16,
            false,
            Duration::from_secs(10),
        );
        let elapsed = start.elapsed();
        let RagRetrievalOutcome::Hits(hits) = result else {
            panic!("no results")
        };
        assert!(hits.iter().any(|h| h.source == "thread_rag"));
        assert!(hits.iter().any(|h| h.source == "demo-repo"));
        (elapsed, hits)
    };
    let (cold, expected) = measure();
    let store = retriever.store.get().unwrap();
    let parsed = store.search_parse_count();
    assert_eq!(parsed, 960);
    let mut samples = Vec::new();
    for _ in 0..11 {
        let (elapsed, hits) = measure();
        assert_eq!(hits, expected);
        samples.push(elapsed);
    }
    assert_eq!(store.search_parse_count(), parsed);
    samples.sort();
    eprintln!(
        "cold={cold:?} warm_median={:?} samples={samples:?} hits={}",
        samples[5],
        expected.len()
    );
    drop(retriever);
    drop(writer);
    let _ = std::fs::remove_dir_all(dir);
}
