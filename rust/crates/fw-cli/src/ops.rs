//! Loopback daemon operations CLI (`fleet-watch ops <action>`).
//!
//! Covers cutover readiness, dispatch evaluation/ledger, T3 bridge inspection,
//! local LLM lifecycle, stored trace history, and bounded thread output/tail reads over `daemon/local-api.json`.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

use crate::harness::{credentials, exchange, parse_endpoint, request, Failure};
use crate::{
    default_skill_dir, has_json_flag, invalid_args, json_strict, ok_out, take_value, CliOutput,
};

const T3_THREADS_BASE: &str = "/v1/integrations/t3/threads";
const MAX_BODY: usize = 256 * 1024;
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// A full train runs hundreds of short Git probes.
const MERGE_TRAIN_TIMEOUT: Duration = Duration::from_secs(300);

const HELP: &str = "\
Usage:
  fleet-watch ops <action> [options]

Actions:
  diagnostics-binaries GET  /v1/diagnostics/binaries
  cutover-readiness    GET  /v1/cutover/readiness
  safe-console-check   POST /v1/cutover/safe-console-check
  standalone-cutover   GET  /v1/standalone/cutover
  dispatch-evaluate    POST /v1/dispatch/evaluate (--body JSON)
  dispatch-ledger      GET  /v1/dispatch/ledger
  hygiene-status       GET  /v1/hygiene/status
  hygiene-config       PATCH /v1/hygiene/config (--body JSON)
  hygiene-run          POST /v1/hygiene/run (--body JSON)
  t3-status            GET  /v1/integrations/t3
  t3-outputs           GET  /v1/integrations/t3/outputs
  t3-quota             GET  /v1/integrations/t3/quota-source
  t3-threads           GET  /v1/integrations/t3/threads
  t3-thread            GET  /v1/integrations/t3/threads/<id> (--id ID)
  local-llm-status     GET  /v1/local-llm/status
  local-llm-start      POST /v1/local-llm/start
  local-llm-stop       POST /v1/local-llm/stop
  local-llm-config     PUT  /v1/local-llm/config (--body JSON)
  thread-output        GET  /v1/thread-output?id=<id> (--id ID)
  thread-tail          GET  /v1/threads/<id>/tail (--id ID)
  traces               GET  /v1/traces (--id THREAD_ID filters)
  trace                GET  /v1/traces/<id> (--id TRACE_ID)
  traces-delete        DELETE /v1/traces?thread_id=<id> (--id THREAD_ID)
  traces-clear         DELETE /v1/traces (every stored trace unless --id THREAD_ID is given)
                       Both delete commands refuse IDs that can share a stored trace key.
  traces-policy        GET  /v1/traces/policy
  traces-policy-set    PUT  /v1/traces/policy (--body JSON)
  peer-identity        GET  /v1/peers/identity (public keys, mode, recent refusals)
  peer-host            POST /v1/peers/identity/host (--body JSON)
  peer-pin             POST /v1/peers/identity/pin (--body JSON)
  peer-rotate          POST /v1/peers/identity/rotate (--body JSON)
  peer-revoke          POST /v1/peers/identity/revoke (--body JSON)
  analytics-scorecard  GET  /v1/analytics/fleet-scorecard
  analytics-export     GET  /v1/analytics/export (CSV by default, JSON with --json)
  analytics-weekly     GET  /v1/analytics/digest/weekly (Markdown)
  merge-train-plan     POST /v1/merge-train/plan (--body JSON)
  merge-train-build    POST /v1/merge-train/build (--body JSON; builds a check commit, never merges)
  ci-heal-verify       POST /v1/prs/<id>/ci-heal/verify (--id WATCH_ID --body JSON)
  ci-heal-record-failure POST /v1/prs/<id>/ci-heal/record-failure (--id WATCH_ID --body JSON)

Options:
  --id ID              Resource identifier (thread or numeric trace ID, as listed above)
  --body JSON          JSON request payload (for POST/PUT/PATCH actions)
  --skill-dir DIR      Fleet Watch data directory
  --endpoint URL       Loopback daemon URL override
  --json               Emit pretty-printed JSON";

