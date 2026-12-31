use super::*;
use serde_json::json;

fn message() -> Value {
    json!({"id": "m", "role": "user", "content": "question", "created_at": "2026-12-19T00:00:00Z"})
}

#[test]
fn receipt_validates_thread_and_committed_message_without_requiring_history() {
    let payload = json!({"id":"m", "role":"user", "content":"question", "response_view":"receipt"});
    let reply = json!({
        "message": message(),
        "receipt": {"thread_id": "chat", "message_count": 200, "updated_at":"2026-12-19T00:00:00Z"}
    });
    let accept = |v: &Value| valid_append_reply(v.as_object().unwrap(), "chat", &payload, true);
    assert!(accept(&reply));
    assert!(!valid_append_reply(reply.as_object().unwrap(), "chat", &payload, false));
    for (field, invalid) in [
        ("/message/id", json!("other")), ("/message/role", json!("assistant")),
        ("/message/content", json!(null)), ("/receipt/thread_id", json!("different")),
        ("/receipt/updated_at", json!(0)), ("/receipt/message_count", json!(0)),
    ] {
        let mut bad = reply.clone();
        *bad.pointer_mut(field).unwrap() = invalid;
        assert!(!accept(&bad), "{field}");
    }
}

#[test]
fn detail_requires_complete_thread_and_consistent_progressing_cursor() {
    let page = json!({
        "thread": {
            "id":"chat", "title":"Chat", "provider":"codex", "model":"test",
            "created_at":"2026-12-19T00:00:00Z", "updated_at":"2026-12-19T00:00:00Z",
            "messages":[message()]
        },
        "older_cursor":"aabb", "has_more":true
    });
    let accept = |v: &Value| valid_page(v.as_object().unwrap(), "chat", Some("ccdd"));
    assert!(accept(&page));
    for key in ["messages", "id", "title", "provider", "model", "created_at", "updated_at"] {
        let mut bad = page.clone();
        bad["thread"].as_object_mut().unwrap().remove(key);
        assert!(!accept(&bad), "{key}");
    }
    for (field, invalid) in [
        ("/thread/id", json!("different")), ("/thread/messages", json!([])),
        ("/thread/messages", json!([message(), message()])),
        ("/thread/messages/0/role", json!("invalid")), ("/thread/messages/0/content", json!({})),
        ("/older_cursor", json!("CCDD")), ("/older_cursor", json!("xyz")),
        ("/older_cursor", json!(null)), ("/has_more", json!(false)),
    ] {
        let mut bad = page.clone();
        *bad.pointer_mut(field).unwrap() = invalid;
        assert!(!accept(&bad), "{field}");
    }
    let mut empty = page;
    empty["thread"]["messages"] = json!([]);
    empty["older_cursor"] = Value::Null;
    empty["has_more"] = json!(false);
    assert!(accept(&empty));
}
