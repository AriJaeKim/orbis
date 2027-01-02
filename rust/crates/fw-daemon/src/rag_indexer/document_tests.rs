use super::tests::AutoFixture;
use crate::{
    live_routes::{LocalRagBackend, RagBackend},
    rag_sqlite::documents::{Request, read},
};
use rusqlite::Connection;
use std::fs;

const FILE: &str = "guide.md";
const PROJECT: &str = "demo";
const TERM: &str = "quasaranchor";
const TITLE: &str = "guide.md > Parent > Child > Repeated";
const LONG_SECTION: usize = 40_000;

thread_local! {
    pub(super) static AFTER_DISCOVERY: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

#[test]
fn unchanged_discovery_uses_concurrently_updated_root_for_document_cleanup() {
    let fx = AutoFixture::new("sync-root-change");
    fs::write(fx.root.join("stable.rs"), "fn stable() {}").unwrap();
    assert_eq!(fx.sync().unwrap().files_updated, 1);
    let new_root = super::Fixture::new();
    fs::write(new_root.0.join("guide.txt"), "still here").unwrap();
    let docs = Connection::open(fx.path.with_file_name("docs.sqlite3")).unwrap();
    docs.execute_batch(
        "CREATE TABLE chunks(root TEXT, file TEXT);
         INSERT INTO chunks VALUES ('demo','guide.txt'), ('demo','gone.txt');",
    )
    .unwrap();
    let writer = Connection::open(&fx.path).unwrap();
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    writer.busy_timeout(std::time::Duration::ZERO).unwrap();
    let root = new_root.0.display().to_string();
    AFTER_DISCOVERY.set(Some(Box::new(move || {
        assert_eq!(
            writer
                .execute("UPDATE repos SET root=? WHERE name='demo'", [root])
                .unwrap(),
            1
        );
    })));
    let progress = fx.sync().unwrap();
    assert_eq!(progress.files_skipped_unchanged, 1);
    assert_eq!(progress.files_updated, 0);
    assert_eq!(progress.files_pruned, 1);
    let files = docs
        .prepare("SELECT file FROM chunks")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(files, ["guide.txt"]);
}

fn request() -> Request {
    Request {
        project_id: PROJECT.into(),
        path: FILE.into(),
        ..Request::default()
    }
}

#[test]
fn imported_text_documents_obey_the_byte_limit_on_reads_and_search() {
    let fx = AutoFixture::new("doc-byte-limit");
    fs::write(fx.root.join(FILE), format!("# Guide\n{TERM}")).unwrap();
    fx.sync().unwrap();
    let backend = LocalRagBackend::new(&fx.path);
    let lookup = || {
        backend
            .search_local(&[TERM.into()], Some(PROJECT), 5)
            .unwrap()
    };
    assert_eq!(lookup().len(), 1);
    assert!(read(&fx.path, &request()).unwrap().is_some());
    let db = fx.symbols_db();
    let oversized = "\u{754c}".repeat(super::MAX_FILE / 3 + 1);
    db.execute("UPDATE fw_doc_files SET body=?", [oversized])
        .unwrap();
    assert!(read(&fx.path, &request()).unwrap().is_none());
    assert!(lookup().is_empty());
}

#[test]
fn project_memory_before_document_import_survives_sync_and_stays_out_of_general_search() {
    let mut fx = AutoFixture::new("project-memory-sync");
    let store = crate::project_memory::Store::new(&fx.fw_dir);
    let input = serde_json::from_value(serde_json::json!({
        "key":"test", "category":"lesson", "content":TERM
    }))
    .unwrap();
    store.create(PROJECT, input, 1).unwrap();
    crate::project_memory::routine::Capture::parse(
        Some(&fx.fw_dir), "I prefer tables", Some(PROJECT), None
    ).unwrap().save(1,None).unwrap();
    assert!(!fx.path.with_file_name("docs.sqlite3").exists());
    let index = fx.fw_dir.join("index");
    let docs = index.join("docs.sqlite3");
    assert!(docs.is_file());
    let symbols = index.join("symbols.sqlite3");
    fs::rename(&fx.path, &symbols).unwrap();
    fx.path = symbols;
    fx.sync().unwrap();
    let store = crate::project_memory::Store::new(&fx.fw_dir);
    let hits = crate::rag_sqlite::query_terms_native(&fx.path, Some(&docs), &[TERM.to_owned()], 1)
        .unwrap();
    assert!(hits.is_empty());
    assert!(store.preferences(Some(PROJECT),None).contains("tables"));
    assert_eq!(
        store.query_project_memory(PROJECT, TERM, 1).unwrap()[0].content,
        TERM
    );
}

#[test]
fn tree_search_fills_limit_despite_repeated_headings() {
    use crate::{rag_sqlite::documents::tree_search, tree_index::MAX_TREE_HITS};

    let fx = AutoFixture::new("doc-tree-dense");
    let dense = format!("# {TERM}\n").repeat(MAX_TREE_HITS);
    fs::write(fx.root.join(FILE), dense).unwrap();
    for name in ["other.md", "third.md", "fourth.md"] {
        fs::write(fx.root.join(name), format!("# {TERM} additional context\n")).unwrap();
    }
    fx.sync().unwrap();
    let terms = [TERM.to_owned()];
    let hits = tree_search(&fx.path, TERM, &terms, Some(PROJECT), 3).unwrap();
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0].path, FILE);
    let paths: std::collections::HashSet<_> = hits.iter().map(|hit| &hit.path).collect();
    assert_eq!(paths.len(), 3);
}

