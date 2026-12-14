use super::*;
use crate::http::{BearerToken, Snapshot, route_with_feature_requests};
use dispatch::MockDispatchSink;
use serde_json::{Value, json};

#[test]
fn backlog_round_trips() {
    let parked = FeatureRequestStatus::Backlog;
    assert_eq!(parked.as_str(), "backlog");
    assert_eq!(FeatureRequestStatus::parse("backlog"), Some(parked));
    let value = json!(parked);
    assert_eq!(value, "backlog");
    assert_eq!(
        serde_json::from_value::<FeatureRequestStatus>(value).unwrap(),
        parked
    );
}

#[test]
fn http_create_filter_and_promote_backlog() {
    let dir = temp_root("fw-fr-backlog-http");
    let store = FeatureRequestStore::new(&dir);
    let secret = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(secret).unwrap();
    let snapshot = Snapshot {
        status: &Value::Null,
        providers: &Value::Null,
    };
    let send = |method: &str, suffix: &str, body: &str, expected: u16| {
        let raw = format!(
            "{method} /v1/feature-requests{suffix} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nAuthorization: Bearer {secret}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let response = route_with_feature_requests(
            raw.as_bytes(),
            &snapshot,
            Some(&store),
            Some(&token),
            Utc::now(),
        );
        let value: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(response.status, expected, "{value}");
        value
    };
    let parked = send(
        "POST",
        "",
        r#"{"id":"idea","project_id":"p","prompt":"Later","status":"backlog"}"#,
        201,
    );
    assert_eq!(parked["item"]["status"], "backlog");
    let default = send("POST", "", r#"{"project_id":"p","prompt":"Now"}"#, 201);
    assert_eq!(default["item"]["status"], "queued");
    let filtered = send("GET", "?status=backlog", "", 200);
    assert_eq!(filtered["items"], json!([parked["item"]]));
    assert_eq!(filtered["counts"]["backlog"], 1);
    assert_eq!(filtered["counts"]["queued"], 1);
    let promoted = send("PATCH", "/idea", r#"{"status":"queued"}"#, 200);
    assert_eq!(promoted["item"]["status"], "queued");
    let after = send("GET", "?status=backlog", "", 200);
    assert_eq!(after["items"], json!([]));
    assert_eq!(after["counts"]["backlog"], 0);
    assert_eq!(after["counts"]["queued"], 2);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn dispatcher_requires_promotion_and_dependents_require_completion() {
    let dir = temp_root("fw-fr-parked");
    let store = Arc::new(FeatureRequestStore::new(&dir));
    let sink = Arc::new(MockDispatchSink::new("thr"));
    let dispatcher = FeatureRequestDispatcher::new(store.clone(), None, sink.clone());
    let mut request = make_req("p", "Later");
    request.status = Some(FeatureRequestStatus::Backlog);
    let parked = store.create(request, 1).unwrap();
    let mut dependent = make_req("p", "After");
    dependent.depends_on.push(parked.id.clone());
    let blocked = store.create(dependent, 2).unwrap();
    let independent = store.create(make_req("p", "Now"), 3).unwrap();
    assert_eq!(dispatcher.tick(4).unwrap().id, independent.id);
    assert!(store.list_ready(None, None).unwrap().items.is_empty());
    assert!(dispatcher.tick(5).is_none());
    assert_eq!(sink.calls(), vec![independent.id]);
    let set_status = |status, now| {
        store
            .update(
                &parked.id,
                FeatureRequestPatch {
                    status: Some(status),
                    ..Default::default()
                },
                now,
            )
            .unwrap()
    };
    set_status(FeatureRequestStatus::Queued, 6);
    assert_eq!(dispatcher.tick(7).unwrap().id, parked.id);
    assert!(dispatcher.tick(8).is_none());
    set_status(FeatureRequestStatus::Done, 9);
    assert_eq!(dispatcher.tick(10).unwrap().id, blocked.id);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn failed_dispatch_cannot_requeue_a_manually_parked_claim() {
    let dir = temp_root("fw-fr-parked-retry");
    let store = FeatureRequestStore::new(&dir);
    let item = store.create(make_req("p", "Later"), 1).unwrap();
    let claim = store
        .claim_next_queued(2, &HashSet::new())
        .unwrap()
        .unwrap();
    let parked = store
        .update(
            &item.id,
            FeatureRequestPatch {
                status: Some(FeatureRequestStatus::Backlog),
                ..Default::default()
            },
            3,
        )
        .unwrap();
    store.rollback_claim(&claim).unwrap();
    assert_eq!(store.list(None, None).unwrap().items, vec![parked]);
    fs::remove_dir_all(dir).unwrap();
}
