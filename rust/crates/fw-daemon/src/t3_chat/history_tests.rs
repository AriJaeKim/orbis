use super::*;
use crate::http::parse_head;

const THREAD: &str = "t:1";
const NESTED: &str = "node%3A42:part";
const EXPAND: &str = "/messages/node%253A42%3Apart";

fn fixture() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE orchestration_v2_projection_threads(thread_id PRIMARY KEY,payload_json);
         INSERT INTO orchestration_v2_projection_threads VALUES('t:1','{\"lineage\":{\"parentThreadId\":\"t:parent\"}}');
         CREATE TABLE orchestration_v2_projection_messages(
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
fn saved_clipping_keeps_lineage_and_image_only_rows_at_zero_bytes_left() {
    let db = fixture();
    insert(&db, "old", 1, "older text");
    insert(&db, "img", 2, "");
    insert(&db, NESTED, 3, "界界![later](/v1/uploads/att-1.webp)");
    let saved = saved_detail(&db, THREAD, 32 * 1024).unwrap().unwrap();
    let query = "limit=3&max_bytes=5";
    let page = RecentPage::parse(query).unwrap();
    let current = page.read(&db, THREAD);
    assert_eq!(current["messages"].as_array().unwrap().len(), 2);
    assert_eq!(current["messages"][0]["message_id"], "img");
    assert_eq!(current["messages"][1]["content"], "界");
    assert_eq!(current["messages"][1]["image_refs"].as_array().unwrap().len(), 1);
    assert_eq!(current["parent_thread_id"], "t:parent");
    assert_eq!(current["next_before_id"], "img");
    assert!(saved_tail_matches(&saved, &current, &page));
    let mut expected = current;
    expected["detached"] = json!(true);
    assert_eq!(detached(&saved, &format!("?{query}")), expected);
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
    let page = RecentPage::parse("").unwrap();
    assert!(saved_tail_matches(&saved, &live, &page));
    // Pre-upgrade rows are still readable but should be replaced on a live poll.
    assert_eq!(detached(&recent, EXPAND), *row);
    assert!(!saved_tail_matches(&recent, &live, &page));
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
        &saved,
        &latest,
        &RecentPage::parse("max_chars=2").unwrap()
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
    let page = RecentPage::parse("").unwrap();
    let empty = page.read(&db, THREAD);
    assert!(!saved_tail_matches(&saved, &empty, &page));
    assert!(saved_tail_matches(&empty, &empty, &page));
    insert(&db, NESTED, 1, &format!("{}NEW!", "abc ".repeat(9_999)));
    let poll = detail(&db, THREAD, &Page::default()).unwrap();
    let latest = poll["messages"].as_array().unwrap();
    assert_eq!(
        detached(&saved, "")["messages"][0]["content"],
        latest[0]["content"]
    );
    assert!(!saved_tail_matches(&saved, &poll, &page));
    let fresh = saved_detail(&db, THREAD, 100_000).unwrap().unwrap();
    assert!(
        detached(&fresh, EXPAND)["content"]
            .as_str()
            .unwrap()
            .ends_with("NEW!")
    );
    assert!(saved_tail_matches(&fresh, &poll, &page));
}

#[test]
fn saved_tail_needs_the_same_page_boundary_even_when_all_visible_rows_match() {
    let db = fixture();
    for at in 0..11 {
        insert(&db, &format!("m{at}"), at, "\u{65e5}\u{1f331}abc");
    }
    let saved = saved_detail(&db, THREAD, 64 * 1024).unwrap().unwrap();
    for query in ["", "limit=1", "max_chars=2&limit=1", "max_bytes=2"] {
        let page = RecentPage::parse(query).unwrap();
        let mut poll = page.read(&db, THREAD);
        assert!(saved_tail_matches(&saved, &poll, &page));
        if query == "max_bytes=2" {
            assert_eq!(poll["messages"][0]["content"], "");
            assert_eq!(poll["messages"][0]["truncated"], true);
        }
        poll["has_more"] = json!(false);
        assert!(!saved_tail_matches(&saved, &poll, &page));
        poll["has_more"] = json!(true);
        poll["next_before_id"] = json!("wrong");
        assert!(!saved_tail_matches(&saved, &poll, &page));
    }
    for query in ["before_id=m5", "before_seq=1", "limit=0", "max_bytes=0"] {
        assert!(RecentPage::parse(query).is_none());
    }
    let page = RecentPage::parse("").unwrap();
    let before = page.read(&db, THREAD);
    db.execute("DELETE FROM orchestration_v2_projection_messages WHERE message_id='m0'", [])
        .unwrap();
    let after = page.read(&db, THREAD);
    assert_eq!(before["messages"], after["messages"]);
    assert!(after["next_before_id"].is_null());
    assert!(!saved_tail_matches(&saved, &after, &page));
    let fresh = saved_detail(&db, THREAD, 64 * 1024).unwrap().unwrap();
    assert!(saved_tail_matches(&fresh, &after, &page));
    assert!(!saved_tail_matches(&fresh, &before, &page));
    assert_eq!(detached(&fresh, "")["messages"], after["messages"]);
}

#[test]
fn bounded_prefix_sweep_detects_interior_changes_without_relying_on_event_timestamps() {
    let db = fixture();
    for at in 0..32 {
        insert(&db, &format!("m{at}"), at, "old");
    }
    let saved = saved_detail(&db, THREAD, 64 * 1024).unwrap().unwrap();
    let rows = saved["messages"].as_array().unwrap();
    let check = |end| check_saved_prefix(&db, THREAD, rows, end).unwrap();
    assert_eq!(check(22), Some(12));
    assert_eq!(check(12), Some(2));
    assert_eq!(check(2), Some(0));
    db.execute(
        "UPDATE orchestration_v2_projection_messages
         SET payload_json=json_set(payload_json,'$.text','new') WHERE message_id='m5'",
        [],
    ).unwrap();
    assert_eq!(check(22), Some(12));
    assert_eq!(check(12), None);
    db.execute("DELETE FROM orchestration_v2_projection_messages WHERE message_id='m0'", [])
        .unwrap();
    assert_eq!(check(22), None);
}

#[test]
fn detail_metadata_exposes_allowlisted_runtime_mode() {
    let db = fixture();
    for mode in [
        json!("approval-required"),
        json!("auto-accept-edits"),
        json!("auto"),
        json!("full-access"),
        json!("unknown"),
        json!(42),
        json!({}),
        Value::Null,
    ] {
        let expected = match mode.as_str() {
            Some("unknown") | None => Value::Null,
            _ => mode.clone(),
        };
        let payload = if mode.is_null() {
            json!({})
        } else {
            json!({"runtimeMode":mode})
        };
        db.execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json=?1",
            [payload.to_string()],
        )
        .unwrap();
        let data = detail_metadata(&db, THREAD, &Page::default()).unwrap();
        assert_eq!(data.get("runtime_mode"), Some(&expected));
    }
}