/// Actions whose refusal prints the daemon's reason code.
fn coded_route(action: &str) -> Option<(&'static str, &'static str)> {
    Some(match action {
        "diagnostics-binaries" => ("GET", "/v1/diagnostics/binaries"),
        "hygiene-status" => ("GET", "/v1/hygiene/status"),
        "hygiene-config" => ("PATCH", "/v1/hygiene/config"),
        "hygiene-run" => ("POST", "/v1/hygiene/run"),
        "peer-identity" => ("GET", "/v1/peers/identity"),
        "peer-host" => ("POST", "/v1/peers/identity/host"),
        "peer-pin" => ("POST", "/v1/peers/identity/pin"),
        "peer-rotate" => ("POST", "/v1/peers/identity/rotate"),
        "peer-revoke" => ("POST", "/v1/peers/identity/revoke"),
        "analytics-scorecard" => ("GET", "/v1/analytics/fleet-scorecard"),
        "analytics-export" => ("GET", "/v1/analytics/export"),
        "analytics-weekly" => ("GET", "/v1/analytics/digest/weekly"),
        "merge-train-plan" => ("POST", "/v1/merge-train/plan"),
        "merge-train-build" => ("POST", "/v1/merge-train/build"),
        _ => return None,
    })
}

pub(crate) fn daemon_request(
    method: &str,
    route: impl AsRef<str>,
    port: u16,
    token: &str,
    body: &str,
    timeout: Duration,
) -> Result<Value, Failure> {
    request(port, token, method, route.as_ref(), body, timeout)
}

fn valid_segment(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':' | b'.'))
}

/// The daemon redacts thread IDs on both write and purge. Once IDs share a
/// stored key, no scoped DELETE can distinguish them. Check only valid segments.
fn ambiguous_trace_id(id: &str) -> bool {
    use fw_core::secrets;

    // Missing thread IDs are stored as "unknown". Redacted IDs also share a key.
    if id == "unknown" || secrets::looks_like_raw_secret(id, false) {
        return true;
    }
    // A colon is the only key/value separator allowed in a segment.
    if id.match_indices(':').any(|(at, _)| {
        let value = &id[at + 1..];
        if value.starts_with(':') || matches!(value, "" | "null" | "None" | "nil") {
            return false;
        }
        let key = id[..at].rsplit(['.', ':']).next().unwrap_or_default();
        secrets::is_forbidden_secret_field(key)
    }) {
        return true;
    }

    // Match diff_redaction::looks_like_pem_base64_line for the CLI alphabet.
    // A leading minus is a diff marker. Hexadecimal IDs are preserved verbatim.
    let bytes = id.strip_prefix('-').unwrap_or(id).as_bytes();
    bytes.len() >= 40
        && bytes.iter().all(u8::is_ascii_alphanumeric)
        && !bytes.iter().all(u8::is_ascii_hexdigit)
        && bytes.iter().any(u8::is_ascii_uppercase)
        && bytes.iter().any(u8::is_ascii_lowercase)
        && (bytes.len() >= 48 || bytes.iter().any(u8::is_ascii_digit))
}