#[test]
fn toc_first_scoped_search_and_byte_exact_section_pages() {
    let fx = AutoFixture::new("doc-toc");
    let text = format!(
        "\u{524d}\u{8a00}\r\n# Parent\r\n## Child\r\n### Repeated\r\n{TERM}\r\n### Repeated\r\n{}",
        "\u{754c}".repeat(LONG_SECTION)
    );
    fs::write(fx.root.join(FILE), &text).unwrap();
    fx.sync().unwrap();
    let backend = LocalRagBackend::new(&fx.path);
    let terms = [TERM.to_owned()];
    let hits = backend.search_local(&terms, Some(PROJECT), 1).unwrap();
    assert_eq!(hits[0].symbol, TITLE);
    assert!(hits[0].snippet.contains(TERM));
    assert!(
        backend
            .search_local(&terms, Some("Demo"), 1)
            .unwrap()
            .is_empty()
    );
    assert!(backend.probe_symbols_only(&terms).hits.is_empty());
    assert!(
        backend
            .probe_project(&terms, PROJECT, false)
            .hits
            .is_empty()
    );
    assert_eq!(backend.probe(&terms).hits.len(), 1);
    let mut input = request();
    let manifest = read(&fx.path, &input).unwrap().unwrap();
    assert!(!manifest.to_string().contains(TERM));
    let toc = manifest["toc"].as_array().unwrap();
    assert_eq!(toc[0]["level"], 0);
    assert_eq!(toc[3]["breadcrumb"], TITLE);
    assert_eq!(toc[4]["breadcrumb"], TITLE);
    input.revision = Some(manifest["revision"].as_str().unwrap().into());
    let mut restored = String::new();
    for (id, entry) in toc.iter().enumerate() {
        assert_eq!(entry["section"], id);
        assert_eq!(entry["start_byte"], restored.len());
        input.section = Some(id);
        input.offset = 0;
        loop {
            let page = read(&fx.path, &input).unwrap().unwrap();
            restored.push_str(page["text"].as_str().unwrap());
            let Some(next) = page["next_offset"].as_u64() else {
                break;
            };
            assert!(next as usize > input.offset);
            input.offset = next as usize;
        }
        assert_eq!(entry["end_byte"], restored.len());
    }
    assert_eq!(restored, text);
    assert_eq!(fx.sync().unwrap().files_skipped_unchanged, 1);
    fs::write(fx.root.join(FILE), "no headings").unwrap();
    fx.sync().unwrap();
    input.section = None;
    input.offset = 0;
    assert!(read(&fx.path, &input).unwrap().is_none());
    assert!(backend.probe(&terms).hits.is_empty());
    assert_eq!(
        read(&fx.path, &request()).unwrap().unwrap()["toc"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn backfill_and_purge_all_native_tables() {
    for action in ["exclude", "unregister", "delete"] {
        let fx = AutoFixture::new("doc-purge");
        let path = fx.root.join(FILE);
        fs::write(&path, format!("# Guide\n{TERM}")).unwrap();
        fx.sync().unwrap();
        let db = Connection::open(&fx.path).unwrap();
        db.execute("UPDATE fw_doc_files SET version=version-1", [])
            .unwrap();
        assert!(read(&fx.path, &request()).unwrap().is_none());
        assert_eq!(fx.sync().unwrap().files_updated, 1);
        assert!(read(&fx.path, &request()).unwrap().is_some());
        match action {
            "exclude" => fs::write(
                fx.store.policy_path(),
                serde_json::json!({
                    "schema_version":1, "excluded_paths":[path]
                })
                .to_string(),
            )
            .unwrap(),
            "unregister" => {
                db.execute("DELETE FROM repos", []).unwrap();
            }
            _ => fs::remove_file(&path).unwrap(),
        }
        fx.sync().unwrap();
        for table in [
            "fw_doc_files",
            "fw_doc_headings",
            "fw_doc_chunks",
            "fw_doc_fts",
        ] {
            let count: i64 = db
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 0, "{action} left {table} rows");
        }
    }
}

#[test]
fn heading_pages_keep_duplicate_sections_ordered_and_scrub_secrets() {
    const SECTIONS: usize = 150;
    let fx = AutoFixture::new("doc-pages");
    let text = "# Same\npassword=synthetic-secret-value\n".repeat(SECTIONS);
    fs::write(fx.root.join(FILE), text).unwrap();
    fx.sync().unwrap();
    let mut input = request();
    let mut count = 0;
    loop {
        let result = read(&fx.path, &input).unwrap().unwrap();
        for entry in result["toc"].as_array().unwrap() {
            assert_eq!(entry["section"], count);
            count += 1;
        }
        let Some(offset) = result["next_offset"].as_u64() else {
            break;
        };
        assert!(offset as usize > input.offset);
        input.offset = offset as usize;
    }
    assert_eq!(count, SECTIONS);
    input.section = Some(count - 1);
    input.offset = 0;
    let result = read(&fx.path, &input).unwrap().unwrap();
    // The existing export policy masks the entire field for a credential assignment.
    assert_eq!(result["text"], fw_core::secrets::REDACTED);
    assert!(!result.to_string().contains("synthetic-secret-value"));
}

#[test]
fn tree_and_hybrid_selection_reach_query_and_prompt_with_project_scope() {
    use crate::{
        dynamic_rag::{CompositeLocalRagRetriever, DynamicRagStage, RagRouteInput},
        http::parse_head,
        live_routes::LiveServices,
        modular_choices::{ModularChoicesStore, respond_rag_engine},
        rag_admin::respond_query,
    };
    use std::sync::Arc;
    let fx = AutoFixture::new("tree-engine-selection");
    fs::write(
        fx.root.join(FILE),
        "# Quasaranchor\nsection sentinel\n# Unrelated\nother text",
    )
    .unwrap();
    fs::write(
        fx.root.join("lexical.md"),
        "# Separate\nQuasaranchor in body only",
    )
    .unwrap();
    fx.sync().unwrap();
    let dir = fx.store.state_dir();
    let choices = ModularChoicesStore::new(dir);
    let index = Arc::new(LocalRagBackend::new(&fx.path));
    let live = LiveServices::new().with_rag(index.clone());
    let stage = DynamicRagStage::with_policy_store(
        fx.store.clone(),
        Some(Arc::new(
            CompositeLocalRagRetriever::new().with_rag_backend(index),
        )),
    );
    let query = |project: &str| {
        let raw = format!(
            "GET /v1/rag/query?q={TERM}&project_id={project} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
        );
        let head = parse_head(raw.as_bytes()).unwrap();
        let reply = respond_query(&head, Some(&choices), Some(&live), Some(dir));
        assert_eq!(reply.status, 200);
        serde_json::from_slice::<serde_json::Value>(&reply.body).unwrap()
    };
    let prompt = "Search documentation for Quasaranchor";
    let mut input = RagRouteInput::for_prompt(prompt);
    input.project = Some(PROJECT);
    input.rag_auto_inject_override = Some(true);
    for engine in ["tree_index", "hybrid"] {
        let body = serde_json::json!({"engine": engine});
        let raw = format!("POST /v1/rag/engine HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n{body}");
        let head = parse_head(raw.as_bytes()).unwrap();
        assert_eq!(
            respond_rag_engine(&head, Some(&choices), chrono::Utc::now()).status,
            200
        );
        let result = query(PROJECT);
        assert_eq!(result["engine"], engine);
        if engine == "hybrid" {
            assert_eq!(result["hit_count"], 2);
            assert_eq!(result["hits"][1]["path"], "lexical.md");
        } else {
            assert_eq!(result["hit_count"], 1);
        }
        let hit = &result["hits"][0];
        assert_eq!(hit["kind"], "tree_index");
        assert!(hit["snippet"].as_str().unwrap().contains("guide.md:1-2"));
        assert!(!hit["snippet"].as_str().unwrap().contains("other text"));
        assert_eq!(query("other")["hit_count"], 0);
        let injected = stage.execute(&input, prompt);
        assert_eq!(injected.trace.rag_engine, engine);
        assert!(injected.prompt.contains("section sentinel"), "{injected:?}");
    }
    fs::write(
        fx.store.policy_path(),
        serde_json::json!({
            "schema_version":1, "excluded_paths":[fx.root.join(FILE), fx.root.join("lexical.md")]
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(query(PROJECT)["hit_count"], 0);
    assert_eq!(stage.execute(&input, prompt).prompt, prompt);
}

#[test]
fn many_changed_files_in_one_sync_match_a_fresh_index() {
    let write = |fx: &AutoFixture, revision: usize| {
        for file in 0..4 {
            fs::write(
                fx.root.join(format!("doc{file}.md")),
                format!("# Title{file}r{revision}\n\nbody {file} {revision}\n\n## Child{file}\n\nmore {revision}\n"),
            )
            .unwrap();
            fs::write(
                fx.root.join(format!("code{file}.rs")),
                format!("fn item{file}_r{revision}() {{}}\n"),
            )
            .unwrap();
        }
    };
    let dump = |fx: &AutoFixture| {
        let db = fx.symbols_db();
        let rows = |sql: &str| {
            db.prepare(sql)
                .unwrap()
                .query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        [
            rows("SELECT file||'|'||sha FROM files ORDER BY 1"),
            rows("SELECT file||'|'||name||'|'||start_line||'|'||end_line||'|'||embed_digest FROM symbols ORDER BY 1"),
            rows("SELECT s.file||'|'||f.name||'|'||f.path FROM symbols_fts f LEFT JOIN symbols s ON s.id=f.rowid ORDER BY 1"),
            rows("SELECT d.file||'|'||d.sha||'|'||h.ordinal||'|'||f.breadcrumb||'|'||f.body
                FROM fw_doc_fts f LEFT JOIN fw_doc_chunks c ON c.id=f.rowid
                LEFT JOIN fw_doc_headings h ON h.id=c.heading_id
                LEFT JOIN fw_doc_files d ON d.id=h.file_id ORDER BY 1"),
        ]
    };
    let edited = AutoFixture::new("doc-many-edited");
    write(&edited, 1);
    edited.sync().unwrap();
    write(&edited, 22);
    fs::remove_file(edited.root.join("doc3.md")).unwrap();
    fs::remove_file(edited.root.join("code3.rs")).unwrap();
    let progress = edited.sync().unwrap();
    assert_eq!((progress.files_updated, progress.files_pruned), (6, 2));

    let fresh = AutoFixture::new("doc-many-fresh");
    write(&fresh, 22);
    fs::remove_file(fresh.root.join("doc3.md")).unwrap();
    fs::remove_file(fresh.root.join("code3.rs")).unwrap();
    fresh.sync().unwrap();
    let rows = dump(&edited);
    assert_eq!(rows.each_ref().map(Vec::len), [6, 9, 9, 6]);
    assert_eq!(rows, dump(&fresh));
}

#[test]
fn symbols_missing_embed_partial_index_is_covering_and_idempotent() {
    let fx = AutoFixture::new("partial-missing-embed");
    fs::write(fx.root.join("alpha.rs"), "pub fn alpha() {}\npub fn beta() {}\n").unwrap();
    fx.sync().unwrap();
    // Repeated sync must stay idempotent with the existing index.
    fx.sync().unwrap();
    let db = Connection::open(&fx.path).unwrap();
    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name='symbols_missing_embed')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(exists, "symbols_missing_embed partial index must exist after sync");
    let plan: Vec<String> = db
        .prepare(
            "EXPLAIN QUERY PLAN SELECT file FROM symbols WHERE repo COLLATE BINARY=?1 AND coalesce(embed_digest,'')=''",
        )
        .unwrap()
        .query_map([PROJECT], |r| r.get(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        plan.iter().any(|l| l.contains("COVERING INDEX symbols_missing_embed")),
        "expected covering partial index plan, got {plan:?}"
    );
    // Recovery schema must also create the partial index.
    let dir = crate::storage::tests::TempDir::new("rag-recover-idx");
    let recovered = dir.path().join("symbols.sqlite3");
    fs::write(&recovered, b"corrupt header").unwrap();
    crate::rag_sqlite::reader::recovery::rebuild(dir.path(), &recovered).unwrap();
    let rdb = Connection::open(&recovered).unwrap();
    let rec_exists: bool = rdb
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name='symbols_missing_embed')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(rec_exists, "recovery schema must include symbols_missing_embed");
}

#[test]
fn batched_doc_and_symbol_removal_uses_constant_statements_and_preserves_siblings() {
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    use std::sync::{Arc, Mutex};

    let fx = AutoFixture::new("batched-doc-delete");
    for i in 0..10 {
        fs::write(
            fx.root.join(format!("doc{i}.md")),
            format!("# Doc {i}\nsection {i} {TERM}\n"),
        )
        .unwrap();
    }
    fs::write(fx.root.join("keep.md"), "# Keep\nstill indexed\n").unwrap();
    fx.sync().unwrap();

    let mut db = Connection::open(&fx.path).unwrap();
    db.execute_batch(
        "CREATE TABLE edges(repo TEXT NOT NULL, caller_file TEXT NOT NULL);
         CREATE INDEX edges_source ON edges(repo, caller_file);
         INSERT INTO edges VALUES ('demo', 'doc0.md'), ('demo', 'keep.md');",
    )
    .unwrap();
    // Seed enough unrelated rows so SQLite's cost model prefers index seeks over single-page scans.
    let seed = db.transaction().unwrap();
    for i in 0..200 {
        let pad = format!("pad{i}.rs");
        seed.execute(
            "INSERT INTO files(repo,file,language,sha,mtime_ns,size,is_test,parse_error) \
             VALUES ('filler',?,'rust','sha',0,1,0,'')",
            [&pad],
        )
        .unwrap();
        seed.execute(
            "INSERT INTO symbols(repo,file,name,qualname,kind,start_line,end_line,signature,\
             is_private,is_test,sha,name_words) \
             VALUES ('filler',?,'sym','sym','fn',1,1,'fn sym()',0,0,'sha','sym')",
            [&pad],
        )
        .unwrap();
        seed.execute(
            "INSERT INTO edges(repo,caller_file) VALUES ('filler',?)",
            [&pad],
        )
        .unwrap();
    }
    seed.commit().unwrap();
    db.execute_batch("ANALYZE;").unwrap();
    let traced = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&traced);
    db.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT,
        Some(move |ev: TraceEvent<'_>| {
            if let TraceEvent::Stmt(stmt, _) = ev
                && let Some(expanded) = stmt.expanded_sql()
            {
                sink.lock().unwrap().push(expanded);
            }
        }),
    )
    .unwrap();

    let removed_names: Vec<String> = (0..10).map(|i| format!("doc{i}.md")).collect();
    let pairs: Vec<(&str, &str)> = removed_names
        .iter()
        .map(|f| (PROJECT, f.as_str()))
        .collect();
    let tx = db.transaction().unwrap();
    super::purge::remove_many(&tx, &pairs, true).unwrap();
    tx.commit().unwrap();

    let sqls = traced.lock().unwrap().clone();
    drop(traced);
    db.trace_v2::<fn(TraceEvent<'_>)>(TraceEventCodes::empty(), None)
        .unwrap();
    let deletes = sqls
        .iter()
        .filter(|s| s.contains("DELETE FROM fw_doc_"))
        .count();
    assert_eq!(deletes, 4, "expected 4 batched fw_doc DELETE statements, got {deletes}: {sqls:?}");
    let sym_deletes = sqls
        .iter()
        .filter(|s| s.contains("DELETE FROM symbols "))
        .count();
    assert_eq!(sym_deletes, 1, "expected 1 batched symbols DELETE statement, got {sym_deletes}");

    for table in ["symbols", "files", "edges"] {
        let needle = format!("DELETE FROM {table} ");
        let matches: Vec<&String> = sqls.iter().filter(|s| s.contains(&needle)).collect();
        assert_eq!(matches.len(), 1, "expected 1 batched delete for {table}, got {matches:?}");
        let plan: Vec<String> = db
            .prepare(&format!("EXPLAIN QUERY PLAN {}", matches[0]))
            .unwrap()
            .query_map([], |r| r.get(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let alias = &table[..1];
        assert!(
            plan.iter().any(|l| l.contains("SEARCH ") && l.contains(table)),
            "expected SEARCH on {table} in remove_many plan, got {plan:?}"
        );
        assert!(
            plan.iter()
                .any(|l| l.starts_with(&format!("SEARCH {alias} "))),
            "expected indexed subquery SEARCH on alias {alias} for {table}, got {plan:?}"
        );
        let bad_scan = |l: &str| {
            let up = l.to_ascii_uppercase();
            up == format!("SCAN {}", table.to_ascii_uppercase())
                || up.starts_with(&format!("SCAN {} ", table.to_ascii_uppercase()))
                || up == format!("SCAN {}", alias.to_ascii_uppercase())
                || up.starts_with(&format!("SCAN {} ", alias.to_ascii_uppercase()))
        };
        assert!(
            !plan.iter().any(|l| bad_scan(l)),
            "unexpected SCAN on {table} in remove_many plan, got {plan:?}"
        );
    }

    let remaining_docs: Vec<String> = db
        .prepare("SELECT file FROM fw_doc_files ORDER BY file")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(remaining_docs, ["keep.md"]);
    let remaining_files: Vec<String> = db
        .prepare("SELECT file FROM files WHERE repo='demo' ORDER BY file")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(remaining_files, ["keep.md"]);
    let remaining_edges: Vec<String> = db
        .prepare("SELECT caller_file FROM edges WHERE repo='demo' ORDER BY caller_file")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(remaining_edges, ["keep.md"]);
}