#[test]
fn detail_metadata_projects_claude_idle_compaction_window() {
    let db = Connection::open_in_memory().unwrap();
    let at = |minutes: i64| {
        let time = chrono::Utc::now() + chrono::Duration::minutes(minutes);
        time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    };
    let (used, expires) = (at(-10), at(50));
    db.execute_batch(&format!(
        "CREATE TABLE orchestration_v2_projection_threads(
            thread_id,active_provider_thread_id,deleted_at,archived_at,payload_json);
         INSERT INTO orchestration_v2_projection_threads VALUES('t:1','pt',NULL,NULL,
            '{{\"providerInstanceId\":\"claude-main\",\"lineage\":{{\"parentThreadId\":null}}}}');
         CREATE TABLE orchestration_v2_projection_runs(run_id,thread_id,ordinal,status,
            completed_at,provider_instance_id,provider_thread_id,payload_json);
         INSERT INTO orchestration_v2_projection_runs VALUES
            ('run-1','t:1',1,'completed','{used}','claude-main','pt',
             '{{\"startedAt\":\"{used}\",\"userMessageId\":\"m-1\"}}'),
            ('run-2','t:1',2,'cancelled','{used}','claude-main','pt','{{\"userMessageId\":\"m-2\"}}');
         CREATE TABLE orchestration_v2_projection_messages(message_id,thread_id,payload_json);
         INSERT INTO orchestration_v2_projection_messages VALUES('m-1','t:1','{{\"text\":\"go\"}}');
         CREATE TABLE orchestration_v2_projection_provider_threads(
            provider_thread_id,driver,provider_instance_id,payload_json);
         INSERT INTO orchestration_v2_projection_provider_threads
            VALUES('pt','claudeAgent','claude-main','{{\"pendingBackgroundTasks\":[]}}');
         CREATE TABLE orchestration_v2_projection_provider_turns(
            provider_thread_id,ordinal,payload_json);
         INSERT INTO orchestration_v2_projection_provider_turns VALUES('pt',1,
            '{{\"tokenUsage\":{{\"usedTokens\":200000,\"updatedAt\":\"{used}\",
               \"promptCacheExpiresAt\":\"{expires}\"}}}}');
         CREATE TABLE orchestration_v2_projection_runtime_requests(thread_id,status,resolved_at);
         CREATE TABLE orchestration_v2_projection_context_transfers(target_thread_id,type,status);
         CREATE TABLE orchestration_v2_projection_subagents(
            subagent_id,thread_id,status,updated_at,payload_json,child_thread_id,completed_at);"
    ))
    .unwrap();
    let window = || {
        let data = detail_metadata(&db, THREAD, &Page::default()).unwrap();
        data.get("idle_compaction_window").cloned()
    };
    let end_ms = chrono::DateTime::parse_from_rfc3339(&expires).unwrap().timestamp_millis();
    let start_ms = end_ms - crate::idle_compaction::LEAD_MS;
    let expected = Some(json!({"run_id":"run-1","start_ms":start_ms,"end_ms":end_ms}));
    assert_eq!(window(), expected);

    // Each of these makes the thread busy, small, cold, unreadable or not a Claude thread.
    for blocker in [
        "INSERT INTO orchestration_v2_projection_runtime_requests VALUES('t:1','pending',NULL)",
        "INSERT INTO orchestration_v2_projection_subagents(thread_id,status) VALUES('t:1','running')",
        "INSERT INTO orchestration_v2_projection_context_transfers VALUES('t:1','merge_back','pending')",
        "UPDATE orchestration_v2_projection_runs SET status='running',completed_at=NULL",
        "UPDATE orchestration_v2_projection_provider_threads SET driver='codex'",
        "UPDATE orchestration_v2_projection_provider_threads
            SET payload_json='{\"pendingBackgroundTasks\":[{}]}'",
        "UPDATE orchestration_v2_projection_provider_turns
            SET payload_json=json_set(payload_json,'$.tokenUsage.usedTokens',199999)",
        "UPDATE orchestration_v2_projection_provider_turns SET payload_json=json_set(
            payload_json,'$.tokenUsage.promptCacheExpiresAt','2020-01-01T00:00:00.000Z')",
        "UPDATE orchestration_v2_projection_threads SET archived_at='2026-01-01T00:00:00.000Z'",
        "DROP TABLE orchestration_v2_projection_context_transfers",
    ] {
        db.execute_batch(&format!("SAVEPOINT blocked; {blocker}")).unwrap();
        assert_eq!(window(), None, "{blocker}");
        db.execute_batch("ROLLBACK TO blocked; RELEASE blocked").unwrap();
    }
    assert_eq!(window(), expected);

    // A newer usage report that is incomplete hides the hint. The older one is not reused.
    db.execute(
        "INSERT INTO orchestration_v2_projection_provider_turns SELECT provider_thread_id,2,
            payload_json FROM orchestration_v2_projection_provider_turns",
        [],
    )
    .unwrap();
    assert_eq!(window(), expected);
    for damage in [
        "json_remove(payload_json,'$.tokenUsage.usedTokens')",
        "json_set(payload_json,'$.tokenUsage.usedTokens',-1)",
        "json_set(payload_json,'$.tokenUsage.usedTokens','many')",
        "json_remove(payload_json,'$.tokenUsage.updatedAt')",
        "json_set(payload_json,'$.tokenUsage.updatedAt','not a time')",
        "json_remove(payload_json,'$.tokenUsage.promptCacheExpiresAt')",
        "json_set(payload_json,'$.tokenUsage.promptCacheExpiresAt','not a time')",
        "json_set(payload_json,'$.tokenUsage',json('{}'))",
    ] {
        db.execute_batch(&format!(
            "SAVEPOINT damaged; UPDATE orchestration_v2_projection_provider_turns
                SET payload_json={damage} WHERE ordinal=2"
        ))
        .unwrap();
        assert_eq!(window(), None, "{damage}");
        db.execute_batch("ROLLBACK TO damaged; RELEASE damaged").unwrap();
    }
    assert_eq!(window(), expected);
}

