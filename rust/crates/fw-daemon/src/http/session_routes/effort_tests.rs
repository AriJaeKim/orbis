use super::*;
use crate::{storage::tests::TempDir, threads::ThreadStore};
use std::path::Path;

fn send(root: &Path, method: &str, target: &str, body: &Value) -> (u16, Value) {
    // Reopen on every request, as a daemon restart would.
    let svc = SessionService::with_optional_runner(ThreadStore::open(root).unwrap(), None);
    let token = "a".repeat(32);
    let auth = BearerToken::new(&token).unwrap();
    let body = if body.is_null() { String::new() } else { body.to_string() };
    let raw = format!(
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let empty = json!({});
    let snap = Snapshot { status: &empty.clone().into(), providers: &empty };
    let r = route_with_sessions(raw.as_bytes(), &snap, Some(&svc), Some(&auth), Utc::now());
    (r.status, serde_json::from_slice(&r.body).unwrap())
}

#[test]
fn effort_round_trips_through_create_patch_and_every_read() {
    let dir = TempDir::new("fw-effort-http");
    let root = dir.path();
    let new = |id: &str, effort: Value| {
        send(root, "POST", "/v1/threads", &json!({"id": id, "title": id, "effort": effort}))
    };
    let (status, body) = new("a", json!("low"));
    assert!(matches!(status, 200 | 201), "{body}");
    assert_eq!(body["thread"]["effort"], "low");
    for (id, effort) in [("b", Value::Null), ("c", json!(""))] {
        let (status, body) = new(id, effort);
        assert!(matches!(status, 200 | 201), "{body}");
        assert!(body["thread"]["effort"].is_null());
    }
    let (status, body) = send(root, "PATCH", "/v1/threads/b", &json!({"effort": "high"}));
    assert_eq!((status, &body["thread"]["effort"]), (200, &json!("high")), "{body}");

    let reads = |a: Value, b: Value| {
        for (id, want) in [("a", &a), ("b", &b)] {
            let (status, body) = send(root, "GET", &format!("/v1/threads/{id}"), &Value::Null);
            assert_eq!((status, &body["thread"]["effort"]), (200, want), "{body}");
        }
        for list in ["/v1/threads", "/v1/threads?view=summary", "/v1/threads?view=full"] {
            let (status, body) = send(root, "GET", list, &Value::Null);
            assert_eq!(status, 200, "{list}: {body}");
            for (id, want) in [("a", &a), ("b", &b)] {
                let row = body["threads"].as_array().unwrap().iter().find(|row| row["id"] == id).unwrap();
                assert_eq!(&row["effort"], want, "{list} {id}");
            }
        }
    };
    reads(json!("low"), json!("high"));

    for (id, clear) in [("a", Value::Null), ("b", json!(""))] {
        let (status, body) = send(root, "PATCH", &format!("/v1/threads/{id}"), &json!({"effort": clear}));
        assert_eq!(status, 200, "{body}");
        assert!(body["thread"].as_object().unwrap()["effort"].is_null());
    }
    reads(Value::Null, Value::Null);
}

#[test]
fn unknown_effort_is_a_400_on_create_and_patch() {
    let dir = TempDir::new("fw-effort-http-bad");
    let root = dir.path();
    let (_, body) = send(root, "POST", "/v1/threads", &json!({"id": "a", "title": "A", "effort": "high"}));
    assert_eq!(body["thread"]["effort"], "high");
    for bad in ["extreme", "auto"] {
        let (status, body) = send(root, "PATCH", "/v1/threads/a", &json!({"effort": bad}));
        assert_eq!((status, &body["error"]["code"]), (400, &json!("invalid_effort")));
        let (status, body) =
            send(root, "POST", "/v1/threads", &json!({"id": "bad", "title": "B", "effort": bad}));
        assert_eq!((status, &body["error"]["code"]), (400, &json!("invalid_effort")));
    }
    assert_eq!(send(root, "PATCH", "/v1/threads/a", &json!({"effort": 3})).0, 400);
    assert_eq!(send(root, "GET", "/v1/threads/bad", &Value::Null).0, 404);
    assert_eq!(send(root, "GET", "/v1/threads/a", &Value::Null).1["thread"]["effort"], "high");
}