pub(crate) fn run(args: &[String]) -> CliOutput {
    let json_hint = has_json_flag(args);
    let action = match args.first().map(String::as_str) {
        Some("-h" | "--help") => return ok_out(HELP.into()),
        Some(other) => other,
        None => return invalid_args("ops requires an action (try --help)", json_hint),
    };
    let mut as_json = false;
    let mut id: Option<&str> = None;
    let mut body_raw: Option<&str> = None;
    let mut endpoint: Option<&str> = None;
    let mut skill_dir: Option<&str> = None;
    let mut i = 1;
    while i < args.len() {
        let flag = args[i].as_str();
        let slot = match flag {
            "--json" => {
                as_json = true;
                i += 1;
                continue;
            }
            "-h" | "--help" => return ok_out(HELP.into()),
            "--id" => &mut id,
            "--body" => &mut body_raw,
            "--endpoint" => &mut endpoint,
            "--skill-dir" => &mut skill_dir,
            _ => return invalid_args("unknown ops option", json_hint),
        };
        if slot.is_some() {
            return invalid_args(&format!("duplicate {flag}"), json_hint);
        }
        match take_value(args, &mut i, flag) {
            Ok(val) if !val.trim().is_empty() => *slot = Some(val),
            _ => return invalid_args(&format!("missing or empty value for {flag}"), json_hint),
        }
        i += 1;
    }

    if action == "diagnostics-binaries" && (id.is_some() || body_raw.is_some()) {
        return invalid_args("diagnostics-binaries takes neither --id nor --body", as_json);
    }
    if action.starts_with("analytics-") && (id.is_some() || body_raw.is_some()) {
        return invalid_args("analytics reads take neither --id nor --body", as_json);
    }
    if matches!(action, "traces-clear" | "traces-delete") && body_raw.is_some() {
        return invalid_args("unsupported --body for trace deletion. Filter with --id THREAD_ID", as_json);
    }
    let body = match body_raw {
        Some(raw) => {
            if raw.len() > MAX_BODY {
                return invalid_args("--body exceeds 256 KiB", as_json);
            }
            if json_strict::parse_strict(raw.as_bytes()).is_err() {
                return invalid_args("--body must be valid JSON", as_json);
            }
            raw.to_owned()
        }
        None => String::new(),
    };

    let port_override = match endpoint.map(parse_endpoint).transpose() {
        Ok(port) => port,
        Err(()) => return invalid_args("--endpoint must be an HTTP loopback origin", as_json),
    };
    let validated_id = match action {
        "t3-thread"
        | "thread-output"
        | "thread-tail"
        | "traces-delete"
        | "ci-heal-verify"
        | "ci-heal-record-failure" => match id.filter(|s| valid_segment(s)) {
            Some(tid) => Some(tid),
            None => return invalid_args(&format!("{action} requires a valid --id"), as_json),
        },
        "trace" => match id.filter(|s| {
            s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<i64>().is_ok_and(|n| n > 0)
        }) {
            Some(tid) => Some(tid),
            None => {
                return invalid_args(
                    "trace requires a positive numeric --id (trace ID)",
                    as_json,
                );
            }
        },
        "traces" | "traces-clear" if id.is_some_and(|s| !valid_segment(s)) => {
            return invalid_args(&format!("{action} requires a valid --id"), as_json)
        }
        "traces" | "traces-clear" => id,
        "cutover-readiness"
        | "traces-policy"
        | "traces-policy-set"
        | "safe-console-check"
        | "standalone-cutover"
        | "dispatch-evaluate"
        | "dispatch-ledger"
        | "t3-status"
        | "t3-outputs"
        | "t3-quota"
        | "t3-threads"
        | "local-llm-status"
        | "local-llm-start"
        | "local-llm-stop"
        | "local-llm-config" => None,
        other if coded_route(other).is_some() => None,
        _ => return invalid_args(&format!("unknown ops action '{action}'"), as_json),
    };

    if matches!(action, "traces-clear" | "traces-delete")
        && validated_id.is_some_and(ambiguous_trace_id)
    {
        return invalid_args("cannot safely delete traces for an ambiguous --id", as_json);
    }
    let dir = skill_dir.map(PathBuf::from).unwrap_or_else(default_skill_dir);
    let timeout = if action.starts_with("merge-train-") || action == "hygiene-run" { MERGE_TRAIN_TIMEOUT } else { REQUEST_TIMEOUT };

    let (port, token) = match credentials(&dir, port_override) {
        Ok(creds) => creds,
        Err(err) => return err.output(as_json),
    };

    if let Some((method, route)) = coded_route(action) {
        let route = if action == "analytics-export" && !as_json { "/v1/analytics/export?format=csv" } else { route };
        return match exchange(port, &token, method, route, &body, timeout, true) {
            Ok((200, Value::String(text))) if !as_json && matches!(action, "analytics-export" | "analytics-weekly") => ok_out(text),
            Ok((200, value)) => crate::output::daemon_reply(value),
            Ok((status, value)) => crate::backlog::refusal(status, value, as_json),
            Err(failure) => failure.output(as_json),
        };
    }

    let result = match action {
        "cutover-readiness" => daemon_request("GET", "/v1/cutover/readiness", port, &token, "", timeout),
        "safe-console-check" => daemon_request("POST", "/v1/cutover/safe-console-check", port, &token, &body, timeout),
        "standalone-cutover" => daemon_request("GET", "/v1/standalone/cutover", port, &token, "", timeout),
        "dispatch-evaluate" => daemon_request("POST", "/v1/dispatch/evaluate", port, &token, &body, timeout),
        "dispatch-ledger" => daemon_request("GET", "/v1/dispatch/ledger", port, &token, "", timeout),
        "t3-status" => daemon_request("GET", "/v1/integrations/t3", port, &token, "", timeout),
        "t3-outputs" => daemon_request("GET", "/v1/integrations/t3/outputs", port, &token, "", timeout),
        "t3-quota" => daemon_request("GET", "/v1/integrations/t3/quota-source", port, &token, "", timeout),
        "t3-threads" => daemon_request("GET", "/v1/integrations/t3/threads", port, &token, "", timeout),
        "t3-thread" => {
            let tid = validated_id.unwrap_or_default();
            let thread_route = format!("{T3_THREADS_BASE}/{tid}");
            daemon_request("GET", thread_route, port, &token, "", timeout)
        }
        "local-llm-status" => daemon_request("GET", "/v1/local-llm/status", port, &token, "", timeout),
        "local-llm-start" => daemon_request("POST", "/v1/local-llm/start", port, &token, "", timeout),
        "local-llm-stop" => daemon_request("POST", "/v1/local-llm/stop", port, &token, "", timeout),
        "local-llm-config" => daemon_request("PUT", "/v1/local-llm/config", port, &token, &body, timeout),
        "thread-output" => {
            let tid = validated_id.unwrap_or_default();
            let output_route = format!("/v1/thread-output?id={tid}");
            daemon_request("GET", output_route, port, &token, "", timeout)
        }
        "thread-tail" => {
            let tid = validated_id.unwrap_or_default();
            let tail_route = format!("/v1/threads/{tid}/tail");
            daemon_request("GET", tail_route, port, &token, "", timeout)
        }
        "traces" => {
            let list_route = match validated_id {
                Some(tid) => format!("/v1/traces?thread_id={tid}"),
                None => "/v1/traces".to_owned(),
            };
            daemon_request("GET", list_route, port, &token, "", timeout)
        }
        "trace" => {
            let trace_id = validated_id.unwrap_or_default();
            let detail_route = format!("/v1/traces/{trace_id}");
            daemon_request("GET", detail_route, port, &token, "", timeout)
        }
        "traces-clear" if id.is_none() => daemon_request("DELETE", "/v1/traces", port, &token, "", timeout),
        "traces-delete" | "traces-clear" => {
            let Some(tid) = validated_id else {
                return invalid_args("expected a thread ID for trace deletion", as_json);
            };
            let delete_route = format!("/v1/traces?thread_id={tid}");
            daemon_request("DELETE", delete_route, port, &token, "", timeout)
        }
        "traces-policy" => daemon_request("GET", "/v1/traces/policy", port, &token, "", timeout),
        "traces-policy-set" => daemon_request("PUT", "/v1/traces/policy", port, &token, &body, timeout),
        "ci-heal-verify" => {
            let wid = validated_id.unwrap_or_default();
            let verify_route = format!("/v1/prs/{wid}/ci-heal/verify");
            daemon_request("POST", verify_route, port, &token, &body, timeout)
        }
        "ci-heal-record-failure" => {
            let wid = validated_id.unwrap_or_default();
            let record_route = format!("/v1/prs/{wid}/ci-heal/record-failure");
            daemon_request("POST", record_route, port, &token, &body, timeout)
        }
        _ => unreachable!("validated above"),
    };

    match result {
        Ok(value) => crate::output::daemon_reply(value),
        Err(err) => err.output(as_json),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_deletion_distinguishes_opaque_ids_from_safe_long_ids() {
        for id in [
            "Ax7".repeat(13),
            "AaZz".repeat(11),
            "aB19".repeat(16),
            "az12".repeat(16),
            "t3:Thread-17".repeat(5),
            "key::thread".into(),
        ] {
            assert!(!ambiguous_trace_id(&id), "{id}");
        }
        for id in [
            "Az".repeat(24),
            format!("-{}", "Ax7z".repeat(10)),
            "unknown".into(),
            "thread.token:value".into(),
        ] {
            assert!(ambiguous_trace_id(&id), "{id}");
        }
    }

    #[test]
    fn ops_help_and_validation() {
        let help = run(&["--help".into()]);
        assert_eq!(help.exit_code, crate::EXIT_OK);
        assert!(help.stdout.contains("cutover-readiness"));
        assert!(help.stdout.contains("--id TRACE_ID"));
        assert!(!help.stdout.contains("--id RUN_ID"));
        assert!(help.stdout.contains("POST /v1/merge-train/plan"));
        assert!(help.stdout.contains("POST /v1/merge-train/build"));

        let missing = run(&[]);
        assert_eq!(missing.exit_code, crate::EXIT_INVALID_ARGS);

        let bad_id = run(&["thread-output".into(), "--id".into(), "../etc".into()]);
        assert_eq!(bad_id.exit_code, crate::EXIT_INVALID_ARGS);

        for bad_trace_id in ["run-123", "0", "-5", "+5"] {
            let bad_trace = run(&["trace".into(), "--id".into(), bad_trace_id.into()]);
            assert_eq!(bad_trace.exit_code, crate::EXIT_INVALID_ARGS);
            assert!(bad_trace.stderr.contains("numeric"));
        }
        assert_eq!(run(&["trace".into()]).exit_code, crate::EXIT_INVALID_ARGS);

        // A bare delete must never widen to every stored trace.
        let bare_delete = run(&["traces-delete".into()]);
        assert_eq!(bare_delete.exit_code, crate::EXIT_INVALID_ARGS);

        let bad_thread = run(&["traces".into(), "--id".into(), "a&b".into()]);
        assert_eq!(bad_thread.exit_code, crate::EXIT_INVALID_ARGS);

        let bad_json = run(&["dispatch-evaluate".into(), "--body".into(), "{bad".into()]);
        assert_eq!(bad_json.exit_code, crate::EXIT_INVALID_ARGS);
    }

    #[test]
    fn coded_actions_send_their_route_and_keep_the_refusal_reason() {
        for action in [
            "peer-identity", "peer-host", "peer-pin", "peer-rotate", "peer-revoke",
            "merge-train-plan", "merge-train-build", "analytics-scorecard", "analytics-export", "analytics-weekly",
        ] {
            let route = coded_route(action).unwrap().1;
            let body = r#"{"schema_version":1,"error":{"code":"peer_already_pinned"}}"#;
            let out = serve_action(action, route, "409 Conflict", "application/json", body);
            assert_eq!(out.exit_code, crate::EXIT_REFUSED);
            if action == "analytics-export" {
                let error = serde_json::from_str::<Value>(&out.stdout).unwrap();
                assert_eq!(error["error"], "peer_already_pinned");
            } else {
                assert!(out.stderr.contains("peer_already_pinned"), "{action}: {}", out.stderr);
            }
        }
    }

    #[test]
    fn diagnostics_binaries_reads_the_operator_report() {
        let out = serve_action("diagnostics-binaries", "/v1/diagnostics/binaries", "200 OK",
            "application/json", r#"{"schema_version":1,"all_match":false}"#);
        assert_eq!(out.exit_code, 0);
        assert_eq!(serde_json::from_str::<Value>(&out.stdout).unwrap()["all_match"], false);
    }

    #[test]
    fn analytics_reads_require_the_expected_media() {
        for action in ["analytics-scorecard", "analytics-export"] {
            let path = coded_route(action).unwrap().1;
            let out = serve_action(action, path, "200 OK", "application/json", r#"{"schema_version":1}"#);
            assert_eq!(out.exit_code, 0);
            assert_eq!(serde_json::from_str::<Value>(&out.stdout).unwrap()["schema_version"], 1);
        }
        for (action, path, media, body) in [
            ("analytics-export", "/v1/analytics/export?format=csv", "text/csv", "scope,group"),
            ("analytics-weekly", "/v1/analytics/digest/weekly", "text/markdown", "# Digest"),
        ] {
            let out = serve_action(action, path, "200 OK", media, body);
            assert_eq!(out.exit_code, 0);
            assert_eq!(out.stdout.trim(), body);
            assert_eq!(serve_action(action, path, "200 OK", "text/html", body).exit_code, crate::EXIT_ERROR);
        }
    }

    fn serve_action(action: &str, path: &str, status: &'static str, media: &'static str, body: &'static str) -> CliOutput {
        use std::io::{Read, Write};
        let (method, _) = coded_route(action).expect("coded action");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("address").port();
        let dir = std::env::temp_dir().join(format!("fw-cli-{action}-{port}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("daemon")).expect("state dir");
        let record = format!(
            r#"{{"http_port":{port},"token":"{}"}}"#,
            "a".repeat(64)
        );
        std::fs::write(dir.join("daemon/local-api.json"), record).expect("record");
        let server = std::thread::spawn(move || {
            // A client that never connects must fail the test, not hang it.
            listener.set_nonblocking(true).expect("nonblocking");
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(cause) => assert!(std::time::Instant::now() < deadline, "no request: {cause}"),
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            stream.set_nonblocking(false).expect("blocking");
            stream.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
            let mut received = Vec::new();
            let mut chunk = [0_u8; 1024];
            while !received.ends_with(b"{}") && !received.ends_with(b"close\r\n\r\n") {
                let read = stream.read(&mut chunk).expect("read");
                assert!(read > 0, "request ended early");
                received.extend_from_slice(&chunk[..read]);
            }
            write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {media}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                .expect("reply");
            String::from_utf8(received).expect("request")
        });
        let mut args = vec![action.to_owned(), "--skill-dir".into(), dir.display().to_string()];
        if method == "POST" {
            args.extend(["--body".into(), "{}".into()]);
        }
        if action == "analytics-export" && !path.contains('?') {
            args.push("--json".into());
        }
        let out = run(&args);
        let request = server.join().expect("server");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(request.starts_with(&format!("{method} {path} HTTP/1.1")), "{request}");
        out
    }
}
