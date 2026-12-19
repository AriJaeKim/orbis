use super::*;
use crate::http::parse_head;

const THREAD: &str = "t:1";
const NESTED: &str = "node%3A42:part";
const EXPAND: &str = "/messages/node%253A42%3Apart";

fn fixture() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE orchestration_v2_projection_messages(
            message_id TEXT PRIMARY KEY,thread_id,role,created_at,payload_json);
         CREATE TABLE orchestration_v2_projection_subagents(
            subagent_id,thread_id,status,updated_at,payload_json,child_thread_id,completed_at);",
    )
    .unwrap();
    db
}

fn insert(db: &Connection, id: &str, at: i64, text: &str) {
    let payload = json!({"text":text,"streaming":true,"attachments":[
        {"id":"img-1","type":"image","name":"demo.png","mimeType":"image/png","sizeBytes":42},
        {"id":"ignored","type":"file"}
    ]});
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES(?1,?2,'assistant',?3,?4)",
        params![id, THREAD, at, payload.to_string()],
    )
    .unwrap();
}

fn read(data: &Value, suffix: &str, fallback: &Response) -> Option<Response> {
    let raw = format!("GET /t%3A1{suffix} HTTP/1.1\r\nHost: localhost\r\n\r\n");
    let head = parse_head(raw.as_bytes()).unwrap();
    saved_response(
        &head,
        Target::Thread(&head.path[1..]),
        fallback,
        data.clone(),
    )
}

fn detached(data: &Value, suffix: &str) -> Value {
    let response = read(data, suffix, &error(503, "t3_offline")).unwrap();
    assert_eq!(response.status, 200);
    serde_json::from_slice(&response.body).unwrap()
}

