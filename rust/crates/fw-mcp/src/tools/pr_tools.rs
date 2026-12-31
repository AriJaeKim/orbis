//! Pull-request watches and CI tools, including legacy pr_watch and pr_unwatch.
//!
//! Thin, strictly validated clients for the loopback fw-daemon `/v1/prs` routes. The daemon
//! owns GitHub access (`gh`), persistence, and the background tick that wakes the watching
//! thread; these tools only shape requests and project responses. Listed only when
//! `config.json` opts in with `{"pr_watch": {"enabled": true}}` (default off), matching the
//! daemon-side feature flag.

use crate::tools::rag_search::{load_local_api, loopback_exchange, LocalApiEndpoint};
use crate::tools::team_gate::load_config;
use crate::tools::{read_only_annotations, BadArguments, ToolOutput};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::time::{Duration, Instant};

pub const PR_WATCH: &str = "pr_watch";
pub const PR_UNWATCH: &str = "pr_unwatch";
pub const PR_LIST: &str = "pr_list";
pub const CI_LOGS: &str = "ci_logs";
pub const CI_RERUN: &str = "ci_rerun";
pub const WATCH_PULL_REQUEST: &str = "watch_pull_request";
pub const UNWATCH_PULL_REQUEST: &str = "unwatch_pull_request";
pub const LINK_PULL_REQUEST: &str = "link_pull_request";
pub const UNLINK_PULL_REQUEST: &str = "unlink_pull_request";
/// Canonical PR tool names advertised in `tools/list` (`pr_watch`/`pr_unwatch` are server-side aliases).
pub const CANONICAL_TOOL_NAMES: [&str; 7] = [
    PR_LIST, CI_LOGS, CI_RERUN, WATCH_PULL_REQUEST, UNWATCH_PULL_REQUEST, LINK_PULL_REQUEST,
    UNLINK_PULL_REQUEST,
];
/// All accepted PR tool names including legacy `pr_watch` and `pr_unwatch` aliases.
pub const TOOL_NAMES: [&str; 9] = [
    PR_WATCH, PR_UNWATCH, PR_LIST, CI_LOGS, CI_RERUN, WATCH_PULL_REQUEST, UNWATCH_PULL_REQUEST,
    LINK_PULL_REQUEST, UNLINK_PULL_REQUEST,
];

/// `config.json` block that opts the tools in.
pub const CONFIG_KEY: &str = "pr_watch";
/// Longest accepted pull-request URL (the daemon enforces the same bound).
pub const MAX_URL_BYTES: usize = 512;
/// Longest accepted watch / thread id (`threads::validate_id` on the daemon side).
pub const MAX_ID_BYTES: usize = 64;
/// Log tail bounds for `ci_logs`, kept well under the loopback response cap after JSON escaping.
pub const MIN_LOG_BYTES: u64 = 1_024;
pub const MAX_LOG_BYTES: u64 = 64 * 1_024;
pub const DEFAULT_LOG_BYTES: u64 = 32 * 1_024;
/// Budget for routes that only touch daemon state.
pub const LOCAL_TIMEOUT: Duration = Duration::from_secs(3);
/// Budget for routes that call `gh` (up to three runs at 20 s each, plus slack).
pub const GH_TIMEOUT: Duration = Duration::from_secs(65);
const MAX_REASON_BYTES: usize = 64;

/// Whether `config.json` opts into the PR tools (`pr_watch.enabled == true`, default off).
pub fn enabled(skill_dir: &Path) -> bool {
    let (cfg, _) = load_config(skill_dir);
    cfg.get(CONFIG_KEY)
        .and_then(|block| block.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub fn is_pr_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name)
}

fn mutating_annotations(destructive: bool, idempotent: bool, open_world: bool) -> Value {
    json!({
        "readOnlyHint": false,
        "destructiveHint": destructive,
        "idempotentHint": idempotent,
        "openWorldHint": open_world
    })
}

