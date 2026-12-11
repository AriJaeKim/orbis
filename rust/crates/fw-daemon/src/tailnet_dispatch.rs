//! Authenticated delegation calls to a configured Tailscale Serve peer.
#![forbid(unsafe_code)]

use crate::{
    http::{BearerToken, Response, SCHEMA_VERSION, json_response},
    workload_balancer::{Capacity, PeerEndpoint, valid_capabilities},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
};

const PEER_PROBE_TIMEOUT_SECS: &str = "3";
const PEER_DISPATCH_TIMEOUT_SECS: &str = "10";
const HTTPS_OK: u16 = 200;
const HTTPS_CREATED: u16 = 201;
const CREDENTIAL_ENV_PREFIX: &str = "FW_DELEGATION_PEER_TOKEN_";
const MAX_PEER_RESPONSE_BYTES: usize = 256 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CapacityResponse {
    schema_version: u8,
    capacity: Capacity,
}

pub(crate) fn probe(endpoint: &PeerEndpoint) -> Option<Capacity> {
    let (status, body) = request::<()>(endpoint, "/v1/delegation/balance?scope=local", None)?;
    parse_probe_response(status, &body)
}

fn parse_probe_response(status: u16, body: &[u8]) -> Option<Capacity> {
    if status != HTTPS_OK {
        return None;
    }
    let response: CapacityResponse = serde_json::from_slice(body).ok()?;
    if response.schema_version != SCHEMA_VERSION
        || !valid_capabilities(&response.capacity.capabilities)
    {
        return None;
    }
    Some(response.capacity)
}

pub(crate) fn dispatch(
    endpoint: &PeerEndpoint,
    id: &str,
    input: &impl serde::Serialize,
) -> Response {
    map_dispatch_response(
        request(endpoint, "/v1/delegates", Some(input)),
        endpoint,
        id,
    )
}

fn map_dispatch_response(
    result: Option<(u16, Vec<u8>)>,
    endpoint: &PeerEndpoint,
    id: &str,
) -> Response {
    let Some((status, body)) = result else {
        return dispatch_error(502, "peer_dispatch_outcome_unknown", endpoint, id);
    };
    if status != HTTPS_CREATED {
        return match status {
            400 | 401 | 403 | 404 | 409 | 413 | 422 | 503 => {
                dispatch_error(status, "peer_dispatch_rejected", endpoint, id)
            }
            _ => dispatch_error(502, "peer_dispatch_outcome_unknown", endpoint, id),
        };
    }
    let Ok(mut response) = serde_json::from_slice::<Value>(&body) else {
        return dispatch_error(502, "peer_dispatch_outcome_unknown", endpoint, id);
    };
    if response["schema_version"] != SCHEMA_VERSION || response["delegate"]["id"] != id {
        return dispatch_error(502, "peer_dispatch_outcome_unknown", endpoint, id);
    }
    response["target_node"] = json!(endpoint.name);
    json_response(HTTPS_CREATED, &response)
}

fn dispatch_error(status: u16, code: &str, endpoint: &PeerEndpoint, id: &str) -> Response {
    json_response(
        status,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "error": {"code": code},
            "target_node": endpoint.name,
            "delegate_id": id,
        }),
    )
}

fn curl_config_line(key: &str, value: &str) -> String {
    let value = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("{key} = \"{value}\"\n")
}

pub(crate) fn credential_env(name: &str, port: u16) -> String {
    let authority = format!("{name}:{port}");
    format!(
        "{CREDENTIAL_ENV_PREFIX}{}",
        hex::encode_upper(Sha256::digest(authority))
    )
}