mod image_ref_tests {
    use super::*;

    #[test]
    fn only_omitted_managed_images_are_promoted() {
        let route = fw_contract::ROUTE_MEDIA_LOCAL;
        let attached = attachment_path("already-attached");
        let visible = "![visible](media/here.png)";
        let text = format!(
            "{visible}\n![duplicate]({route}?path=media%2Fhere.png)\n\
             [attached]({attached})\n![bad]({attached}?key=value)\n\
             ![external](https://example.com/media/photo.png)\n![private](/private/unmanaged/x.png)\n\
             ![private]({route}?path=C%3A%2FUsers%2Fname%2Fa.png)\n\
             ![escape]({route}?path=media%2F..%2Fx.png)\n![bad](media/x.svg)\n\
             ![bad]({route}?path=media%2F%73k-123456789012345678901234.png)\n\
             ~~~\n![sample](media/code.png)\n~~~\n\
             ![private label](/v1/uploads/att-1.webp)\n\
             [same]({route}?path=%2Fv1%2Fuploads%2Fatt-1.webp)"
        );
        let mut item = json!({"attachments":[{"url":attached}]});
        add_image_refs(&mut item, &redact_secrets_only(&text), visible);
        assert_eq!(
            item["image_refs"],
            json!([format!("{route}?path=%2Fv1%2Fuploads%2Fatt-1.webp")])
        );
        let mut full = json!({});
        add_image_refs(&mut full, &text, &text);
        assert!(full.get("image_refs").is_none());
    }

    #[test]
    fn byte_clipping_keeps_bounded_refs_without_changing_revision_or_text() {
        let db = Connection::open_in_memory().unwrap();
        let links = (0..20)
            .map(|n| format!("![image]({})\n", attachment_path(&format!("a{n}"))))
            .collect::<String>();
        let text = format!("界界{links}");
        let read = |budget| {
            db.query_row("SELECT 't','m','assistant',1,?1,0,NULL", [&text], |row| {
                message(row, None, budget)
            })
            .unwrap()
        };
        let (small, charged) = read(5);
        let (full, _) = read(MAX_MESSAGE_BYTES);
        assert_eq!(charged, 5);
        assert_eq!(small["content"], "界");
        assert_eq!(small["truncated"], true);
        assert_eq!(
            small["image_refs"].as_array().unwrap().len(),
            MAX_MESSAGE_ATTACHMENTS
        );
        assert_eq!(small["content_revision"], full["content_revision"]);
        assert_eq!(full["content"], text);
        assert!(full.get("image_refs").is_none());
    }
}
