//! Tauri IPC bridge for the desktop Panels and Schedules views. A panel names one exact `(method, route)`
//! pair from `PANEL_ROUTES`; anything else is rejected before a socket opens. The request goes through the
//! loopback-only, bearer-authenticated `daemon_client`, so the window never holds the credential.
//!
//! Fail-closed: an unlisted route, a body on a read, a missing body on a write or any daemon failure returns a
//! `DaemonClientError` with a fixed code. Errors never carry request text, reply text or the token.

use serde_json::Value;

use crate::daemon_client::{encode_json_body, request_object_client_with, DaemonClientError, DaemonErrorCode, LocalApi};

/// Every route a desktop panel may reach, with whether the reply stamps `schema_version`.
pub const PANEL_ROUTES: &[(&str, &str, bool)] = &[
    ("GET", "/v1/loops/catalog", true),
    ("POST", "/v1/loops/toggle", true),
    ("GET", "/v1/rag/contents", false),
    ("GET", "/v1/rag/policy", true),
    ("PUT", "/v1/rag/policy", true),
    ("GET", "/v1/context-policy", true),
    ("PUT", "/v1/context-policy", true),
    ("GET", "/v1/tailscale/status", true),
    ("GET", "/v1/updater/status", true),
    ("POST", "/v1/updater/remove", true),
    ("POST", "/v1/updater/restore", true),
    ("GET", "/v1/providers/auth", true),
    ("GET", "/v1/backlog", false),
];

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelRequest {
    pub method: String,
    pub route: String,
    #[serde(default)]
    pub body: Option<Value>,
}

/// Sends one allowlisted panel request and returns the daemon's JSON object.
pub fn daemon_request(api: &LocalApi, request: PanelRequest) -> Result<Value, DaemonClientError> {
    let Some(&(method, route, schema)) =
        PANEL_ROUTES.iter().find(|(m, r, _)| *m == request.method && *r == request.route)
    else {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    };
    let body = match (method, request.body) {
        ("GET", None) => None,
        ("POST" | "PUT", Some(payload @ Value::Object(_))) => Some(encode_json_body(&payload)?),
        _ => return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput)),
    };
    request_object_client_with(api, method, route, body.as_deref(), schema).map(Value::Object)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon_client::test_support::{serve_once, unused_port};
    use crate::daemon_client::validate_local_api;
    use serde_json::json;

    const TOKEN: &str = "SECRETtokenVALUE0123456789abcdefghijklmnop";

    fn api(port: u16) -> LocalApi {
        validate_local_api(&json!({"token": TOKEN, "http_port": port})).unwrap().unwrap()
    }

    fn ok_reply(body: &str) -> &'static str {
        Box::leak(
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                .into_boxed_str(),
        )
    }

    fn request(value: Value) -> PanelRequest {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn reads_an_allowlisted_route_with_the_bearer() {
        let (port, handle) = serve_once(ok_reply(r#"{"available":true,"files":[]}"#));
        let reply = daemon_request(&api(port), request(json!({"method":"GET","route":"/v1/rag/contents"}))).unwrap();
        assert_eq!(reply["available"], true);
        let head = handle.join().unwrap();
        assert!(head.starts_with("GET /v1/rag/contents HTTP/1.1\r\n"));
        assert!(head.contains(&format!("Authorization: Bearer {TOKEN}\r\n")));
    }

    #[test]
    fn writes_a_loop_toggle_body() {
        let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"ok":true}"#));
        let body = json!({"method":"POST","route":"/v1/loops/toggle","body":{"id":"pr-sweep","enabled":false}});
        daemon_request(&api(port), request(body)).unwrap();
        let raw = handle.join().unwrap();
        assert!(raw.starts_with("POST /v1/loops/toggle HTTP/1.1\r\n"));
        assert!(raw.ends_with(r#"{"enabled":false,"id":"pr-sweep"}"#) || raw.ends_with(r#"{"id":"pr-sweep","enabled":false}"#));
    }

    #[test]
    fn sends_policy_writes_and_updater_actions_with_json_bodies() {
        for (method, route) in [
            ("PUT", "/v1/rag/policy"),
            ("PUT", "/v1/context-policy"),
            ("POST", "/v1/updater/remove"),
            ("POST", "/v1/updater/restore"),
        ] {
            let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"ok":true}"#));
            let req = request(json!({"method":method, "route":route, "body":{}}));
            assert_eq!(daemon_request(&api(port), req).unwrap()["ok"], true);
            let raw = handle.join().unwrap();
            assert!(raw.starts_with(&format!("{method} {route} HTTP/1.1\r\n")));
            assert!(raw.ends_with("{}"));
        }
    }

    #[test]
    fn rejects_unlisted_routes_and_body_mismatches_before_connecting() {
        // Nothing listens on the port: every case must fail validation before connecting.
        let cases = [
            json!({"method":"PUT","route":"/v1/rag/policy"}),
            json!({"method":"PUT","route":"/v1/context-policy","body":[]}),
            json!({"method":"PUT","route":"/v1/updater/remove","body":{}}),
            json!({"method":"GET","route":"/v1/updater/restore"}),
            json!({"method":"GET","route":"/v1/secrets/pending"}),
            json!({"method":"DELETE","route":"/v1/loops/catalog"}),
            json!({"method":"GET","route":"/v1/rag/contents?refresh=1"}),
            json!({"method":"GET","route":"/v1/loops/catalog","body":{}}),
            json!({"method":"POST","route":"/v1/loops/toggle"}),
            json!({"method":"POST","route":"/v1/loops/toggle","body":[1]}),
        ];
        for case in cases {
            let err = daemon_request(&api(unused_port()), request(case)).unwrap_err();
            assert_eq!(err.code, DaemonErrorCode::InvalidInput);
        }
        assert!(serde_json::from_value::<PanelRequest>(json!({"method":"GET","route":"/v1/backlog","x":1})).is_err());
    }
}
