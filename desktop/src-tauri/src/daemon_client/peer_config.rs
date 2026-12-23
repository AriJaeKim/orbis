//! Config roles and sync for linked computers through `/v1/peers`.
use super::*;

/// The daemon may wait for several linked computers before it replies.
const DEADLINE: Duration = Duration::from_secs(60);
const ROUTE: &str = "/v1/peers";

fn reply(api: &LocalApi, method: &str, body: Option<&[u8]>) -> Result<Value, DaemonClientError> {
    let reply = request_object_client_deadline(api, method, ROUTE, body, true, DEADLINE)?;
    if !reply.get("peers").is_some_and(Value::is_array) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(Value::Object(reply))
}

/// Linked computers and their `config_sync` status.
pub fn get_peers(api: &LocalApi) -> Result<Value, DaemonClientError> {
    reply(api, "GET", None)
}

/// Changes roles or starts a sync. Links carry credentials, so the window cannot send them here.
pub fn change_peer_config(api: &LocalApi, payload: &Value) -> Result<Value, DaemonClientError> {
    let action = payload.get("action").and_then(Value::as_str);
    if !matches!(action, Some("set_role" | "sync_config")) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    reply(api, "POST", Some(&encode_json_body(payload)?))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{api, http, serve};
    use super::*;
    use serde_json::json;

    #[test]
    fn peer_config_uses_the_peers_route_and_refuses_other_actions() {
        const BODY: &[u8] =
            br#"{"schema_version":1,"peers":[],"config_sync":{"local_role":"main"}}"#;
        let (port, heads) = serve(2, |_| http("200 OK", BODY));
        assert_eq!(get_peers(&api(port)).unwrap()["config_sync"]["local_role"], "main");
        assert!(heads.recv().unwrap().starts_with("GET /v1/peers HTTP/1.1\r\n"));
        let role = json!({"action": "set_role", "role": "main"});
        change_peer_config(&api(port), &role).unwrap();
        assert!(heads.recv().unwrap().starts_with("POST /v1/peers HTTP/1.1\r\n"));
        let link = json!({"action": "link", "url": "https://office.test"});
        let refused = change_peer_config(&api(port), &link).unwrap_err();
        assert_eq!(refused.code, DaemonErrorCode::InvalidInput);
    }
}
