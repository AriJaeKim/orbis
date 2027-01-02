use super::*;
use crate::{storage::tests::TempDir, threads::ThreadStore};
use std::fs;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn send(svc: &SessionService, path: &str, headers: &str) -> Response {
    let raw = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}\r\n");
    let empty = json!({});
    route_with_sessions(
        raw.as_bytes(),
        &Snapshot {
            status: &empty.clone().into(),
            providers: &empty,
        },
        Some(svc),
        Some(&BearerToken::new(TOKEN).unwrap()),
        Utc::now(),
    )
}

fn get(svc: &SessionService, path: &str) -> Response {
    send(svc, path, &format!("Authorization: Bearer {TOKEN}\r\n"))
}

fn body(response: &Response) -> Value {
    assert_eq!(response.status, 200);
    serde_json::from_slice(&response.body).unwrap()
}

fn page<T: serde::Serialize>(
    rows: &[T],
    query: &ThreadsListQuery,
    start: usize,
) -> Result<Vec<u8>, Response> {
    page_as(rows, query, start, |row| row)
}

fn thread(id: &str) -> NewThread {
    NewThread {
        id: Some(id.into()),
        title: id.into(),
        provider: "codex".into(),
        model: "test".into(),
        project_id: Some("alpha.app".into()),
    }
}

#[test]
fn bootstrap_omits_large_history_and_never_reconciles_logs() {
    let root = TempDir::new("fw-summary-large");
    let store = ThreadStore::open(root.path()).unwrap();
    let svc = SessionService::without_runner(store.clone());
    let now = Utc::now();
    let row = store.create_thread(thread("large"), now).unwrap();
    let dir = root.path().join("sessions/threads");
    let path = dir.join("large.messages.jsonl");
    let mut log = Vec::new();
    let content = format!("BODY_SENTINEL_{}", "x".repeat(48 * 1024 - 14));
    for i in 0..64 {
        serde_json::to_writer(
            &mut log,
            &json!({
                "id": format!("msg_{i}"), "role":"user", "created_at":row.created_at,
                "content": content,
            }),
        )
        .unwrap();
        log.push(b'\n');
    }
    // Simulate a committed append with metadata still at zero.
    fs::write(&path, &log).unwrap();
    let summary = "/v1/threads?view=summary";
    assert_eq!(send(&svc, summary, "").status, 401);
    let response = get(&svc, summary);
    let data = body(&response);
    assert_eq!(data["schema_version"], SCHEMA_VERSION);
    assert_eq!(data["has_more"], false);
    assert_eq!(data["next_cursor"], Value::Null);
    assert_eq!(data["threads"][0]["role"], "main");
    assert_eq!(data["threads"][0]["message_count"], 0);
    let large = &data["threads"][1];
    assert_eq!(large["id"], "large");
    for name in [
        "title",
        "provider",
        "model",
        "role",
        "project_id",
        "created_at",
        "updated_at",
        "pinned",
        "starred",
        "archived",
        "message_count",
    ] {
        assert!(large.get(name).is_some(), "{name}");
    }
    assert!(large["message_count"].is_null());
    assert!(large.get("messages").is_none() && large.get("clear_events").is_none());
    assert!(!String::from_utf8_lossy(&response.body).contains("BODY_SENTINEL"));
    assert_eq!(response.header("Cache-Control"), Some("private, no-cache"));
    let tag = response.header("ETag").unwrap();
    let headers = format!("Authorization: Bearer {TOKEN}\r\nIf-None-Match: {tag}\r\n");
    assert_eq!(send(&svc, summary, &headers).status, 304);

    // The bare list is slim too. Message bodies need an explicit view.
    let bare = get(&svc, "/v1/threads");
    assert_eq!(body(&bare)["threads"], data["threads"]);
    assert_eq!(body(&bare)["total"], 2);
    let full = get(&svc, "/v1/threads?view=full");
    assert_eq!(full.status, 200);
    assert!(full.body.len() > 2 * 1024 * 1024);
    assert!(response.body.len() * 100 < full.body.len());
    assert_eq!(
        body(&get(&svc, "/v1/threads/large?full=1"))["thread"]["messages"][63]["content"],
        content
    );

    // Even Main Console must use the metadata path. Neither a corrupt log nor
    // an interrupted clear should trigger a repair while rendering summaries.
    let pending = root.path().join("sessions/clear-events/large.json.pending");
    fs::write(&pending, b"invalid audit").unwrap();
    fs::write(dir.join("main-console.messages.jsonl"), b"bad\nbad\n").unwrap();
    let unchanged = body(&get(&svc, summary));
    assert!(unchanged["threads"][0]["message_count"].is_null());
    assert_eq!(unchanged["threads"][1], *large);
    assert_eq!(fs::read(&pending).unwrap(), b"invalid audit");
    assert_eq!(get(&svc, "/v1/threads").status, 200);
    assert_ne!(get(&svc, "/v1/threads?view=full").status, 200);
}

