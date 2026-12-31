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
    let vectors = fx.fw_dir.join("index/vectors");
    for project in [None, Some("demo")] {
        put_for_test(&vectors, project, "docs", "model", "digest", &VECTOR);
    }
    fx.sync().unwrap();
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
            if name.starts_with("vectors/") {
                fx.fw_dir.join("index").join(name)
            } else {
                fx.path.parent().unwrap().join(name)
            },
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
    // Retrieval and sync must agree even when the source DB is a fallback
    // outside the Fleet Watch index directory.
    let provider = Arc::new(
        CompactCollectionVectorProvider::for_fw_dir(&fx.fw_dir, Arc::new(Embed), Some(&fx.path))
            .unwrap(),
    );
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
        match provider.search_until(
            TERM,
            Some("demo"),
            false,
            5,
            Instant::now() + Duration::from_secs(5),
        ) {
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
    fx.sync().unwrap();
    assert_rows(&fx, 0);
}

#[test]
fn removing_source_purges_every_projection() {
    check_withdrawal(|fx| {
        fx.store.replace_sources(vec![], vec![], 2).unwrap();
        let disclosure =
            file_policy::Disclosure::current(Some(fx.store.state_dir()), Some(&fx.path)).unwrap();
        assert!(disclosure.restricted());
        assert!(!disclosure.allows("demo", "guide.md"));
        assert_rows(fx, 1);
        fx.sync().unwrap();
        assert!(fx.root.join("guide.md").is_file());
    });
}

