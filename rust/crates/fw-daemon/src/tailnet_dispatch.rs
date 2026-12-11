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
    if status != HTTPS_OK {
        return None;
    }
    let response: CapacityResponse = serde_json::from_slice(&body).ok()?;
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
    let Some((status, body)) = request(endpoint, "/v1/delegates", Some(input)) else {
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
    // The status trailer is a newline followed by the three HTTP status digits.
    const STATUS_TRAILER_BYTES: usize = 4;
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
    let (body, status) = raw.split_at_checked(raw.len().checked_sub(STATUS_TRAILER_BYTES)?)?;
    let status = std::str::from_utf8(status.strip_prefix(b"\n")?)
        .ok()?
        .parse()
        .ok()?;
    Some((status, body.to_vec()))
}