fn id_schema(description: &str) -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": MAX_ID_BYTES,
        "pattern": "^[A-Za-z0-9][A-Za-z0-9_-]*$",
        "description": description
    })
}

fn run_id_schema(description: &str) -> Value {
    json!({"type": "integer", "minimum": 1, "description": description})
}

fn watch_descriptor(name: &str, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": "Watch a GitHub PR per thread. Wake on check results, conflicts, reviews, merge or closure. Merged and closed PRs are unwatched automatically.",
        "annotations": mutating_annotations(false, true, true),
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": required,
            "properties": {
                "url": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_URL_BYTES,
                    "description": "https URL of the pull request."
                },
                "thread_id": id_schema("Thread to wake on updates.")
            }
        }
    })
}

fn unwatch_descriptor(name: &str) -> Value {
    json!({
        "name": name,
        "description": "Stop watching a pull request by watch id.",
        "annotations": mutating_annotations(true, true, false),
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["id"],
            "properties": {"id": id_schema("Watch id from watch_pull_request, pr_watch or pr_list.")}
        }
    })
}

/// Compact `tools/list` descriptors for the 7 canonical PR tools (legacy `pr_watch` and
/// `pr_unwatch` remain callable aliases via [`descriptor_for`] and [`build_request`]).
pub fn descriptors() -> Vec<Value> {
    let watch = watch_descriptor;
    let unwatch = unwatch_descriptor;
    vec![
        json!({
            "name": PR_LIST,
            "description": "List watched pull requests with their last observed checks, review and lifecycle state.",
            "annotations": read_only_annotations(),
            "inputSchema": {"type": "object", "additionalProperties": false, "properties": {}}
        }),
        json!({
            "name": CI_LOGS,
            "description": "Fetch a bounded, redacted tail of failed CI logs for a watched pull request (falls back to the checks table when no run failed).",
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            },
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["id"],
                "properties": {
                    "id": id_schema("Watch id."),
                    "run_id": run_id_schema("Only this workflow run (default: every failed run)."),
                    "view": {
                        "type": "string", "enum": ["full", "diagnostic"],
                        "description": "diagnostic returns up to 2 KiB of failure evidence and next actions. Default full returns redacted logs."
                    },
                    "max_bytes": {
                        "type": "integer",
                        "minimum": MIN_LOG_BYTES,
                        "maximum": MAX_LOG_BYTES,
                        "description": "Log tail budget in bytes (default 32768)."
                    }
                }
            }
        }),
        json!({
            "name": CI_RERUN,
            "description": "Re-run failed GitHub Actions jobs for a watched pull request.",
            "annotations": mutating_annotations(false, false, true),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["id"],
                "properties": {
                    "id": id_schema("Watch id."),
                    "run_id": run_id_schema("Only this workflow run (default: every failed run).")
                }
            }
        }),
        watch(WATCH_PULL_REQUEST, &["url", "thread_id"]),
        unwatch(UNWATCH_PULL_REQUEST),
        json!({
            "name": LINK_PULL_REQUEST,
            "description": "Link a GitHub PR to a thread without polling. The link stays listed in pr_list after unwatch or merge.",
            "annotations": mutating_annotations(false, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["url", "thread_id"],
                "properties": {
                    "url": {"type": "string", "minLength": 1, "maxLength": MAX_URL_BYTES, "description": "https URL of the pull request."},
                    "thread_id": id_schema("Thread that owns the link.")
                }
            }
        }),
        json!({
            "name": UNLINK_PULL_REQUEST,
            "description": "Remove a thread PR link by link id. Any watch on the PR is unchanged.",
            "annotations": mutating_annotations(true, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["id"],
                "properties": {"id": id_schema("Link id (prl_...) from pr_list or link_pull_request.")}
            }
        }),
    ]
}