#[test]
fn deleting_file_purges_every_projection_on_auto_sync() {
    check_withdrawal(|fx| {
        fs::remove_file(fx.root.join("guide.md")).unwrap();
        auto_tick(&fx.state, &fx.path, &fx.fw_dir, &fx.store, &|| Some(20.));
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
        sync(
            backend.sync_path().unwrap(),
            &fx.store,
            &fx.state,
            Some(&fx.fw_dir),
        )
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
    let vectors =
        Connection::open(fx.fw_dir.join("index/vectors").join("docs.vectors.sqlite3")).unwrap();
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
fn failed_project_shard_keeps_global_vectors_and_retries_after_source_commit() {
    let fx = indexed();
    let root = fx.fw_dir.join("index/vectors");
    let project = Connection::open(root.join("projects/demo/docs.vectors.sqlite3")).unwrap();
    let global = Connection::open(root.join("docs.vectors.sqlite3")).unwrap();
    project
        .execute_batch(
            "CREATE TRIGGER deny BEFORE DELETE ON vectors BEGIN SELECT RAISE(ABORT,'deny'); END",
        )
        .unwrap();
    fs::remove_file(fx.root.join("guide.md")).unwrap();
    assert!(fx.sync().is_err());
    assert_eq!(fx.files(), 0);
    let docs = Connection::open(fx.path.with_file_name("docs.sqlite3")).unwrap();
    assert_eq!(count(&docs, "chunks"), 0);
    assert_eq!(count(&docs, "rag_pending_vector_purge"), 1);
    assert_eq!(count(&global, "vectors"), 1);
    assert_eq!(count(&project, "vectors"), 1);
    project.execute_batch("DROP TRIGGER deny").unwrap();
    fx.sync().unwrap();
    assert_eq!(count(&docs, "rag_pending_vector_purge"), 0);
    assert_rows(&fx, 0);
}

fn count(db: &Connection, table: &str) -> i64 {
    db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn failed_global_retry_rechecks_reintroduced_digest() {
    let fx = indexed();
    let path = fx.path.with_file_name("docs.sqlite3");
    let docs = Connection::open(&path).unwrap();
    let global =
        Connection::open(fx.fw_dir.join("index/vectors").join("docs.vectors.sqlite3")).unwrap();
    global
        .execute_batch(
            "CREATE TRIGGER deny BEFORE DELETE ON vectors BEGIN SELECT RAISE(ABORT,'deny'); END",
        )
        .unwrap();
    fs::remove_file(fx.root.join("guide.md")).unwrap();
    assert!(fx.sync().is_err());
    assert_eq!(count(&docs, "rag_pending_vector_purge"), 1);
    global.execute_batch("DROP TRIGGER deny").unwrap();
    fs::write(fx.root.join("live.txt"), "live").unwrap();
    docs.execute_batch("INSERT INTO chunks VALUES(2,'demo','live.txt',1,1,'live',1,'digest')")
        .unwrap();
    fx.sync().unwrap();
    assert_eq!(count(&docs, "rag_pending_vector_purge"), 0);
    assert_eq!(count(&global, "vectors"), 1);
    assert_eq!(count(&docs, "chunks"), 1);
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
    sync(&fx.path, &reloaded, &fx.state, Some(&fx.fw_dir)).unwrap();
    assert_rows(&fx, 0);
    reloaded.replace_sources(vec![root], vec![], 3).unwrap();
    assert_eq!(
        sync(&fx.path, &reloaded, &fx.state, Some(&fx.fw_dir))
            .unwrap()
            .files_updated,
        1
    );
    assert_eq!(fx.files(), 1);
}

#[test]
fn symbol_embeddings_are_removed_when_file_is_excluded() {
    let fx = indexed();
    let db = Connection::open(&fx.path).unwrap();
    let digest = db
        .query_row("SELECT embed_digest FROM symbols", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap();
    assert!(!digest.is_empty());
    let root = fx.fw_dir.join("index/vectors");
    put_for_test(&root, None, "symbols", "model", &digest, &VECTOR);
    fx.store
        .replace_sources(
            vec![fx.root.display().to_string()],
            vec![fx.root.join("guide.md").display().to_string()],
            2,
        )
        .unwrap();
    fx.sync().unwrap();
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
        fx.sync().unwrap();
    });
}

#[test]
fn registered_children_survive_parent_withdrawal_and_dot_docs_respect_explicit_exclusions() {
    let fx = AutoFixture::new("child-roots");
    let repo = fx.root.join("repo");
    let docs = fx.root.join(".fleet-watch/docs");
    fs::create_dir(&repo).unwrap();
    fs::create_dir_all(&docs).unwrap();
    fs::write(repo.join("one.rs"), "pub fn keep() {}").unwrap();
    for dir in [".ssh", ".aws", ".gnupg"] {
        fs::create_dir(docs.join(dir)).unwrap();
    }
    let secrets = [
        "config.json",
        ".env",
        ".env.local",
        ".envrc",
        ".ssh/id_rsa",
        ".ssh/notes",
        ".aws/notes",
        ".gnupg/notes",
        "local-api.json",
        "local-api.test.json",
    ];
    for name in ["guide.md"].into_iter().chain(secrets) {
        fs::write(docs.join(name), TERM).unwrap();
    }
    Connection::open(&fx.path)
        .unwrap()
        .execute("UPDATE repos SET root=?", [repo.to_str().unwrap()])
        .unwrap();
    let db = Connection::open(fx.path.with_file_name("docs.sqlite3")).unwrap();
    db.execute_batch(
        "
        CREATE TABLE roots(name TEXT, path TEXT);
        CREATE TABLE chunks(root TEXT, file TEXT);
        INSERT INTO chunks VALUES ('docs','guide.md'),('docs','config.json');
    ",
    )
    .unwrap();
    db.execute(
        "INSERT INTO roots VALUES('docs',?)",
        [docs.to_str().unwrap()],
    )
    .unwrap();
    fx.store
        .replace_sources(vec![fx.root.display().to_string()], vec![], 1)
        .unwrap();
    fx.sync().unwrap();
    assert_eq!(count(&db, "chunks"), 2);
    fx.store.replace_sources(vec![], vec![], 2).unwrap();
    let disclosure =
        file_policy::Disclosure::current(Some(fx.store.state_dir()), Some(&fx.path)).unwrap();
    assert!(disclosure.allows("demo", "one.rs"));
    assert!(disclosure.allows("docs", "guide.md"));
    for secret in secrets {
        assert!(!disclosure.allows("docs", secret), "{secret}");
    }
    assert_eq!(fx.sync().unwrap().files_pruned, 0);
    assert_eq!(fx.files(), 1);
    assert_eq!(count(&db, "chunks"), 2);
    fx.store
        .replace_sources(vec![], vec![docs.join("guide.md").display().to_string()], 3)
        .unwrap();
    assert_eq!(fx.sync().unwrap().files_pruned, 1);
    assert_eq!(
        db.query_row("SELECT file FROM chunks", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "config.json"
    );
}

#[test]
fn pre_sync_disclosure_and_sync_distinguish_child_sibling_and_reselected_grandchild() {
    let fx = AutoFixture::new("child-policy");
    for name in ["app", "app2", "app/selected"] {
        fs::create_dir(fx.root.join(name)).unwrap();
        fs::write(fx.root.join(name).join("guide.md"), "# guide").unwrap();
    }
    let roots = |names: &[&str]| {
        names
            .iter()
            .map(|n| fx.root.join(n).display().to_string())
            .collect()
    };
    fx.store
        .replace_sources(roots(&["", "app"]), vec![], 1)
        .unwrap();
    fx.sync().unwrap();
    fx.store
        .replace_sources(roots(&["", "app/selected"]), vec![], 2)
        .unwrap();
    let disclosure =
        file_policy::Disclosure::current(Some(fx.store.state_dir()), Some(&fx.path)).unwrap();
    assert!(!disclosure.allows("demo", "app/guide.md"));
    assert!(disclosure.allows("demo", "app2/guide.md"));
    assert!(disclosure.allows("demo", "app/selected/guide.md"));
    assert_eq!(fx.files(), 3);
    assert_eq!(fx.sync().unwrap().files_pruned, 1);
    assert_eq!(fx.files(), 2);
}

#[test]
fn nocase_inventory_and_projection_deletes_use_exact_source_and_filename() {
    let fx = AutoFixture::new("case-docs");
    fs::write(fx.root.join("guide.md"), "live").unwrap();
    let path = fx.path.with_file_name("docs.sqlite3");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "
        CREATE TABLE roots(source TEXT, root TEXT);
        CREATE TABLE files(repo TEXT COLLATE NOCASE, path TEXT COLLATE NOCASE);
        CREATE TABLE chunks(id INTEGER PRIMARY KEY, source TEXT COLLATE NOCASE,
            path TEXT COLLATE NOCASE, embed_digest TEXT);
        CREATE VIRTUAL TABLE chunks_fts USING fts5(heading,body,path);
        INSERT INTO files VALUES ('Demo','Guide.md'),('demo','guide.md');
        INSERT INTO chunks VALUES(1,'Demo','Guide.md','gone'),(2,'demo','guide.md','live');
        INSERT INTO chunks_fts(rowid,body,path) VALUES (1,'stale','Guide.md'),(2,'live','guide.md');
    ",
    )
    .unwrap();
    // Distinct root names make this exercise case collisions on Windows too.
    db.execute(
        "INSERT INTO roots VALUES ('demo',?)",
        [fx.root.to_str().unwrap()],
    )
    .unwrap();
    assert_eq!(
        sync(&path, &fx.store, &fx.state, Some(&fx.fw_dir))
            .unwrap()
            .files_pruned,
        1
    );
    for table in ["chunks", "files", "chunks_fts"] {
        assert_eq!(count(&db, table), 1);
        let sql = format!("SELECT path FROM {table}");
        assert_eq!(
            db.query_row(&sql, [], |r| r.get::<_, String>(0)).unwrap(),
            "guide.md"
        );
    }
}

#[test]
fn missing_registered_root_preserves_symbols_documents_and_vectors() {
    let fx = indexed();
    let db = fx.symbols_db();
    db.execute("UPDATE repos SET root=?", [fx.root.join("offline").to_str().unwrap()])
        .unwrap();
    fx.sync().unwrap();
    assert_rows(&fx, 1);
}

#[test]
fn inaccessible_repo_parent_aborts_symbol_and_vector_pruning() {
    let fx = indexed();
    let db = Connection::open(&fx.path).unwrap();
    db.execute_batch("UPDATE symbols SET embed_digest='live';").unwrap();
    let vectors = fx.fw_dir.join("index/vectors");
    put_for_test(&vectors, None, "symbols", "model", "live", &VECTOR);
    let shard = Connection::open(vectors.join("symbols.vectors.sqlite3")).unwrap();
    // A non-directory ancestor fails parent verification even as an admin.
    // A failed probe is not an empty directory or a policy exclusion.
    let inaccessible = fx.root.join("guide.md/repo");
    db.execute("UPDATE repos SET root=?", [inaccessible.to_str().unwrap()])
        .unwrap();
    assert!(fx.sync().is_err());
    assert_rows(&fx, 1);
    assert_eq!(count(&shard, "vectors"), 1);
    db.execute("UPDATE repos SET root=?", [fx.root.to_str().unwrap()])
        .unwrap();
    assert_eq!(fx.sync().unwrap().files_skipped_unchanged, 1);
    assert_eq!(count(&shard, "vectors"), 1);
}

#[test]
fn stale_document_policy_rolls_back_chunks_fts_and_embeddings_on_readd() {
    let fx = indexed();
    fx.store.replace_sources(vec![], vec![], 2).unwrap();
    let snapshot = purge::Policy::load(&fx.store).unwrap();
    let roots = [("demo".to_owned(), fx.root.clone())].into();
    // Deterministically interleave a re-add after sync took its snapshot.
    fx.store
        .replace_sources(vec![fx.root.display().to_string()], vec![], 3)
        .unwrap();
    let docs = fx.path.with_file_name("docs.sqlite3");
    assert!(
        purge::documents(
            &docs,
            &roots,
            &BTreeSet::new(),
            Instant::now() + SYNC_TIMEOUT,
            &snapshot,
            Some(&fx.fw_dir),
        )
        .is_err()
    );
    assert_rows(&fx, 1);
    assert_eq!(fx.sync().unwrap().files_pruned, 0);
    assert_rows(&fx, 1);
}

#[test]
fn unreadable_parent_defers_document_purge_but_not_a_missing_file() {
    let fx = indexed();
    let db = Connection::open(fx.path.with_file_name("docs.sqlite3")).unwrap();
    // A non-directory parent reliably fails verification even in privileged CI.
    db.execute_batch(
        "INSERT INTO chunks VALUES
        (2,'demo','guide.md/child.txt',1,1,'deferred',1,''),
        (3,'demo','missing.txt',1,1,'gone',1,'');",
    )
    .unwrap();
    assert_eq!(fx.sync().unwrap().files_pruned, 1);
    assert_eq!(count(&db, "chunks"), 2);
    assert_eq!(
        db.query_row("SELECT id FROM chunks WHERE id<>1", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[test]
fn docs_database_failure_does_not_rollback_symbols_or_lose_live_vectors() {
    let fx = indexed();
    let db = Connection::open(&fx.path).unwrap();
    db.execute_batch("UPDATE symbols SET embed_digest='live';").unwrap();
    let vectors = fx.fw_dir.join("index/vectors");
    put_for_test(&vectors, None, "symbols", "model", "live", &VECTOR);
    let docs = Connection::open(fx.path.with_file_name("docs.sqlite3")).unwrap();
    docs.execute_batch(
        "CREATE TRIGGER deny BEFORE DELETE ON chunks BEGIN SELECT RAISE(ABORT,'deny'); END",
    )
    .unwrap();
    fs::write(fx.root.join("new.rs"), "pub fn added() {}").unwrap();
    assert!(fx.sync().is_err());
    assert_eq!(fx.files(), 2);
    let global = Connection::open(vectors.join("symbols.vectors.sqlite3")).unwrap();
    assert_eq!(count(&global, "vectors"), 1);
    assert_eq!(count(&docs, "chunks"), 1);
}

#[test]
fn unregistered_repo_cleanup_retries_after_docs_database_failure() {
    let fx = indexed();
    let symbols = Connection::open(&fx.path).unwrap();
    let docs = Connection::open(fx.path.with_file_name("docs.sqlite3")).unwrap();
    docs.execute_batch(
        "CREATE TRIGGER deny BEFORE DELETE ON chunks BEGIN SELECT RAISE(ABORT,'deny'); END",
    )
    .unwrap();
    symbols.execute("DELETE FROM repos", []).unwrap();
    assert!(fx.sync().is_err());
    assert_eq!(fx.files(), 0);
    assert_eq!(count(&symbols, "rag_pending_doc_purge"), 1);
    assert_eq!(count(&docs, "chunks"), 1);
    docs.execute_batch("DROP TRIGGER deny").unwrap();
    fx.sync().unwrap();
    assert_eq!(count(&symbols, "rag_pending_doc_purge"), 0);
    assert_rows(&fx, 0);
}

#[cfg(test)]
mod rag_sqlite_recovery {
    use super::*;

    #[test]
    fn missing_document_inventory_does_not_clear_the_marker_or_drop_vectors() {
        let fx = AutoFixture::new("missing-docs");
        let vectors = fx.fw_dir.join("index/vectors");
        put_for_test(&vectors, None, "docs", "model", "unknown", &VECTOR);
        let marker = fx.path.with_file_name(crate::store_quarantine::RECONCILE);
        fs::create_dir_all(fx.path.with_file_name("quarantine")).unwrap();
        fs::write(&marker, b"1\n").unwrap();
        assert!(fx.sync().is_err());
        assert!(marker.exists());
        let db = Connection::open(vectors.join("docs.vectors.sqlite3")).unwrap();
        assert_eq!(count(&db, "vectors"), 1);
    }

    #[test]
    fn reconciliation_retries_unmapped_docs_and_prunes_orphan_vectors() {
        let fx = indexed();
        let vectors = fx.fw_dir.join("index/vectors");
        for domain in ["symbols", "docs"] {
            put_for_test(&vectors, None, domain, "model", "orphan", &VECTOR);
        }
        let marker = fx.path.with_file_name(crate::store_quarantine::RECONCILE);
        fs::create_dir_all(fx.path.with_file_name("quarantine")).unwrap();
        fs::write(&marker, b"1\n").unwrap();
        let docs = Connection::open(fx.path.with_file_name("docs.sqlite3")).unwrap();
        docs.execute("UPDATE chunks SET root='manual'", []).unwrap();
        assert!(fx.sync().is_err());
        assert!(marker.exists());
        docs.execute("UPDATE chunks SET root='demo'", []).unwrap();
        fx.sync().unwrap();
        assert!(!marker.exists());
        assert_rows(&fx, 1);
        for domain in ["symbols", "docs"] {
            let db = Connection::open(vectors.join(format!("{domain}.vectors.sqlite3"))).unwrap();
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM vectors WHERE digest='orphan'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
        }
    }
}
