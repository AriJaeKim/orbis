//! Unit tests for the persistent backlog bookmarks store and handlers.

use super::*;
use crate::storage::tests::TempDir;
use serde_json::Value;

fn item(id: &str, title: &str) -> Value {
    json!({"id": id, "title": title, "url": "https://example.com/a", "track": "core",
           "verdict": "bookmark", "summary": "s", "tags": ["x"]})
}

fn get(dir: &Path) -> Response {
    respond_bookmarks_get(dir)
}

fn raw(dir: &Path, body: &[u8]) -> Response {
    respond_bookmarks_put(dir, body)
}

fn put(dir: &Path, items: Vec<Value>) -> Response {
    raw(dir, json!({ "bookmarks": items }).to_string().as_bytes())
}

fn ids(response: &Response) -> Vec<String> {
    assert_eq!(response.status, 200);
    let value: Value = serde_json::from_slice(&response.body).unwrap();
    let list = value["bookmarks"].as_array().unwrap();
    assert_eq!(value["count"], list.len());
    list.iter()
        .map(|b| b["id"].to_string().replace('"', ""))
        .collect()
}

fn bad(response: Response, status: u16, code: &str) {
    assert_eq!(response.status, status, "{code}");
    assert!(String::from_utf8_lossy(&response.body).contains(code));
}

fn bad_field(dir: &Path, field: &str, value: Value, code: &str) {
    let mut entry = item("a", "A");
    entry[field] = value;
    bad(put(dir, vec![entry]), 400, code);
}

#[test]
fn empty_default_on_fresh_dir() {
    let tmp = TempDir::new("fw-bookmarks-empty");
    assert!(ids(&get(tmp.path())).is_empty());
}

#[test]
fn put_get_round_trip_keeps_schema_and_order() {
    let tmp = TempDir::new("fw-bookmarks-round");
    let mut built = item("b-2", "Second");
    built["verdict"] = json!("build");
    built["savedAtEpochS"] = json!(1_700_000_000u64);
    assert_eq!(
        ids(&put(tmp.path(), vec![item("a-1", "First"), built])),
        ["a-1", "b-2"]
    );
    let loaded = BookmarkStore::new(tmp.path()).load().unwrap();
    assert_eq!(loaded[1].verdict, Verdict::Build);
    assert_eq!(loaded[1].saved_at_epoch_s, Some(1_700_000_000));
    assert_eq!(ids(&get(tmp.path())), ["a-1", "b-2"]);
}

#[test]
fn edit_reorder_remove_and_reset() {
    let tmp = TempDir::new("fw-bookmarks-edit");
    let dir = tmp.path();
    assert_eq!(
        ids(&put(
            dir,
            vec![item("a", "A"), item("b", "B"), item("c", "C")]
        ))
        .len(),
        3
    );
    assert_eq!(
        ids(&put(dir, vec![item("c", "C edited"), item("a", "A")])),
        ["c", "a"]
    );
    assert_eq!(BookmarkStore::new(dir).load().unwrap()[0].title, "C edited");
    assert!(ids(&put(dir, Vec::new())).is_empty());
    assert!(ids(&get(dir)).is_empty());
}

#[test]
fn persists_across_reload() {
    let tmp = TempDir::new("fw-bookmarks-reload");
    let body = br#"{"bookmarks":[{"id":"k","title":"T","url":"http://h.io","track":"t","verdict":"build"}]}"#;
    let list = parse_put_body(body).unwrap();
    BookmarkStore::new(tmp.path()).save(&list).unwrap();
    let reloaded = BookmarkStore::new(tmp.path().to_path_buf()).load().unwrap();
    assert_eq!(reloaded, list);
    assert!(reloaded[0].tags.is_empty() && reloaded[0].summary.is_empty());
}

#[test]
fn cap_and_field_limits_reject_without_writing() {
    let tmp = TempDir::new("fw-bookmarks-cap");
    let dir = tmp.path();
    assert_eq!(ids(&put(dir, vec![item("keep", "Keep")])), ["keep"]);
    let over = (0..=MAX_BOOKMARKS).map(|n| item(&format!("id-{n}"), "T"));
    bad(put(dir, over.collect()), 400, "too_many_bookmarks");
    let long_title = json!("x".repeat(MAX_TITLE_LEN + 1));
    bad_field(dir, "title", long_title, "invalid_bookmark_title");
    let tags: Vec<String> = (0..=MAX_TAGS).map(|n| n.to_string()).collect();
    bad_field(dir, "tags", json!(tags), "too_many_bookmark_tags");
    bad(
        raw(dir, &vec![b' '; MAX_BODY_BYTES + 1]),
        413,
        "payload_too_large",
    );
    assert_eq!(ids(&get(dir)), ["keep"]);
}

