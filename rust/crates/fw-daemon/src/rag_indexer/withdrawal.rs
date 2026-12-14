use super::{tests::AutoFixture, *};
use crate::{
    dynamic_rag::{
        CompositeLocalRagRetriever, RagEngineKind, RagRetrievalOutcome, RagRetriever,
        RagVectorProvider, VectorSearch,
    },
    live_routes::{LocalRagBackend, RagBackend},
    rag_collections::put_for_test,
    rag_vector_provider::{
        CompactCollectionVectorProvider, EmbedError, QueryEmbedder, QueryEmbedding,
    },
};
use rusqlite::Connection;

const TERM: &str = "quartzmanual";
const VECTOR: [f32; 4] = [1., 0., 0., 0.];

struct Embed;
impl QueryEmbedder for Embed {
    fn embed(&self, _: &str, _: Duration) -> Result<QueryEmbedding, EmbedError> {
        Ok(QueryEmbedding {
            scope: "model".into(),
            vector: VECTOR.to_vec(),
        })
    }
}

fn indexed() -> AutoFixture {
    let fx = AutoFixture::new("withdrawal");
    fs::write(fx.root.join("guide.md"), format!("# {TERM}")).unwrap();
    fx.store
        .replace_sources(vec![fx.root.display().to_string()], vec![], 1)
        .unwrap();
    // The external doc producer supplies the chunk inventory, sync builds symbols.
    let db = Connection::open(fx.path.with_file_name("docs.sqlite3")).unwrap();
    db.execute_batch("
        CREATE TABLE files(root TEXT, file TEXT, size INTEGER, chunk_count INTEGER);
        CREATE TABLE chunks(id INTEGER PRIMARY KEY, root TEXT, file TEXT, start_line INTEGER,
            end_line INTEGER, text TEXT, token_estimate INTEGER, embed_digest TEXT);
        CREATE VIRTUAL TABLE chunks_fts USING fts5(heading,body,path);
        INSERT INTO files VALUES ('demo','guide.md',20,1);
        INSERT INTO chunks VALUES (1,'demo','guide.md',1,1,'quartzmanual',5,'digest');
        INSERT INTO chunks_fts(rowid,heading,body,path) VALUES (1,'Guide','quartzmanual','guide.md');
    ").unwrap();
    let vectors = fx.path.with_file_name("vectors");
    for project in [None, Some("demo")] {
        put_for_test(&vectors, project, "docs", "model", "digest", &VECTOR);
    }
    sync(&fx.path, &fx.store, &fx.state).unwrap();
    fx
}

fn assert_rows(fx: &AutoFixture, expected: i64) {
    for (name, tables) in [
        ("symbols.sqlite3", &["files", "symbols", "symbols_fts"][..]),
        ("docs.sqlite3", &["files", "chunks", "chunks_fts"][..]),
        ("vectors/docs.vectors.sqlite3", &["vectors"][..]),
        (
            "vectors/projects/demo/docs.vectors.sqlite3",
            &["vectors"][..],
        ),
    ] {
        let db = Connection::open_with_flags(
            fx.path.parent().unwrap().join(name),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        for table in tables {
            let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
            assert_eq!(
                count(&format!("SELECT count(*) FROM {table}")),
                expected,
                "{name}/{table}"
            );
            if table.ends_with("_fts") {
                assert_eq!(
                    count(&format!(
                        "SELECT count(*) FROM {table} WHERE {table} MATCH 'quartzmanual'"
                    )),
                    expected
                );
            }
        }
    }
}

fn check_withdrawal(withdraw: impl FnOnce(&AutoFixture)) {
    let fx = indexed();
    let backend = Arc::new(LocalRagBackend::new(&fx.path));
    let provider = Arc::new(CompactCollectionVectorProvider::new(
        fx.path.with_file_name("vectors"),
        Arc::new(Embed),
        vec![fx.path.with_file_name("docs.sqlite3")],
    ));
    let hybrid = CompositeLocalRagRetriever::new()
        .with_rag_backend(backend.clone())
        .with_vectors(provider.clone())
        .with_vector_stage_timeout(Duration::from_secs(5));
    let check = |visible: bool| {
        let terms = [TERM.to_owned()];
        assert_eq!(
            !backend.search_local(&terms, None, 5).unwrap().is_empty(),
            visible
        );
        let probe = backend.probe(&terms);
        assert!(probe.available);
        assert_eq!(!probe.hits.is_empty(), visible);
        match provider.search(TERM, Some("demo"), false, 5) {
            VectorSearch::Verified { hits, stale: 0 } | VectorSearch::Hits(hits) => {
                assert_eq!(hits.len(), usize::from(visible))
            }
            _ => panic!("unexpected stale candidate or vector fallback"),
        }
        let RagRetrievalOutcome::Hits(hits) = hybrid.retrieve(
            RagEngineKind::Hybrid,
            TERM,
            Some("demo"),
            5,
            false,
            Duration::from_secs(5),
        ) else {
            panic!("hybrid unavailable")
        };
        assert_eq!(!hits.is_empty(), visible);
        assert_rows(&fx, i64::from(visible));
    };
    check(true);
    withdraw(&fx);
    check(false);
    // A later tick must not resurrect a removed root whose file still exists.
    sync(&fx.path, &fx.store, &fx.state).unwrap();
    assert_rows(&fx, 0);
}

#[test]
fn removing_source_purges_every_projection() {
    check_withdrawal(|fx| {
        fx.store.replace_sources(vec![], vec![], 2).unwrap();
        sync(&fx.path, &fx.store, &fx.state).unwrap();
        assert!(fx.root.join("guide.md").is_file());
    });
}

#[test]
fn deleting_file_purges_every_projection_on_auto_sync() {
    check_withdrawal(|fx| {
        fs::remove_file(fx.root.join("guide.md")).unwrap();
        auto_tick(&fx.state, &fx.path, &fx.store, &|| Some(20.));
        let deadline = Instant::now() + Duration::from_secs(10);
        while lock(&fx.state.0).running {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(report(&lock(&fx.state.0), &fx.state)["state"], "complete");
    });
}

#[test]
fn docs_only_sync_keeps_shared_digest_until_last_file_disappears() {
    let fx = indexed();
    let path = fx.path.with_file_name("docs.sqlite3");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "
        CREATE TABLE roots(name TEXT PRIMARY KEY, path TEXT);
        INSERT INTO files VALUES('demo','keep.txt',20,1);
        INSERT INTO chunks VALUES(2,'demo','keep.txt',1,1,'retained',5,'digest');
        INSERT INTO chunks_fts(rowid,heading,body,path) VALUES(2,'Keep','retained','keep.txt');
    ",
    )
    .unwrap();
    db.execute(
        "INSERT INTO roots VALUES('demo',?)",
        [fx.root.display().to_string()],
    )
    .unwrap();
    fs::write(fx.root.join("keep.txt"), "retained").unwrap();
    fs::remove_file(fx.root.join("guide.md")).unwrap();
    let backend = LocalRagBackend::new(&path);
    let sync_docs = || {
        sync(backend.sync_path().unwrap(), &fx.store, &fx.state)
            .unwrap()
            .files_pruned
    };
    assert_eq!(sync_docs(), 1);
    assert!(
        backend
            .search_local(&[TERM.into()], None, 5)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        backend.search_local(&["retained".into()], None, 5).unwrap()[0].path,
        "keep.txt"
    );
    let vectors = Connection::open(
        fx.path
            .with_file_name("vectors")
            .join("docs.vectors.sqlite3"),
    )
    .unwrap();
    let count = || {
        vectors
            .query_row("SELECT count(*) FROM vectors", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(count(), 1);
    db.execute("DELETE FROM roots", []).unwrap();
    assert_eq!(sync_docs(), 1);
    assert_eq!(count(), 0);
    assert!(fx.root.join("keep.txt").is_file());
}

#[test]
fn failed_vector_write_preserves_digest_evidence_for_retry() {
    let fx = indexed();
    let vectors = Connection::open(
        fx.path
            .with_file_name("vectors")
            .join("docs.vectors.sqlite3"),
    )
    .unwrap();
    vectors
        .execute_batch(
            "CREATE TRIGGER deny BEFORE DELETE ON vectors BEGIN SELECT RAISE(ABORT,'deny'); END",
        )
        .unwrap();
    fs::remove_file(fx.root.join("guide.md")).unwrap();
    assert!(sync(&fx.path, &fx.store, &fx.state).is_err());
    assert_rows(&fx, 1);
    vectors.execute_batch("DROP TRIGGER deny").unwrap();
    sync(&fx.path, &fx.store, &fx.state).unwrap();
    assert_rows(&fx, 0);
}

#[test]
fn source_tombstones_survive_restart_and_cancel_on_readd() {
    let fx = indexed();
    let other = Fixture::new();
    let store = RagPolicyStore::new(fx.store.state_dir());
    let root = fx.root.display().to_string();
    let next = store
        .replace_sources(vec![other.0.display().to_string()], vec![], 2)
        .unwrap();
    assert!(json!(next).get("withdrawn_roots").is_none());
    let reloaded = RagPolicyStore::new(fx.store.state_dir());
    sync(&fx.path, &reloaded, &fx.state).unwrap();
    assert_rows(&fx, 0);
    reloaded.replace_sources(vec![root], vec![], 3).unwrap();
    assert_eq!(
        sync(&fx.path, &reloaded, &fx.state).unwrap().files_updated,
        1
    );
    assert_eq!(fx.files(), 1);
}

#[test]
fn symbol_embeddings_are_removed_when_file_is_excluded() {
    let fx = indexed();
    let db = Connection::open(&fx.path).unwrap();
    db.execute_batch(
        "ALTER TABLE symbols ADD COLUMN embed_digest TEXT DEFAULT '';
        UPDATE symbols SET embed_digest='sym';",
    )
    .unwrap();
    let root = fx.path.with_file_name("vectors");
    put_for_test(&root, None, "symbols", "model", "sym", &VECTOR);
    fx.store
        .replace_sources(
            vec![fx.root.display().to_string()],
            vec![fx.root.join("guide.md").display().to_string()],
            2,
        )
        .unwrap();
    sync(&fx.path, &fx.store, &fx.state).unwrap();
    assert_rows(&fx, 0);
    let vectors = Connection::open(root.join("symbols.vectors.sqlite3")).unwrap();
    assert_eq!(
        vectors
            .query_row("SELECT count(*) FROM vectors", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn removing_last_repo_retires_its_linked_documents() {
    check_withdrawal(|fx| {
        Connection::open(&fx.path)
            .unwrap()
            .execute("DELETE FROM repos", [])
            .unwrap();
        sync(&fx.path, &fx.store, &fx.state).unwrap();
    });
}
