//! One hop only. The browser chooses a linked name, never a URL or a session.
//! The peer receives only an existing thread and (for T3) an optional follow-up.
#![forbid(unsafe_code)]
use super::*;
use crate::{
    harness_api::redact_text,
    host_label, t3_chat, tailnet_dispatch,
    toggles::{FleetCapability, FleetSharingConfig},
};
use serde::Serialize;

const INSPECT: &str = "/v1/peers?scope=thread_inspect";
const SEND: &str = "/v1/peers?scope=thread_send";
const MAX_MESSAGES: usize = 20;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    #[serde(skip_serializing_if = "Option::is_none")]
    peer_id: Option<String>,
    source: String,
    thread_id: String,
    message: Option<String>,
    client_request_id: Option<String>,
}

impl Command {
    fn parse(body: &[u8]) -> Result<Self, Response> {
        let cmd: Self = parse_json_body_with_limit(body, 32 * 1024)?;
        let valid = match cmd.source.as_str() {
            "t3" => t3_chat::valid(&cmd.thread_id),
            "daemon" => validate_id(&cmd.thread_id).is_ok() && cmd.message.is_none(),
            _ => false,
        };
        if !valid
            || cmd.message.is_some() != cmd.client_request_id.is_some()
            || cmd
                .client_request_id
                .as_deref()
                .is_some_and(|v| validate_id(v).is_err())
            || cmd
                .message
                .as_ref()
                .is_some_and(|v| v.trim().is_empty() || v.len() > 16384)
        {
            return Err(error(400, "invalid_thread_request"));
        }
        Ok(cmd)
    }
}

pub(super) fn forward(body: &[u8], b: &WorkloadBalancer) -> Result<Response, Response> {
    let mut cmd = Command::parse(body)?;
    let name = cmd
        .peer_id
        .take()
        .ok_or_else(|| error(400, "peer_required"))?;
    let peer = b
        .sync_links()
        .ok_or_else(|| error(503, "links_unavailable"))?
        .remove(&name)
        .ok_or_else(|| error(404, "peer_not_linked"))?;
    let store = ToggleStore::new(b.state_dir());
    let allowed = || {
        peer.session.is_some()
            && FleetSharingConfig::from_store(Some(&store)).effective(
                &[&name, host_label::short(&name).unwrap_or(""), &peer.ip],
                FleetCapability::Services,
            )
    };
    if !allowed() {
        return Err(error(403, "service_sharing_disabled"));
    }
    let send = cmd.message.is_some();
    if send && crate::estop::active(b.state_dir()) {
        return Err(error(503, crate::estop::BLOCKED));
    }
    let reply = tailnet_dispatch::request(
        &store,
        &peer,
        if send { SEND } else { INSPECT },
        Some(&cmd),
        || {
            (b.sync_links()?.get(&name) == Some(&peer)
                && allowed()
                && (!send || !crate::estop::active(b.state_dir())))
            .then_some(())
        },
    );
    project_reply(&cmd, reply)
}

fn project_reply(cmd: &Command, reply: Option<(u16, Vec<u8>)>) -> Result<Response, Response> {
    let unavailable = || error(503, "peer_thread_unavailable");
    let body = match reply {
        Some((200, body)) => body,
        Some((401 | 403, _)) => return Err(error(403, "peer_thread_denied")),
        Some((404, _)) => return Err(error(404, "peer_thread_missing")),
        Some((409, _)) => return Err(error(409, "peer_thread_conflict")),
        _ => return Err(unavailable()),
    };
    let data: Value = serde_json::from_slice(&body).map_err(|_| unavailable())?;
    if data["schema_version"] != SCHEMA_VERSION
        || data["thread_id"] != cmd.thread_id
        || data["source"] != cmd.source
    {
        return Err(unavailable());
    }
    if cmd.message.is_some() {
        if data["accepted"] != true {
            return Err(unavailable());
        }
        return Ok(receipt(cmd));
    }
    history(cmd, &data)
}