#[test]
fn malformed_or_invalid_input_is_400() {
    let tmp = TempDir::new("fw-bookmarks-bad");
    let dir = tmp.path();
    bad(raw(dir, br#"{"bookmarks": ["#), 400, "invalid_json");
    bad(raw(dir, b""), 400, "empty_body");
    bad(raw(dir, br#"{"items":[]}"#), 400, "invalid_request");
    bad_field(dir, "color", json!("red"), "invalid_request");
    bad_field(dir, "verdict", json!("maybe"), "invalid_request");
    bad(
        put(dir, vec![item("a", "A"), item("a", "B")]),
        400,
        "duplicate_bookmark_id",
    );
    bad_field(dir, "id", json!("bad id"), "invalid_bookmark_id");
    bad_field(dir, "title", json!("   "), "invalid_bookmark_title");
    bad_field(dir, "tags", json!(["x", "x"]), "duplicate_bookmark_tag");
    for url in [
        "javascript:alert(1)",
        "https:///x",
        "ftp://h",
        "https://h/ x",
        "https://?q",
        "https://user:pass@example.com",
        "https://example.com:99999",
        "https://example.com:0",
    ] {
        bad_field(dir, "url", json!(url), "invalid_bookmark_url");
    }
    bad(raw(dir, b"[[]]"), 400, "invalid_request");
    assert!(!dir.join(BOOKMARKS_FILE_NAME).exists());
}

#[test]
fn corrupt_store_is_reported_not_reset() {
    let tmp = TempDir::new("fw-bookmarks-corrupt");
    let path = tmp.path().join(BOOKMARKS_FILE_NAME);
    let stale = br#"{"version":9,"bookmarks":[]}"#;
    storage::atomic_with(&path, None, |file| file.write_all(stale)).unwrap();
    bad(get(tmp.path()), 500, "bookmarks_store_corrupt");
}

#[test]
fn peer_reconcile_rejects_authority_and_ignores_free_text() {
    use crate::backlog::{Entry, Ledger};
    use crate::peer_reconcile::{Error, View};
    use crate::toggles::{FleetSharingConfig, PeerSharingOverrides};
    let tmp = TempDir::new("fw-replica");
    let dir = tmp.path();
    let mut db = Ledger::open(dir).unwrap();
    let store = BookmarkStore::new(dir);
    let mut sharing = FleetSharingConfig::default();
    sharing.shared_project_ids.push("shared".into());
    let snapshot = |cfg: &FleetSharingConfig, ledger: &Ledger| {
        let rows = crate::http::peers::reconciliation::project(
            cfg, "peer", ("shared", "fw"), "origin", ledger, Some(&store),
        )?;
        let mut view = View::default();
        view.refresh(rows, 1)?;
        Ok::<_, Error>(view.replica)
    };
    assert_eq!(snapshot(&sharing, &db), Err(Error::Disabled));
    sharing.peers.insert(
        "peer".into(),
        PeerSharingOverrides {
            services: Some(true),
            ..Default::default()
        },
    );
    let empty = snapshot(&sharing, &db).unwrap();
    let mut entry = Entry {
        repo: "fw".into(),
        title: "title".into(),
        branch: Some("branch".into()),
        priority: Some("P1".into()),
        ..Default::default()
    };
    db.upsert(&entry).unwrap();
    let queue = snapshot(&sharing, &db).unwrap();
    assert_ne!(queue, empty);
    entry.notes = Some("lease secret token policy".into());
    db.upsert(&entry).unwrap();
    assert_eq!(queue, snapshot(&sharing, &db).unwrap());
    assert_eq!(put(dir, vec![item("a", "title")]).status, 200);
    let clean = snapshot(&sharing, &db).unwrap();
    assert_ne!(clean, queue);
    for field in ["lease", "claim_lease_id", "secret", "token", "policy"] {
        let mut dirty = item("a", "title");
        dirty[field] = json!("sensitive");
        assert_eq!(put(dir, vec![dirty]).status, 400);
        assert_eq!(clean, snapshot(&sharing, &db).unwrap());
    }
    let mut altered = item("a", "secret");
    altered["summary"] = json!("policy");
    altered["url"] = json!("https://example.com/?token=private");
    assert_eq!(put(dir, vec![altered]).status, 200);
    let after = snapshot(&sharing, &db).unwrap();
    assert_eq!(clean, after);
    assert_eq!(clean.fingerprint(), after.fingerprint());
}