/// Resolve the raw descriptor for any canonical PR tool or legacy alias (`pr_watch` / `pr_unwatch`).
pub fn descriptor_for(name: &str) -> Option<Value> {
    match name {
        PR_WATCH => Some(watch_descriptor(PR_WATCH, &["url"])),
        PR_UNWATCH => Some(unwatch_descriptor(PR_UNWATCH)),
        _ => descriptors().into_iter().find(|desc| desc["name"] == name),
    }
}

/// One validated daemon request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrRequest {
    pub method: &'static str,
    pub route: String,
    pub body: String,
    pub timeout: Duration,
}

fn bad(message: &str) -> BadArguments {
    BadArguments(message.to_owned())
}

fn reject_unknown(args: &Map<String, Value>, allowed: &[&str]) -> Result<(), BadArguments> {
    if args.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(bad("unknown argument"));
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_ID_BYTES
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn required_id<'a>(args: &'a Map<String, Value>, key: &str, message: &str) -> Result<&'a str, BadArguments> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|id| valid_id(id))
        .ok_or_else(|| bad(message))
}

fn optional_u64(
    args: &Map<String, Value>,
    key: &str,
    range: std::ops::RangeInclusive<u64>,
    message: &str,
) -> Result<Option<u64>, BadArguments> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .filter(|n| range.contains(n))
            .map(Some)
            .ok_or_else(|| bad(message)),
    }
}

/// Validate arguments for `name` and build the daemon request.
pub fn build_request(name: &str, args: &Map<String, Value>) -> Result<PrRequest, BadArguments> {
    match name {
        PR_WATCH | WATCH_PULL_REQUEST | LINK_PULL_REQUEST => {
            reject_unknown(args, &["url", "thread_id"])?;
            let url = args
                .get("url")
                .and_then(Value::as_str)
                .filter(|u| {
                    u.len() <= MAX_URL_BYTES
                        && u.starts_with("https://")
                        && !u.chars().any(|c| c.is_control() || c.is_whitespace())
                })
                .ok_or_else(|| bad("url must be an https pull request URL (up to 512 bytes)"))?;
            let mut body = Map::new();
            body.insert("url".into(), json!(url));
            match args.get("thread_id") {
                None | Some(Value::Null) if name == PR_WATCH => {}
                _ => {
                    let thread = required_id(
                        args,
                        "thread_id",
                        "thread_id must be 1-64 characters [A-Za-z0-9_-] starting alphanumeric",
                    )?;
                    body.insert("thread_id".into(), json!(thread));
                }
            }
            let link = name == LINK_PULL_REQUEST;
            Ok(PrRequest {
                method: "POST",
                route: if link { "/v1/prs/links" } else { "/v1/prs/watch" }.into(),
                body: Value::Object(body).to_string(),
                timeout: if link { LOCAL_TIMEOUT } else { GH_TIMEOUT },
            })
        }
        PR_UNWATCH | UNWATCH_PULL_REQUEST => {
            reject_unknown(args, &["id"])?;
            let id = required_id(args, "id", "id must be a watch id")?;
            Ok(PrRequest {
                method: "DELETE",
                route: format!("/v1/prs/watch/{id}"),
                body: String::new(),
                timeout: LOCAL_TIMEOUT,
            })
        }
        UNLINK_PULL_REQUEST => {
            reject_unknown(args, &["id"])?;
            let id = required_id(args, "id", "id must be a link id")?;
            Ok(PrRequest {
                method: "DELETE",
                route: format!("/v1/prs/links/{id}"),
                body: String::new(),
                timeout: LOCAL_TIMEOUT,
            })
        }
        PR_LIST => {
            reject_unknown(args, &[])?;
            Ok(PrRequest {
                method: "GET",
                route: "/v1/prs".into(),
                body: String::new(),
                timeout: LOCAL_TIMEOUT,
            })
        }
        CI_LOGS => {
            reject_unknown(args, &["id", "run_id", "max_bytes", "view"])?;
            let id = required_id(args, "id", "id must be a watch id")?;
            let run_id = optional_u64(args, "run_id", 1..=u64::MAX, "run_id must be a positive integer")?;
            let max_bytes = optional_u64(
                args,
                "max_bytes",
                MIN_LOG_BYTES..=MAX_LOG_BYTES,
                "max_bytes must be an integer from 1024 to 65536",
            )?
            .unwrap_or(DEFAULT_LOG_BYTES);
            let mut route = format!("/v1/prs/{id}/ci-logs?max_bytes={max_bytes}");
            if let Some(run) = run_id {
                route.push_str(&format!("&run_id={run}"));
            }
            match args.get("view").map(Value::as_str) {
                None | Some(Some("full")) => {}
                Some(Some("diagnostic")) => route.push_str("&view=diagnostic"),
                _ => return Err(bad("view must be full or diagnostic")),
            }
            Ok(PrRequest {
                method: "GET",
                route,
                body: String::new(),
                timeout: GH_TIMEOUT,
            })
        }
        CI_RERUN => {
            reject_unknown(args, &["id", "run_id"])?;
            let id = required_id(args, "id", "id must be a watch id")?;
            let run_id = optional_u64(args, "run_id", 1..=u64::MAX, "run_id must be a positive integer")?;
            let body = match run_id {
                Some(run) => json!({"run_id": run}),
                None => json!({}),
            };
            Ok(PrRequest {
                method: "POST",
                route: format!("/v1/prs/{id}/ci-rerun"),
                body: body.to_string(),
                timeout: GH_TIMEOUT,
            })
        }
        _ => Err(bad("unknown tool")),
    }
}