#[test]
fn saved_expansion_recovers_40k_ending_and_matches_live_metadata() {
    let db = fixture();
    let text = format!("{}END!", "abc ".repeat(9_999));
    insert(&db, NESTED, 1, &text);
    let saved = saved_detail(&db, THREAD, 100_000).unwrap().unwrap();
    let live = detail(&db, THREAD, &Page::default()).unwrap();
    let recent = detached(&saved, "");
    assert_eq!(recent["messages"], live["messages"]);
    let row = &recent["messages"][0];
    assert_eq!(row["content"].as_str().unwrap().len(), MESSAGE_CHARS);
    assert_eq!(row["total_chars"], 40_000);
    assert_eq!(row["truncated"], true);
    assert_eq!(row["streaming"], true);
    assert_eq!(row["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(row["attachments"][0]["url"], attachment_path("img-1"));
    let full = detached(&saved, EXPAND);
    assert_eq!(full["content"], text);
    assert_eq!(full["truncated"], false);
    let live_full = Request::Message(THREAD.into(), NESTED.into())
        .read(&db)
        .unwrap();
    assert_eq!(
        full,
        serde_json::from_slice::<Value>(&live_full.body).unwrap()
    );
    let latest = live["messages"].as_array().unwrap();
    assert!(saved_tail_matches(saved, latest, MESSAGE_CHARS));
    // Pre-upgrade rows are still readable but should be replaced on a live poll.
    assert_eq!(detached(&recent, EXPAND), *row);
    assert!(!saved_tail_matches(recent, latest, MESSAGE_CHARS));
}

#[test]
fn missing_ids_and_live_deletions_do_not_return_stale_text() {
    let db = fixture();
    insert(&db, NESTED, 1, "saved");
    let saved = saved_detail(&db, THREAD, 4096).unwrap().unwrap();
    let missing = error(404, "t3_message_not_found");
    let gone = error(404, "t3_thread_not_found");
    assert_eq!(
        read(&saved, "/messages/unknown", &gone),
        Some(missing.clone())
    );
    assert!(read(&saved, EXPAND, &missing).is_none());
    assert_eq!(
        read(&saved, "/messages/node%3A42%3Apart", &gone),
        Some(missing)
    );
    assert!(read(&saved, "/messages/..", &gone).is_none());
    assert!(read(&saved, "/messages/a?max_chars=1", &gone).is_none());
    assert_eq!(read(&saved, EXPAND, &gone).unwrap().status, 200);
}

#[test]
fn utf8_expansion_cap_and_exact_serialized_storage_budget() {
    let db = fixture();
    assert!(saved_detail(&db, THREAD, 0).unwrap().is_none());
    let text = format!("{}🌱", "a".repeat(MAX_MESSAGE_BYTES - 1));
    insert(&db, NESTED, 1, &text);
    let saved = saved_detail(&db, THREAD, MAX_MESSAGE_BYTES * 2)
        .unwrap()
        .unwrap();
    let full = detached(&saved, EXPAND);
    assert_eq!(
        full["content"].as_str().unwrap().len(),
        MAX_MESSAGE_BYTES - 1
    );
    assert_eq!(full["truncated"], true);
    assert_eq!(full["total_chars"], MAX_MESSAGE_BYTES);
    let latest = detached(&saved, "?max_chars=2");
    assert!(saved_tail_matches(
        saved.clone(),
        latest["messages"].as_array().unwrap(),
        2
    ));
    let one = serde_json::to_vec(&saved).unwrap().len();
    assert!(saved_detail(&db, THREAD, one - 1).unwrap().is_none());
    insert(&db, "older", 0, "\"quoted\"\n🌱");
    let both = saved_detail(&db, THREAD, one + 4096).unwrap().unwrap();
    let size = serde_json::to_vec(&both).unwrap().len();
    assert!(saved_detail(&db, THREAD, size - 1).unwrap().is_none());
    assert_eq!(saved_detail(&db, THREAD, size).unwrap(), Some(both));
}

#[test]
fn transcript_keeps_older_pages_and_explicit_cursors_match_live() {
    let db = fixture();
    for at in 0..12 {
        insert(&db, &format!("m{at}"), at, "日🌱abc");
    }
    insert(&db, NESTED, 12, "Bearer example-secret-token-1234567890");
    let saved = saved_detail(&db, THREAD, 64 * 1024).unwrap().unwrap();
    assert!(!saved.to_string().contains("example-secret"));
    assert_eq!(saved["messages"].as_array().unwrap().len(), 13);
    assert_eq!(
        detached(&saved, "?max_chars=2")["messages"][0]["content"],
        "日🌱"
    );
    for query in [
        "limit=2",
        "before_id=node%253A42%3Apart&max_bytes=6",
        "before_id=m11&limit=3&max_chars=2",
        "before_id=m0",
    ] {
        let page = Page::parse(query, false).unwrap();
        let mut expected = detail(&db, THREAD, &page).unwrap();
        expected["detached"] = json!(true);
        assert_eq!(detached(&saved, &format!("?{query}")), expected);
    }
    assert_eq!(
        read(&saved, "?before_id=missing", &error(503, "t3_offline")),
        Some(error(409, "cursor_expired"))
    );
}

#[test]
fn a_same_length_edit_beyond_the_preview_and_an_empty_tail_both_refresh_the_snapshot() {
    let db = fixture();
    insert(&db, NESTED, 1, &format!("{}OLD!", "abc ".repeat(9_999)));
    let saved = saved_detail(&db, THREAD, 100_000).unwrap().unwrap();
    db.execute("DELETE FROM orchestration_v2_projection_messages", [])
        .unwrap();
    assert!(!saved_tail_matches(saved.clone(), &[], MESSAGE_CHARS));
    assert!(saved_tail_matches(
        json!({"messages":[]}),
        &[],
        MESSAGE_CHARS
    ));
    insert(&db, NESTED, 1, &format!("{}NEW!", "abc ".repeat(9_999)));
    let poll = detail(&db, THREAD, &Page::default()).unwrap();
    let latest = poll["messages"].as_array().unwrap();
    assert_eq!(
        detached(&saved, "")["messages"][0]["content"],
        latest[0]["content"]
    );
    assert!(!saved_tail_matches(saved, latest, MESSAGE_CHARS));
    let fresh = saved_detail(&db, THREAD, 100_000).unwrap().unwrap();
    assert!(
        detached(&fresh, EXPAND)["content"]
            .as_str()
            .unwrap()
            .ends_with("NEW!")
    );
    assert!(saved_tail_matches(fresh, latest, MESSAGE_CHARS));
}