#[test]
fn cursor_binds_order_filters_and_whole_snapshot() {
    let root = TempDir::new("fw-summary-order");
    let store = ThreadStore::open(root.path()).unwrap();
    let now = Utc::now();
    for id in ["z", "b", "a", "old"] {
        store.create_thread(thread(id), now).unwrap();
    }
    store
        .patch_thread(
            "z",
            ThreadPatch {
                pinned: Some(true),
                starred: Some(true),
                title: Some("Renamed".into()),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .patch_thread(
            "old",
            ThreadPatch {
                archived: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    let svc = SessionService::without_runner(store.clone());
    let list = |q: &str| body(&get(&svc, &format!("/v1/threads?{q}")));
    for filters in [
        "project=alpha.app",
        "archived=false",
        "archived=true",
        "project=none",
    ] {
        let ids = |v: Value| {
            v["threads"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(list(&format!("view=full&{filters}"))),
            ids(list(&format!("view=summary&{filters}")))
        );
    }
    let query = "view=summary&project=alpha.app&archived=false&limit=1";
    let first = list(query);
    let pinned = &first["threads"][0];
    assert_eq!(pinned["id"], "z");
    assert_eq!(pinned["title"], "Renamed");
    assert_eq!(pinned["starred"], true);
    assert_eq!(first["has_more"], true);
    let token = first["next_cursor"].as_str().unwrap();
    assert!(
        token.len() <= 4096
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    );
    assert_eq!(first, list(query));
    let second = list(&format!("cursor={token}&{query}"));
    assert_eq!(second["threads"][0]["id"], "a");
    let last = list(&format!(
        "{query}&cursor={}",
        second["next_cursor"].as_str().unwrap()
    ));
    assert_eq!(last["threads"][0]["id"], "b");
    assert_eq!(last["has_more"], false);
    assert!(last["next_cursor"].is_null());

    let expired = |q: &str, cursor: &str| {
        let r = get(&svc, &format!("/v1/threads?{q}&cursor={cursor}"));
        assert_eq!(r.status, 409);
        let err: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(err["error"]["code"], "cursor_expired");
    };
    expired(&query.replace("alpha.app", "none"), token);
    expired(&query.replace("false", "true"), token);
    expired(&query.replace("limit=1", "limit=2"), token);
    expired(
        query,
        &format!("0000000000000002{}", &token[OFFSET_HEX_LEN..]),
    );
    store
        .patch_thread(
            "b",
            ThreadPatch {
                starred: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    expired(query, token);
    let fresh = list(query);
    store
        .create_thread(thread("inserted"), now + chrono::Duration::seconds(1))
        .unwrap();
    expired(query, fresh["next_cursor"].as_str().unwrap());
}

#[test]
fn list_query_rejects_invalid_modes_and_cursors() {
    for q in [
        "view=",
        "view=unknown",
        "view=full&view=summary",
        "view=full&cursor=abc",
        "view=summary&cursor=",
        "view=summary&cursor=../",
        "view=summary&cursor=x&cursor=y",
        "view=summary&limit=0",
        "view=summary&limit=1001",
        "view=summary&archived=1",
        "view=summary&project=..",
        "include_children=0",
        "view=full&include_children=1",
        "view=summary&include_children=0",
        "view=summary&include_children=true",
        "view=summary&include_children=1&include_children=1",
    ] {
        assert!(threads_list_query(Some(q)).is_err(), "{q}");
    }
    assert!(
        threads_list_query(Some(&format!("view=summary&cursor={}", "a".repeat(4097)))).is_err()
    );
    for token in ["abc", &"0".repeat(CURSOR_LEN), &"_".repeat(CURSOR_LEN)] {
        assert!(cursor_offset(token).is_none());
    }
}

#[test]
fn page_caps_rows_and_escaped_bytes_without_skipping_a_boundary() {
    let root = TempDir::new("fw-summary-bytes");
    let store = ThreadStore::open(root.path()).unwrap();
    let template = store.list_metadata().unwrap().pop().unwrap();
    let mut rows = vec![template; MAX_ROWS + 1];
    for (index, row) in rows.iter_mut().enumerate() {
        row.id = format!("row_{index}");
    }
    let mut query = threads_list_query(Some("view=summary&limit=1000")).unwrap();
    let first: Value = serde_json::from_slice(&page(&rows, &query, 0).unwrap()).unwrap();
    assert_eq!(first["threads"].as_array().unwrap().len(), 250);
    let token = first["next_cursor"].as_str().unwrap();
    query.cursor = Some(token.into());
    let last: Value =
        serde_json::from_slice(&page(&rows, &query, cursor_offset(token).unwrap()).unwrap())
            .unwrap();
    assert_eq!(last["threads"].as_array().unwrap().len(), 1);
    assert_eq!(last["threads"][0]["id"], "row_250");
    assert!(last["next_cursor"].is_null());

    // Simulate oversized legacy metadata, including escaped and multibyte characters.
    query.cursor = None;
    rows.truncate(3);
    rows[0].title = "雪\"\n".repeat(1024);
    let cursor = "0".repeat(CURSOR_LEN);
    let padding = MAX_BYTES - encode(&rows[..2], Some(&cursor), rows.len()).len();
    rows[1].title.push_str(&"a".repeat(padding));
    let exact = page(&rows, &query, 0).unwrap();
    assert_eq!(exact.len(), 512 * 1024);
    let exact: Value = serde_json::from_slice(&exact).unwrap();
    assert_eq!(exact["threads"].as_array().unwrap().len(), 2);
    rows[1].title.push('x');
    let split: Value = serde_json::from_slice(&page(&rows, &query, 0).unwrap()).unwrap();
    assert_eq!(split["threads"].as_array().unwrap().len(), 1);
    query.cursor = Some(split["next_cursor"].as_str().unwrap().into());
    let resumed = page(&rows, &query, 1).unwrap();
    assert!(resumed.len() <= MAX_BYTES);
    let resumed: Value = serde_json::from_slice(&resumed).unwrap();
    assert_eq!(resumed["threads"][0]["id"], "row_1");
    query.cursor = None;
    rows[0].title = "x".repeat(MAX_BYTES);
    assert_eq!(page(&rows, &query, 0).unwrap_err().status, 413);
}

#[test]
fn the_bare_list_resumes_from_its_own_cursor() {
    let root = TempDir::new("fw-summary-bare");
    let store = ThreadStore::open(root.path()).unwrap();
    for id in ["one", "two"] {
        store.create_thread(thread(id), Utc::now()).unwrap();
    }
    let svc = SessionService::without_runner(store);
    for query in ["limit=1", "limit=1&include_children=1"] {
        let first = body(&get(&svc, &format!("/v1/threads?{query}")));
        let token = first["next_cursor"].as_str().unwrap();
        let second = get(&svc, &format!("/v1/threads?{query}&cursor={token}"));
        assert_eq!(second.status, 200);
        assert_ne!(first["threads"][0]["id"], body(&second)["threads"][0]["id"]);
    }
}

#[test]
fn children_are_opt_in_and_never_load_parent_history() {
    let root = TempDir::new("fw-summary-delegate");
    let store = ThreadStore::open(root.path()).unwrap();
    let now = Utc::now();
    store.create_thread(thread("parent"), now).unwrap();
    let svc = SessionService::without_runner(store.clone());
    let list = |suffix: &str| body(&get(&svc, &format!("/v1/threads?view=summary{suffix}")));
    let before = list("&limit=1");
    let token = before["next_cursor"].as_str().unwrap();
    // Even when there are no child links, cursors cannot cross modes.
    let switched = format!("/v1/threads?view=summary&include_children=1&limit=1&cursor={token}");
    assert_eq!(get(&svc, &switched).status, 409);
    let opted_in = list("&include_children=1&limit=1");
    let prior = opted_in["next_cursor"].as_str().unwrap();
    store
        .create_delegate(
            crate::threads::NewDelegate {
                id: Some("worker".into()),
                parent_thread_id: "parent".into(),
                provider: "codex".into(),
                model: "test".into(),
                worktree: None,
            },
            now,
        )
        .unwrap();
    assert_eq!(list("&limit=1"), before);
    let stale = format!("/v1/threads?view=summary&include_children=1&limit=1&cursor={prior}");
    assert_eq!(get(&svc, &stale).status, 409);
    let fresh = list("&include_children=1&limit=1");
    let next = fresh["next_cursor"].as_str().unwrap();
    let second = list(&format!("&include_children=1&limit=1&cursor={next}"));
    assert_eq!(second["threads"][0]["id"], "delegate:worker");
    let log = root.path().join("sessions/threads/parent.messages.jsonl");
    fs::write(&log, b"invalid history\n").unwrap();
    for filter in ["", "&archived=false"] {
        let native = list(filter);
        let mixed = list(&format!("{filter}&include_children=1"));
        let rows = mixed["threads"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], native["threads"][0]);
        assert_eq!(rows[1]["id"], "delegate:worker");
        assert_eq!(rows[1]["parent_thread_id"], "parent");
        assert_eq!(rows[1]["source"], "delegate");
        assert!(rows[1].get("messages").is_none());
        assert_eq!(rows[2], native["threads"][1]);
    }
    for filter in ["&archived=true", "&project=alpha.app"] {
        assert_eq!(list(filter), list(&format!("{filter}&include_children=1")));
    }
    assert_eq!(fs::read(log).unwrap(), b"invalid history\n");
}

#[test]
fn mixed_pages_deduplicate_before_slicing_and_expire_on_child_drift() {
    let root = TempDir::new("fw-summary-mixed");
    let store = ThreadStore::open(root.path()).unwrap();
    store.create_thread(thread("later"), Utc::now()).unwrap();
    let rows = store.list_summaries(None, None).unwrap();
    let mut links = vec![
        json!({"id":"later"}),
        json!({"id":"t3:a","source":"t3","parent_thread_id":"t3:p","updated_at":42}),
        json!({"id":"t3:a","title":"duplicate"}),
        json!({"id":"t3:bad","messages":[]}),
        json!({"id":"delegate:b","source":"delegate","parent_thread_id":"later"}),
        json!({"id":"t3:c","source":"t3","parent_thread_id":"t3:p","updated_at":1}),
    ];
    // The bare list keeps its old order: every thread, then the links.
    assert!(threads_list_query(None).unwrap().children_last);
    let last = serde_json::to_value(arrange(&rows, &links, true)).unwrap();
    let ids: Vec<_> = last.as_array().unwrap().iter().map(|row| &row["id"]).collect();
    assert_eq!(ids, ["main-console", "later", "t3:a", "delegate:b", "t3:c"]);
    let mixed = arrange(&rows, &links, false);
    let mut query = threads_list_query(Some("include_children=1&limit=1&view=summary")).unwrap();
    let mut first_token = None;
    for (index, id) in ["main-console", "t3:a", "later", "delegate:b", "t3:c"]
        .iter()
        .enumerate()
    {
        let start = query.cursor.as_deref().and_then(cursor_offset).unwrap_or(0);
        assert_eq!(start, index);
        let data: Value = serde_json::from_slice(&page(&mixed, &query, start).unwrap()).unwrap();
        assert_eq!(data["threads"].as_array().unwrap().len(), 1);
        assert_eq!(data["threads"][0]["id"], *id);
        query.cursor = data["next_cursor"].as_str().map(str::to_owned);
        if index == 0 {
            first_token = query.cursor.clone();
        }
    }
    assert!(query.cursor.is_none());
    query.cursor = first_token;
    links[5]["updated_at"] = json!(2);
    let changed = arrange(&rows, &links, false);
    assert_eq!(page(&changed, &query, 1).unwrap_err().status, 409);
}

#[test]
fn child_rows_share_native_row_and_escaped_byte_limits() {
    let root = TempDir::new("fw-summary-child-bounds");
    let store = ThreadStore::open(root.path()).unwrap();
    let mut rows = vec![store.list_metadata().unwrap().pop().unwrap(); MAX_ROWS];
    for (i, row) in rows.iter_mut().enumerate() {
        row.id = format!("native_{i}");
    }
    let mut links = [json!({"id":"t3:a","title":"x"})];
    let mut query = threads_list_query(Some("view=summary&include_children=1")).unwrap();
    let first = page(&arrange(&rows, &links, false), &query, 0).unwrap();
    let data: Value = serde_json::from_slice(&first).unwrap();
    assert_eq!(data["threads"].as_array().unwrap().len(), MAX_ROWS);
    assert_eq!(data["has_more"], true);

    rows.truncate(2);
    links[0]["title"] = json!("雪\n\"".repeat(1024));
    let cursor = "0".repeat(CURSOR_LEN);
    let size = encode(&arrange(&rows, &links, false)[..2], Some(&cursor), 3).len();
    rows[0].title.push_str(&"x".repeat(MAX_BYTES - size + 1));
    let mixed = arrange(&rows, &links, false);
    let split: Value = serde_json::from_slice(&page(&mixed, &query, 0).unwrap()).unwrap();
    assert_eq!(split["threads"].as_array().unwrap().len(), 1);
    query.cursor = Some(split["next_cursor"].as_str().unwrap().to_owned());
    let resumed = page(&mixed, &query, 1).unwrap();
    assert!(resumed.len() <= MAX_BYTES);
    let data: Value = serde_json::from_slice(&resumed).unwrap();
    assert_eq!(data["threads"][0], links[0]);
    assert_eq!(data["threads"][1]["id"], "native_1");
    assert_eq!(data["has_more"], false);
}

#[test]
fn byte_limited_summary_resumes_at_first_whole_row_that_did_not_fit() {
    let rows = [json!({"id":"one","title":"界\"".repeat(40000)}),
                json!({"id":"two","title":"界\"".repeat(40000)})];
    let mut query = threads_list_query(Some("max_bytes=262144")).unwrap();
    let first = page(&rows, &query, 0).ok().unwrap();
    assert!(first.len() <= 262144);
    let decoded: Value = serde_json::from_slice(&first).unwrap();
    assert_eq!(decoded["threads"], json!([rows[0]]));
    query.cursor = Some(decoded["next_cursor"].as_str().unwrap().into());
    let second = page(&rows, &query, 1).ok().unwrap();
    let decoded: Value = serde_json::from_slice(&second).unwrap();
    assert_eq!(decoded["threads"], json!([rows[1]]));
    assert_eq!(decoded["has_more"], false);
    for invalid in ["max_bytes=0", "max_bytes=1&max_bytes=2", "view=full&max_bytes=5"] {
        assert!(threads_list_query(Some(invalid)).is_err());
    }
}

#[test]
fn empty_page_envelope_is_held_to_max_bytes() {
    let query = |max_bytes| ThreadsListQuery {
        max_bytes: Some(max_bytes),
        summary: true,
        ..Default::default()
    };
    let rows: [u8; 0] = [];
    let size = page(&rows, &query(usize::MAX), 0).ok().unwrap().len();
    assert_eq!(page(&rows, &query(size), 0).ok().unwrap().len(), size);
    let refused = page(&rows, &query(size - 1), 0).err().unwrap();
    assert_eq!(refused.status, 413);
}