fn unavailable(reason: &str, status: Option<u16>) -> ToolOutput {
    let mut payload = json!({"available": false, "reason": reason});
    if let Some(status) = status {
        payload["status"] = json!(status);
    }
    ToolOutput {
        payload,
        is_error: true,
    }
}

/// The daemon's stable `error.code`, if it is a short snake_case token.
fn daemon_error_code(body: &Value) -> Option<&str> {
    body.get("error")
        .and_then(|e| e.get("code"))
        .and_then(Value::as_str)
        .filter(|code| {
            !code.is_empty()
                && code.len() <= MAX_REASON_BYTES
                && code.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
}

/// Execute a validated request against an already-loaded loopback endpoint.
pub fn execute(endpoint: &LocalApiEndpoint, request: &PrRequest) -> ToolOutput {
    let deadline = Instant::now() + request.timeout;
    match loopback_exchange(endpoint, request.method, &request.route, &request.body, deadline) {
        Err(err) => unavailable(err.reason(), None),
        Ok((status, body)) if (200..=299).contains(&status) => match body {
            Ok(Value::Object(mut map)) => {
                map.remove("schema_version");
                map.insert("available".into(), json!(true));
                ToolOutput {
                    payload: Value::Object(map),
                    is_error: false,
                }
            }
            Ok(_) => unavailable("invalid_daemon_response", Some(status)),
            Err(err) => unavailable(err.reason(), Some(status)),
        },
        Ok((status, body)) => {
            let reason = match (status, body.as_ref().ok().and_then(daemon_error_code)) {
                (401 | 403, _) => "daemon_auth_rejected",
                (_, Some(code)) => code,
                _ => "daemon_http_error",
            };
            unavailable(reason, Some(status))
        }
    }
}

/// Dispatch one PR tool call.
pub fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    let request = build_request(name, args)?;
    if !enabled(skill_dir) {
        return Ok(unavailable("pr_watch_disabled", None));
    }
    match load_local_api(skill_dir) {
        Ok(endpoint) => Ok(execute(&endpoint, &request)),
        Err(reason) => Ok(unavailable(reason, None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    fn temp_skill(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fw-mcp-pr-tools-{tag}-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("daemon")).unwrap();
        dir
    }

    /// One-shot loopback daemon that records the raw request and replies with `status`/`body`.
    fn fake_daemon(status: u16, body: &'static str) -> (LocalApiEndpoint, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&raw);
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| l.strip_prefix("Content-Length: "))
                        .map_or(0, |v| v.trim().parse::<usize>().unwrap());
                    if raw.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            String::from_utf8(raw).unwrap()
        });
        (
            LocalApiEndpoint {
                addr,
                token: "t".repeat(40),
            },
            handle,
        )
    }

    #[test]
    fn descriptors_are_strict_and_named() {
        let tools = descriptors();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, CANONICAL_TOOL_NAMES);
        assert!(!names.contains(&PR_WATCH) && !names.contains(&PR_UNWATCH));
        for tool in &tools {
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
            assert!(tool["annotations"]["readOnlyHint"].is_boolean());
        }
        assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
        assert_eq!(tools[1]["annotations"]["readOnlyHint"], true);
        assert_eq!(tools[2]["annotations"]["idempotentHint"], false);
        assert_eq!(tools[4]["annotations"]["destructiveHint"], true);
        assert!(TOOL_NAMES.iter().all(|n| is_pr_tool(n)));
        assert!(TOOL_NAMES.iter().all(|n| descriptor_for(n).is_some()));
        assert!(!is_pr_tool("rag_search"));
    }

    #[test]
    fn named_watches_require_an_owner_and_share_legacy_routes() {
        let url = "https://github.com/a/b/pull/1";
        for input in [json!({"url":url}), json!({"url":url,"thread_id":null})] {
            assert!(build_request(WATCH_PULL_REQUEST, &args(input)).is_err());
        }
        let input = args(json!({"url":url,"thread_id":"thr_1"}));
        assert_eq!(build_request(WATCH_PULL_REQUEST, &input).unwrap(),
                   build_request(PR_WATCH, &input).unwrap());
        let id = args(json!({"id":"pr_1"}));
        assert_eq!(build_request(UNWATCH_PULL_REQUEST, &id).unwrap(),
                   build_request(PR_UNWATCH, &id).unwrap());
        assert_eq!(descriptors()[3]["inputSchema"]["required"], json!(["url","thread_id"]));
        assert_eq!(descriptor_for(PR_WATCH).unwrap()["inputSchema"]["required"], json!(["url"]));
        let url_only = args(json!({"url":url}));
        assert!(build_request(LINK_PULL_REQUEST, &url_only).is_err(), "links need an owning thread");
        let link = build_request(LINK_PULL_REQUEST, &input).unwrap();
        assert_eq!((link.method, link.route.as_str(), link.timeout), ("POST", "/v1/prs/links", LOCAL_TIMEOUT));
        let unlink = build_request(UNLINK_PULL_REQUEST, &args(json!({"id":"prl_0123456789ab"}))).unwrap();
        assert_eq!((unlink.method, unlink.route.as_str()), ("DELETE", "/v1/prs/links/prl_0123456789ab"));
        assert!(build_request(UNLINK_PULL_REQUEST, &args(json!({"id":"../x"}))).is_err());
        assert_eq!(descriptors()[6]["annotations"]["destructiveHint"], true);
    }

    #[test]
    fn build_request_shapes_routes_and_bodies() {
        let watch = build_request(
            PR_WATCH,
            &args(json!({"url": "https://github.com/a/b/pull/1", "thread_id": "thr_1"})),
        )
        .unwrap();
        assert_eq!((watch.method, watch.route.as_str()), ("POST", "/v1/prs/watch"));
        assert_eq!(
            serde_json::from_str::<Value>(&watch.body).unwrap(),
            json!({"url": "https://github.com/a/b/pull/1", "thread_id": "thr_1"})
        );
        assert_eq!(watch.timeout, GH_TIMEOUT);
        let watch = build_request(PR_WATCH, &args(json!({"url": "https://github.com/a/b/pull/1", "thread_id": null}))).unwrap();
        assert_eq!(watch.body, r#"{"url":"https://github.com/a/b/pull/1"}"#);

        let unwatch = build_request(PR_UNWATCH, &args(json!({"id": "pr_0123456789ab"}))).unwrap();
        assert_eq!((unwatch.method, unwatch.route.as_str()), ("DELETE", "/v1/prs/watch/pr_0123456789ab"));
        assert_eq!(unwatch.timeout, LOCAL_TIMEOUT);

        let list = build_request(PR_LIST, &Map::new()).unwrap();
        assert_eq!((list.method, list.route.as_str(), list.body.as_str()), ("GET", "/v1/prs", ""));

        let logs = build_request(CI_LOGS, &args(json!({"id": "pr_1"}))).unwrap();
        assert_eq!(logs.route, "/v1/prs/pr_1/ci-logs?max_bytes=32768");
        let view = |v: Value| build_request(CI_LOGS, &args(json!({"id":"pr_1","view":v})));
        assert_eq!(view(json!("full")).unwrap().route, logs.route);
        assert_eq!(view(json!("diagnostic")).unwrap().route, format!("{}&view=diagnostic", logs.route));
        for bad in [json!("both"), json!(true), Value::Null] {
            assert!(view(bad).is_err());
        }
        let logs = build_request(CI_LOGS, &args(json!({"id": "pr_1", "run_id": 99, "max_bytes": 1024}))).unwrap();
        assert_eq!(logs.route, "/v1/prs/pr_1/ci-logs?max_bytes=1024&run_id=99");

        let rerun = build_request(CI_RERUN, &args(json!({"id": "pr_1"}))).unwrap();
        assert_eq!((rerun.method, rerun.route.as_str(), rerun.body.as_str()), ("POST", "/v1/prs/pr_1/ci-rerun", "{}"));
        let rerun = build_request(CI_RERUN, &args(json!({"id": "pr_1", "run_id": 7}))).unwrap();
        assert_eq!(rerun.body, r#"{"run_id":7}"#);
    }

    #[test]
    fn build_request_rejects_bad_arguments() {
        let long_url = format!("https://github.com/{}", "a".repeat(MAX_URL_BYTES));
        let long_id = "a".repeat(MAX_ID_BYTES + 1);
        for (name, value) in [
            (PR_WATCH, json!({})),
            (PR_WATCH, json!({"url": 5})),
            (PR_WATCH, json!({"url": "http://github.com/a/b/pull/1"})),
            (PR_WATCH, json!({"url": "https://github.com/a/b/pull/1\n"})),
            (PR_WATCH, json!({"url": "https://github.com/a b/pull/1"})),
            (PR_WATCH, json!({"url": long_url})),
            (PR_WATCH, json!({"url": "https://github.com/a/b/pull/1", "thread_id": "../x"})),
            (PR_WATCH, json!({"url": "https://github.com/a/b/pull/1", "thread_id": 3})),
            (PR_WATCH, json!({"url": "https://github.com/a/b/pull/1", "extra": true})),
            (PR_UNWATCH, json!({})),
            (PR_UNWATCH, json!({"id": ""})),
            (PR_UNWATCH, json!({"id": "-x"})),
            (PR_UNWATCH, json!({"id": "a/b"})),
            (PR_UNWATCH, json!({"id": long_id})),
            (PR_LIST, json!({"limit": 1})),
            (CI_LOGS, json!({"id": "pr_1", "run_id": 0})),
            (CI_LOGS, json!({"id": "pr_1", "run_id": -4})),
            (CI_LOGS, json!({"id": "pr_1", "run_id": "5"})),
            (CI_LOGS, json!({"id": "pr_1", "max_bytes": 1023})),
            (CI_LOGS, json!({"id": "pr_1", "max_bytes": MAX_LOG_BYTES + 1})),
            (CI_LOGS, json!({"id": "pr_1", "max_bytes": 2048.5})),
            (CI_RERUN, json!({"id": "pr_1", "run_id": 1.5})),
            (CI_RERUN, json!({"id": "pr_1", "force": true})),
            ("pr_merge", json!({})),
        ] {
            assert!(build_request(name, &args(value.clone())).is_err(), "{name} {value}");
        }
    }

    #[test]
    fn execute_projects_success_and_surfaces_daemon_error_codes() {
        let (endpoint, server) = fake_daemon(201, r#"{"schema_version":1,"id":"pr_1","created":true}"#);
        let request = build_request(
            PR_WATCH,
            &args(json!({"url": "https://github.com/a/b/pull/1", "thread_id": "thr_1"})),
        )
        .unwrap();
        let out = execute(&endpoint, &request);
        assert!(!out.is_error);
        assert_eq!(out.payload, json!({"available": true, "id": "pr_1", "created": true}));
        let raw = server.join().unwrap();
        assert!(raw.starts_with("POST /v1/prs/watch HTTP/1.1\r\n"), "{raw}");
        assert!(raw.contains(&format!("Authorization: Bearer {}\r\n", "t".repeat(40))));
        assert!(raw.ends_with(r#"{"url":"https://github.com/a/b/pull/1","thread_id":"thr_1"}"#));

        let (endpoint, server) = fake_daemon(503, r#"{"schema_version":1,"error":{"code":"gh_unavailable"}}"#);
        let out = execute(&endpoint, &build_request(CI_RERUN, &args(json!({"id": "pr_1"}))).unwrap());
        server.join().unwrap();
        assert!(out.is_error);
        assert_eq!(out.payload, json!({"available": false, "reason": "gh_unavailable", "status": 503}));

        let (endpoint, server) = fake_daemon(404, r#"{"error":{"code":"Not Found <script>"}}"#);
        let out = execute(&endpoint, &build_request(PR_UNWATCH, &args(json!({"id": "pr_1"}))).unwrap());
        server.join().unwrap();
        assert_eq!(out.payload["reason"], "daemon_http_error");

        let (endpoint, server) = fake_daemon(401, r#"{"error":{"code":"unauthorized"}}"#);
        let out = execute(&endpoint, &build_request(PR_LIST, &Map::new()).unwrap());
        server.join().unwrap();
        assert_eq!(out.payload["reason"], "daemon_auth_rejected");

        let (endpoint, server) = fake_daemon(200, "[1]");
        let out = execute(&endpoint, &build_request(PR_LIST, &Map::new()).unwrap());
        server.join().unwrap();
        assert_eq!(out.payload["reason"], "invalid_daemon_response");
    }

    #[test]
    fn execute_reports_unreachable_daemon() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let endpoint = LocalApiEndpoint {
            addr,
            token: "t".repeat(40),
        };
        let out = execute(&endpoint, &build_request(PR_LIST, &Map::new()).unwrap());
        assert!(out.is_error);
        assert_eq!(out.payload["reason"], "daemon_unreachable");
    }

    #[test]
    fn handle_call_is_default_off_and_validates_first() {
        let skill = temp_skill("gate");
        assert!(!enabled(&skill));
        // Validation still runs while disabled.
        assert!(handle_call(PR_UNWATCH, &args(json!({"id": "../x"})), &skill).is_err());
        let out = handle_call(PR_LIST, &Map::new(), &skill).unwrap();
        assert_eq!(out.payload, json!({"available": false, "reason": "pr_watch_disabled"}));

        std::fs::write(skill.join("config.json"), r#"{"pr_watch":{"enabled":"yes"}}"#).unwrap();
        assert!(!enabled(&skill));
        std::fs::write(skill.join("config.json"), r#"{"pr_watch":{"enabled":true}}"#).unwrap();
        assert!(enabled(&skill));
        let out = handle_call(PR_LIST, &Map::new(), &skill).unwrap();
        assert!(out.is_error);
        assert_eq!(out.payload["reason"], "daemon_unconfigured");
        let _ = std::fs::remove_dir_all(&skill);
    }
}
