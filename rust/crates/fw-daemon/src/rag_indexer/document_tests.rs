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

fn request() -> Request {
    Request {
        project_id: PROJECT.into(),
        path: FILE.into(),
        ..Request::default()
    }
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