fn receipt(cmd: &Command) -> Response {
    json_response(
        200,
        &json!({"schema_version":SCHEMA_VERSION, "thread_id":cmd.thread_id,
        "source":cmd.source, "accepted":true}),
    )
}

// Never expose raw tool output, local attachment paths, or arbitrary peer response fields.
fn history(cmd: &Command, data: &Value) -> Result<Response, Response> {
    let rows = data["messages"]
        .as_array()
        .filter(|rows| rows.len() <= MAX_MESSAGES)
        .ok_or_else(|| error(503, "peer_history_unavailable"))?;
    let messages: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let role = row["role"].as_str()?;
            if !matches!(role, "user" | "assistant") {
                return None;
            }
            let text = redact_text(row["content"].as_str()?);
            Some(
                json!({"role": role, "content": text.chars().take(4096).collect::<String>(),
            "truncated": row["truncated"] == true || text.chars().count() > 4096}),
            )
        })
        .collect();
    Ok(json_response(
        200,
        &json!({"schema_version":SCHEMA_VERSION, "thread_id":cmd.thread_id,
        "source":cmd.source, "messages": messages}),
    ))
}

pub(super) fn receive(
    head: &Head<'_>,
    svc: &SessionService,
    live: Option<&LiveServices>,
) -> Result<Response, Response> {
    let cmd = Command::parse(head.body)?;
    let send = cmd.message.is_some();
    if cmd.peer_id.is_some() || send != (head.query == Some("scope=thread_send")) {
        return Err(error(400, "invalid_thread_request"));
    }
    if cmd.source == "daemon" {
        let page = svc.thread_store().lock()
            .map_err(|_| error(503, "peer_history_unavailable"))?
            .peer_history(&cmd.thread_id, 65536, MAX_MESSAGES)
            .map_err(|e| map_service_error(e.into()))?;
        if page.thread.archived {
            return Err(error(404, "thread_not_found"));
        }
        return history(
            &cmd,
            &json!({"messages":page.thread.messages}),
        );
    }
    if send {
        svc.check_estop().map_err(map_service_error)?;
    }
    // Reuse T3's ownership, runtime, handoff, ML isolation and idempotency checks.
    // No credentials, caller headers, delivery overrides or project launches cross this boundary.
    let mut local = parse_head(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")?;
    let payload;
    if send {
        local.method = "POST";
        payload =
            json!({"message":cmd.message, "client_request_id":cmd.client_request_id}).to_string();
        local.body = payload.as_bytes();
    } else {
        local.query = Some("view=summary&limit=20&max_chars=4096&max_bytes=65536");
    }
    let id = cmd.thread_id.replace('%', "%25");
    let target = t3_chat::Target::Thread(&id);
    let response = thread_ownership::bridge(Some(svc), &local, target, live, || {
        t3_chat::respond(
            t3_chat::deliver,
            &local,
            target,
            live,
            None,
            Some(&svc.thread_store()),
            |_| Err(error(403, "peer_launch_denied")),
        )
    });
    if response.status != 200 {
        return Err(error(response.status, "peer_thread_unavailable"));
    }
    let data: Value =
        serde_json::from_slice(&response.body).map_err(|_| error(503, "invalid_t3_reply"))?;
    if send {
        if data["accepted"] != true {
            return Err(error(503, "t3_delivery_unconfirmed"));
        }
        return Ok(receipt(&cmd));
    }
    history(&cmd, &data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_proxy_binds_send_receipts_to_the_target_and_handles_offline_peers() {
        let cmd = Command::parse(
            br#"{"thread_id":"one","source":"t3","message":"go","client_request_id":"r1"}"#,
        )
        .unwrap();
        assert_eq!(project_reply(&cmd, None).unwrap_err().status, 503);
        assert_eq!(
            project_reply(&cmd, Some((401, vec![]))).unwrap_err().status,
            403
        );
        let mut reply = json!({"schema_version":1, "thread_id":"two", "source":"t3", "accepted":true, "secret":"hidden"});
        let check = |v: &Value| project_reply(&cmd, Some((200, v.to_string().into_bytes())));
        assert_eq!(check(&reply).unwrap_err().status, 503);
        reply["thread_id"] = json!("one");
        let response = check(&reply).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, receipt(&cmd).body);
        reply["accepted"] = json!(false);
        assert_eq!(check(&reply).unwrap_err().status, 503);
    }

    #[test]
    fn thread_proxy_rejects_override_fields_and_ambiguous_sends() {
        for payload in [
            json!({"source":"t3","thread_id":"../one"}),
            json!({"source":"t3","thread_id":"one","message":"go"}),
            json!({"source":"t3","thread_id":"one","mode":"steer"}),
            json!({"source":"daemon","thread_id":"one","message":"go","client_request_id":"r1"}),
            json!({"source":"delegate","thread_id":"one"}),
        ] {
            assert!(Command::parse(payload.to_string().as_bytes()).is_err());
        }
    }

    #[test]
    fn thread_proxy_reads_existing_t3_history_without_launching_or_exposing_metadata() {
        use crate::live_routes::{LocalServiceStatus, ServiceProbeBackend};
        use crate::storage::tests::TempDir;
        struct Online;
        impl ServiceProbeBackend for Online {
            fn probe_services(&self) -> std::collections::BTreeMap<String, LocalServiceStatus> {
                [(
                    "t3_code".into(),
                    LocalServiceStatus {
                        up: true,
                        port: 3773,
                        latency_ms: None,
                    },
                )]
                .into()
            }
        }
        let dir = TempDir::new("peer-history");
        let store = crate::threads::ThreadStore::open(dir.path()).unwrap();
        let svc = SessionService::without_runner(store);
        let mut live = LiveServices::new().with_service_prober(std::sync::Arc::new(Online));
        live.bridge_userdata = Some(dir.path().into());
        let db = rusqlite::Connection::open(dir.path().join("statev2.sqlite")).unwrap();
        db.execute_batch(r#"
          CREATE TABLE projection_projects(project_id,title,deleted_at,archived_at);
          INSERT INTO projection_projects VALUES(1,'Desk',NULL,NULL);
          CREATE TABLE orchestration_v2_projection_threads(thread_id,project_id,title,updated_at,payload_json,deleted_at,archived_at);
          INSERT INTO orchestration_v2_projection_threads VALUES('t:1',1,'Test',1,'{}',NULL,NULL);
          CREATE TABLE orchestration_v2_projection_subagents(subagent_id,thread_id,status,updated_at,payload_json,child_thread_id,completed_at);
          CREATE TABLE orchestration_v2_projection_messages(message_id,thread_id,role,created_at,payload_json);
          INSERT INTO orchestration_v2_projection_messages VALUES('m1','t:1','assistant',1,'{"text":"hello"}');
        "#).unwrap();
        let mut head =
            parse_head(b"POST /v1/peers?scope=thread_inspect HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .unwrap();
        head.body = br#"{"source":"t3","thread_id":"t:1"}"#;
        let response = receive(&head, &svc, Some(&live)).unwrap();
        t3_chat::cache::forget(dir.path());
        let data: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(
            data["messages"],
            json!([{"role":"assistant","content":"hello","truncated":false}])
        );
        assert!(data.get("traces").is_none());
    }

    #[test]
    fn thread_proxy_projects_only_redacted_conversation_text() {
        let cmd = Command::parse(br#"{"thread_id":"one","source":"t3"}"#).unwrap();
        let payload = json!({"schema_version":1,"thread_id":"one","source":"t3","messages":[
            {"role":"assistant","content":"api_key=not-a-public-value","attachments":[{"path":"local-file"}]},
            {"role":"tool","content":"raw-command"}]});
        let projected = project_reply(&cmd, Some((200, payload.to_string().into_bytes()))).unwrap();
        let text = String::from_utf8(projected.body).unwrap();
        assert!(text.contains("assistant"));
        for secret in ["not-a-public-value", "local-file", "raw-command"] {
            assert!(!text.contains(secret));
        }
    }
}
