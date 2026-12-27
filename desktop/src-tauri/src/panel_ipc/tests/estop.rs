#[test]
fn estop_is_local_only_and_accepts_no_target() {
    for method in ["GET", "POST", "DELETE"] {
        let (port, handle) = serve_once(ok_reply(r#"{"active":true,"corrupt":false}"#));
        let mut req = json!({"method": method, "route": LOCAL_ESTOP});
        if method == "POST" {
            req["body"] = json!({});
        }
        assert_eq!(daemon_request(&api(port), request(req)).unwrap()["active"], true);
        assert!(handle.join().unwrap().starts_with(&format!("{method} /v1/estop HTTP/")));
    }
    for route in [LOCAL_ESTOP, "/v1/peers/estop"] {
        let req = json!({"method":"POST","route":route,"body":{"peer_id":"other"}});
        assert_eq!(daemon_request(&api(unused_port()), request(req)).unwrap_err().code, DaemonErrorCode::InvalidInput);
    }
}
