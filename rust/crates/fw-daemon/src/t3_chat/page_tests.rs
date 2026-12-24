// Included in `t3_chat_pagination`. Slim pages must be exact slices of the full history.
fn ids(rows: &Value) -> Vec<String> {
    rows.as_array().unwrap().iter().map(|row| row["message_id"].as_str().unwrap().to_owned()).collect()
}

/// Several messages share each timestamp, so only the full key orders them.
fn long_thread() -> (Fixture, Vec<String>) {
    let f = Fixture::new();
    let mut all = Vec::new();
    for i in 0..57 {
        let id = format!("m{i:03}");
        f.insert("t:1", &id, &format!("2026-01-01T00:00:{:02}Z", i / 4), &format!("text {i}"));
        all.push(id);
    }
    (f, all)
}

#[test]
fn tail_and_before_walk_the_whole_history_without_gaps() {
    let (f, all) = long_thread();
    let latest = f.json(&format!("{THREAD}?tail=10"));
    assert_eq!(latest, f.json(&format!("{THREAD}?limit=10")));
    assert_eq!(ids(&latest["messages"]), all[47..]);
    assert!(latest.get("next_since_position").is_none());
    let (mut seen, mut page) = (ids(&latest["messages"]), latest);
    while let Some(before) = page["next_before_id"].as_str().map(str::to_owned) {
        page = f.json(&format!("{THREAD}?limit=10&before={before}"));
        assert_eq!(page, f.json(&format!("{THREAD}?limit=10&before_id={before}")));
        assert!(page["messages"].as_array().unwrap().len() <= 10);
        seen.splice(0..0, ids(&page["messages"]));
    }
    assert_eq!(seen, all);
}

#[test]
fn since_position_returns_every_newer_message_once() {
    let (f, all) = long_thread();
    let (mut seen, mut anchor) = (Vec::new(), all[0].clone());
    loop {
        let page = f.json(&format!("{THREAD}?limit=7&since_position={anchor}"));
        let rows = ids(&page["messages"]);
        assert!(rows.len() <= 7);
        seen.extend(rows);
        assert_eq!(page["traces"], json!([]));
        let Some(next) = page["next_since_position"].as_str() else { break };
        next.clone_into(&mut anchor);
    }
    assert_eq!(seen, all[1..]);
    let last = all.last().unwrap();
    let path = format!("{THREAD}?since_position={last}");
    assert_eq!(f.json(&path)["messages"], json!([]));
    f.insert("t:1", "newest", "2026-01-02T00:00:00Z", "hello");
    assert_eq!(ids(&f.json(&path)["messages"]), ["newest"]);
}

#[test]
fn since_position_keeps_messages_that_exceed_the_byte_budget_for_the_next_page() {
    let f = Fixture::new();
    f.insert("t:1", "a", STAMP, "start");
    for id in ["b", "c", "d"] {
        f.insert("t:1", id, STAMP, &"x".repeat(60));
    }
    let first = f.json(&format!("{THREAD}?max_bytes=100&since_position=a"));
    assert_eq!(ids(&first["messages"]), ["b"]);
    assert_eq!(first["next_since_position"], "b");
    let second = f.json(&format!("{THREAD}?max_bytes=120&since_position=b"));
    assert_eq!(ids(&second["messages"]), ["c", "d"]);
    assert_eq!(second["next_since_position"], Value::Null);
}

#[test]
fn slim_parameters_reject_unknown_anchors_and_mixed_directions() {
    let (f, _) = long_thread();
    for query in ["since_position=missing", "before=missing"] {
        assert_eq!(f.request(&format!("{THREAD}?{query}")).status, 409, "{query}");
    }
    for query in [
        "tail=0", "tail=101", "tail=5&limit=5", "tail=5&before=m001", "before=m001&before_id=m001",
        "since_position=m001&before=m002", "tail=5&since_position=m001", "view=other", "view=full&view=full",
        "before_seq=1&view=summary", "limit=%2B5",
    ] {
        assert_eq!(f.request(&format!("{THREAD}?{query}")).status, 400, "{query}");
    }
    for query in ["limit=0", "limit=101", "limit=x", "view=other", "offset=0&offset=0", "tail=1", "offset=+0",
        "offset=", "limit=+5", "limit="] {
        let path = format!("/v1/integrations/t3/threads?{query}");
        assert_eq!(f.request(&path).status, 400, "{query}");
    }
}

#[test]
fn list_pages_and_summaries_are_slices_of_the_full_list() {
    let f = Fixture::new();
    f.insert("t2", "reply", STAMP, "Done");
    let list = "/v1/integrations/t3/threads";
    let full = f.json(list);
    assert_eq!(full, f.json(&format!("{list}?offset=0")));
    assert_eq!(full, f.json(&format!("{list}?limit=100&view=full")));
    let first = f.json(&format!("{list}?limit=1"));
    let second = f.json(&format!("{list}?limit=1&offset=1"));
    assert_eq!(first["next_offset"], 1);
    assert_eq!(second["next_offset"], Value::Null);
    assert_eq!(json!([first["threads"][0], second["threads"][0]]), full["threads"]);
    let mut expected = full;
    assert_eq!(expected["threads"][0]["recent_outputs"][0]["text"], "Done");
    for row in expected["threads"].as_array_mut().unwrap() {
        row["recent_outputs"] = json!([]);
    }
    assert_eq!(f.json(&format!("{list}?view=summary")), expected);
}

#[test]
fn summary_detail_shortens_long_messages_and_omits_traces() {
    let f = Fixture::new();
    f.insert("t:1", "long", STAMP, &"x".repeat(5000));
    f.db.execute("INSERT INTO orchestration_v2_projection_turn_items VALUES(
        'i','t:1',1,'reasoning','completed',1,'{\"text\":\"thinking\"}')", []).unwrap();
    let full = f.json(THREAD);
    let slim = f.json(&format!("{THREAD}?view=summary"));
    assert_eq!(slim["traces"], json!([]));
    assert_eq!(full["messages"][0]["truncated"], false);
    assert_eq!(slim["messages"][0]["truncated"], true);
    assert_eq!(slim["messages"][0]["content"].as_str().unwrap().len(), PREVIEW_CHARS);
    assert_eq!(slim["messages"][0]["total_chars"], 5000);
}

#[test]
fn warm_reads_follow_every_commit_and_status_change() {
    let f = Fixture::new();
    let list = "/v1/integrations/t3/threads";
    f.insert("t:1", "m1", STAMP, "one");
    for _ in 0..2 {
        assert_eq!(ids(&f.json(THREAD)["messages"]), ["m1"]);
        assert_eq!(f.json(list)["threads"].as_array().unwrap().len(), 2);
    }
    f.insert("t:1", "m2", "2026-01-02T00:00:00Z", "two");
    assert_eq!(ids(&f.json(THREAD)["messages"]), ["m1", "m2"]);
    f.db.execute("UPDATE orchestration_v2_projection_messages SET payload_json='{\"text\":\"edited\"}' WHERE message_id='m2'", []).unwrap();
    assert_eq!(f.json(THREAD)["messages"][1]["content"], "edited");
    f.db.execute("UPDATE orchestration_v2_projection_threads SET deleted_at=1 WHERE thread_id='t:1'", []).unwrap();
    assert_eq!(f.request(THREAD).status, 404);
    assert_eq!(f.json(list)["threads"].as_array().unwrap().len(), 1);
}
