#[test]
fn estop_is_local_only_and_accepts_no_target() {
    for method in ["GET", "POST", "DELETE"] {
        let (port, handle) = serve_once(ok_reply(r#"{"active":true,"corrupt":false}"#));
        let mut req = json!({"method": method, "route": LOCAL_ESTOP});
        if method == "POST" {
            req["body"] = json!({});
        }
        if method == "DELETE" {
            req["body"] = json!({"activated_at":"time+01","activated_by":"peer:host"});
        }
        assert_eq!(daemon_request(&api(port), request(req)).unwrap()["active"], true);
        let suffix = if method == "DELETE" { "?activated_at=time%2B01&activated_by=peer%3Ahost" } else { "" };
        assert!(handle.join().unwrap().starts_with(&format!("{method} /v1/estop{suffix} HTTP/")));
    }
    for body in [Value::Null, json!({}), json!({"activated_at":"time","activated_by":"user","peer":"other"})] {
        let req = json!({"method":"DELETE","route":LOCAL_ESTOP,"body":body});
        assert_eq!(daemon_request(&api(unused_port()), request(req)).unwrap_err().code, DaemonErrorCode::InvalidInput);
    }
    for route in [LOCAL_ESTOP, "/v1/peers/estop"] {
        let req = json!({"method":"POST","route":route,"body":{"peer_id":"other"}});
        assert_eq!(daemon_request(&api(unused_port()), request(req)).unwrap_err().code, DaemonErrorCode::InvalidInput);
    }
}