fn request<T: serde::Serialize>(
    endpoint: &PeerEndpoint,
    path: &str,
    payload: Option<&T>,
) -> Option<(u16, Vec<u8>)> {
    let token = BearerToken::new(
        &std::env::var(credential_env(&endpoint.name, endpoint.config.port)).ok()?,
    )
    .ok()?;
    let mut config = curl_config_line(
        "header",
        &format!("Authorization: Bearer {}", token.raw_token()),
    );
    if let Some(payload) = payload {
        config.push_str(&curl_config_line(
            "header",
            "Content-Type: application/json",
        ));
        config.push_str(&curl_config_line(
            "data-binary",
            &serde_json::to_string(payload).ok()?,
        ));
    }
    let port = endpoint.config.port;
    let resolve = format!("{}:{port}:{}", endpoint.name, endpoint.ip);
    let url = format!("https://{}:{port}{path}", endpoint.name);
    let max_response = MAX_PEER_RESPONSE_BYTES.to_string();
    let mut command = Command::new("curl");
    command
        .args([
            "--disable",
            "--silent",
            "--noproxy",
            "*",
            "--proto",
            "=https",
            "--max-time",
            if payload.is_some() {
                PEER_DISPATCH_TIMEOUT_SECS
            } else {
                PEER_PROBE_TIMEOUT_SECS
            },
            "--max-filesize",
            &max_response,
            "--resolve",
            &resolve,
            "--config",
            "-",
            "--write-out",
            "\n%{http_code}",
            "--",
            &url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    for (key, _) in std::env::vars_os().filter(|(key, _)| {
        key.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with(CREDENTIAL_ENV_PREFIX)
    }) {
        command.env_remove(key);
    }
    let mut child = command.spawn().ok()?;
    let input_written = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(config.as_bytes()).is_ok());
    let mut raw = Vec::new();
    let limit = MAX_PEER_RESPONSE_BYTES + STATUS_TRAILER_BYTES;
    let output_read = child.stdout.take().is_some_and(|stdout| {
        stdout
            .take((limit + 1) as u64)
            .read_to_end(&mut raw)
            .is_ok()
    });
    if !input_written || !output_read || raw.len() > limit {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    if !child.wait().ok()?.success() {
        return None;
    }
    parse_status_trailer(&raw)
}

const STATUS_TRAILER_BYTES: usize = 4;

fn parse_status_trailer(raw: &[u8]) -> Option<(u16, Vec<u8>)> {
    let (body, status) = raw.split_at_checked(raw.len().checked_sub(STATUS_TRAILER_BYTES)?)?;
    let status = std::str::from_utf8(status.strip_prefix(b"\n")?)
        .ok()?
        .parse()
        .ok()?;
    Some((status, body.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workload_balancer::PeerConfig;

    fn test_endpoint() -> PeerEndpoint {
        PeerEndpoint {
            name: "mac-mini.tail1234.ts.net".into(),
            ip: "100.64.0.12".into(),
            config: PeerConfig { port: 8444 },
        }
    }

    #[test]
    fn curl_config_line_escapes_backslashes_and_quotes() {
        let line = curl_config_line("data-binary", r#"{"prompt":"say \"hi\" \\ bye"}"#);
        assert_eq!(
            line,
            "data-binary = \"{\\\"prompt\\\":\\\"say \\\\\\\"hi\\\\\\\" \\\\\\\\ bye\\\"}\"\n"
        );
    }

    #[test]
    fn parse_status_trailer_splits_valid_and_rejects_malformed() {
        let (status, body) = parse_status_trailer(b"{\"ok\":true}\n201").expect("valid trailer");
        assert_eq!(status, 201);
        assert_eq!(body, b"{\"ok\":true}");

        assert!(parse_status_trailer(b"201").is_none());
        assert!(parse_status_trailer(b"{\"ok\":true}201").is_none());
        assert!(parse_status_trailer(b"{\"ok\":true}\n20x").is_none());
    }

    #[test]
    fn parse_probe_response_validates_status_schema_and_capabilities() {
        let valid = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_VERSION,
            "capacity": {
                "ram_pct": 42.5,
                "cpu_pct": 18.0,
                "active_heavy_jobs": 1,
                "capabilities": ["provider:claude", "os:macos"]
            }
        }))
        .expect("serialize");
        let cap = parse_probe_response(200, &valid).expect("valid capacity");
        assert_eq!(cap.active_heavy_jobs, Some(1));
        assert!(parse_probe_response(503, &valid).is_none());

        let wrong_schema = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_VERSION + 1,
            "capacity": {
                "ram_pct": 42.5,
                "cpu_pct": 18.0,
                "active_heavy_jobs": 1,
                "capabilities": ["provider:claude"]
            }
        }))
        .expect("serialize");
        assert!(parse_probe_response(200, &wrong_schema).is_none());

        let bad_cap = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_VERSION,
            "capacity": {
                "ram_pct": 42.5,
                "cpu_pct": 18.0,
                "active_heavy_jobs": 1,
                "capabilities": ["bad cap with spaces"]
            }
        }))
        .expect("serialize");
        assert!(parse_probe_response(200, &bad_cap).is_none());
    }

    #[test]
    fn map_dispatch_response_handles_created_rejected_and_ambiguous_outcomes() {
        let endpoint = test_endpoint();
        let created_body = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_VERSION,
            "delegate": { "id": "del-123" }
        }))
        .expect("serialize");
        let ok = map_dispatch_response(Some((201, created_body)), &endpoint, "del-123");
        assert_eq!(ok.status, 201);
        let ok_json: Value = serde_json::from_slice(&ok.body).expect("json");
        assert_eq!(ok_json["target_node"], endpoint.name);

        let mismatched_id = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_VERSION,
            "delegate": { "id": "del-other" }
        }))
        .expect("serialize");
        let mismatch = map_dispatch_response(Some((201, mismatched_id)), &endpoint, "del-123");
        assert_eq!(mismatch.status, 502);
        let mismatch_json: Value = serde_json::from_slice(&mismatch.body).expect("json");
        assert_eq!(mismatch_json["error"]["code"], "peer_dispatch_outcome_unknown");

        let rejected = map_dispatch_response(Some((409, b"{}".to_vec())), &endpoint, "del-123");
        assert_eq!(rejected.status, 409);
        let rejected_json: Value = serde_json::from_slice(&rejected.body).expect("json");
        assert_eq!(rejected_json["error"]["code"], "peer_dispatch_rejected");

        let unknown = map_dispatch_response(Some((500, b"boom".to_vec())), &endpoint, "del-123");
        assert_eq!(unknown.status, 502);
        let unknown_json: Value = serde_json::from_slice(&unknown.body).expect("json");
        assert_eq!(unknown_json["error"]["code"], "peer_dispatch_outcome_unknown");

        let transport_err = map_dispatch_response(None, &endpoint, "del-123");
        assert_eq!(transport_err.status, 502);
    }
}
