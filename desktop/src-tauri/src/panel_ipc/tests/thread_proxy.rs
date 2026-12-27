#[test]
fn thread_proxy_is_local_only_and_pinned_to_one_route() {
    let payload = json!({"peer_id":"pc","source":"t3","thread_id":"chat"});
    assert!(valid_post(THREAD_PROXY, &payload));
    let mut send = payload.clone();
    send["client_request_id"] = json!("send-1");
    send["message"] = json!("follow up");
    assert!(valid_post(THREAD_PROXY, &send));
    send["mode"] = json!("steer");
    assert!(!valid_post(THREAD_PROXY, &send));
    assert!(!matches_route(THREAD_PROXY, "/v1/peers?scope=thread_send"));
    let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"messages":[]}"#));
    daemon_request(&api(port), request(json!({"method":"POST","route":THREAD_PROXY,"body":payload}))).unwrap();
    assert!(handle.join().unwrap().starts_with("POST /v1/peers?scope=thread_proxy HTTP/1.1"));
}
