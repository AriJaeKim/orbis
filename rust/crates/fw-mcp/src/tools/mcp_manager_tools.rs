//! MCP front end for the daemon's bearer-authenticated local config manager.

use super::{
    rag_search::{load_local_api, loopback_request, DaemonError},
    BadArguments, ToolOutput,
};
use crate::sources::{read_json_object, resolve_skill_root};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant},
};

const CONFIG_FILE: &str = "config.json";
const CONFIG_KEY: &str = "mcp_manager";
const TARGETS: [&str; 4] = ["claude", "claude-settings", "codex", "antigravity"];
const MAX_BODY_BYTES: usize = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);

/// Whether `mcp_server_update` is explicitly enabled via `mcp_manager.mcp_tool: true` in `config.json`.
/// Defaults to `false` (opt-in only) so write-capable CLI config mutation is never exposed by default.
pub fn mcp_tool_enabled(skill_dir: &Path) -> bool {
    let Some(root) = resolve_skill_root(skill_dir) else {
        return false;
    };
    let read = read_json_object(&root.join(CONFIG_FILE), Some(&root));
    let Some(cfg) = read.value.and_then(|v| v.as_object().cloned()) else {
        return false;
    };
    matches!(
        cfg.get(CONFIG_KEY)
            .and_then(Value::as_object)
            .and_then(|b| b.get("mcp_tool")),
        Some(Value::Bool(true))
    )
}

pub fn descriptor() -> Value {
    json!({
        "name": "mcp_server_update",
        "description": concat!(
            "List local CLI MCP registrations with redacted secrets, ",
            "upsert a stdio/http/sse registration, toggle enabled state, or remove a registration. ",
            "Select targets explicitly for upsert. ",
            "List, toggle, and remove apply across targets when omitted."
        ),
        "annotations": {
            "readOnlyHint": false,
            "destructiveHint": true,
            "idempotentHint": true,
            "openWorldHint": true
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["list", "upsert", "toggle", "remove"] },
                "name": { "type": "string", "pattern": "^[A-Za-z0-9._-]{1,64}$" },
                "transport": { "type": "string", "enum": ["stdio", "http", "sse"] },
                "command": { "type": "string" },
                "args": { "type": "array", "items": { "type": "string" } },
                "url": { "type": "string" },
                "headers": { "type": "object", "additionalProperties": { "type": "string" } },
                "env": { "type": "object", "additionalProperties": { "type": "string" } },
                "enabled": { "type": "boolean" },
                "targets": {
                    "type": "array", "items": { "type": "string", "enum": TARGETS },
                    "minItems": 1, "uniqueItems": true
                }
            },
            "required": ["action"],
            "additionalProperties": false
        }
    })
}

fn default_transport() -> String {
    "stdio".into()
}

fn default_enabled() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    List {
        targets: Option<Vec<String>>,
    },
    Upsert {
        name: String,
        #[serde(default = "default_transport")]
        transport: String,
        #[serde(default)]
        command: Option<String>,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default = "default_enabled")]
        enabled: bool,
        targets: Vec<String>,
    },
    Toggle {
        name: String,
        enabled: bool,
        targets: Option<Vec<String>>,
    },
    Remove {
        name: String,
        targets: Option<Vec<String>>,
    },
}

struct Request {
    method: &'static str,
    route: String,
    body: String,
    mutating: bool,
}

fn validate_targets(targets: &[String]) -> Result<(), BadArguments> {
    if targets.is_empty()
        || targets.iter().any(|id| !TARGETS.contains(&id.as_str()))
        || targets.iter().collect::<BTreeSet<_>>().len() != targets.len()
    {
        return Err(BadArguments(
            "targets must be unique supported CLI config names".into(),
        ));
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<(), BadArguments> {
    if name.is_empty()
        || name.len() > 64
        || matches!(name, "." | "..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(BadArguments("invalid MCP server name".into()));
    }
    Ok(())
}

fn target_filter(route: &mut String, targets: Option<Vec<String>>) -> Result<(), BadArguments> {
    if let Some(targets) = targets {
        validate_targets(&targets)?;
        route.push_str("?targets=");
        route.push_str(&targets.join(","));
    }
    Ok(())
}

fn request(args: &Map<String, Value>) -> Result<Request, BadArguments> {
    let action: Action = serde_json::from_value(Value::Object(args.clone()))
        .map_err(|_| BadArguments("invalid MCP server update arguments".into()))?;
    let (method, route, body, mutating) = match action {
        Action::List { targets } => {
            let mut route = "/v1/mcp".to_owned();
            target_filter(&mut route, targets)?;
            ("GET", route, String::new(), false)
        }
        Action::Upsert {
            name,
            transport,
            command,
            args,
            url,
            headers,
            env,
            enabled,
            targets,
        } => {
            validate_name(&name)?;
            validate_targets(&targets)?;
            if !matches!(transport.as_str(), "stdio" | "http" | "sse") {
                return Err(BadArguments("unsupported MCP transport".into()));
            }
            let mut payload = Map::new();
            payload.insert("name".into(), json!(name));
            if transport != "stdio" {
                payload.insert("transport".into(), json!(transport));
            }
            if let Some(command) = command {
                payload.insert("command".into(), json!(command));
            }
            if transport == "stdio" || !args.is_empty() {
                payload.insert("args".into(), json!(args));
            }
            if let Some(url) = url {
                payload.insert("url".into(), json!(url));
            }
            if !headers.is_empty() {
                payload.insert("headers".into(), json!(headers));
            }
            payload.insert("env".into(), json!(env));
            if !enabled {
                payload.insert("enabled".into(), json!(false));
            }
            payload.insert("targets".into(), json!(targets));
            let body = Value::Object(payload).to_string();
            if body.len() > MAX_BODY_BYTES {
                return Err(BadArguments("MCP server update is too large".into()));
            }
            ("POST", "/v1/mcp/servers".to_owned(), body, true)
        }
        Action::Toggle {
            name,
            enabled,
            targets,
        } => {
            validate_name(&name)?;
            let mut payload = Map::new();
            payload.insert("enabled".into(), json!(enabled));
            if let Some(targets) = targets {
                validate_targets(&targets)?;
                payload.insert("targets".into(), json!(targets));
            }
            (
                "PATCH",
                format!("/v1/mcp/servers/{name}"),
                Value::Object(payload).to_string(),
                true,
            )
        }
        Action::Remove { name, targets } => {
            validate_name(&name)?;
            let mut route = format!("/v1/mcp/servers/{name}");
            target_filter(&mut route, targets)?;
            ("DELETE", route, String::new(), true)
        }
    };
    Ok(Request {
        method,
        route,
        body,
        mutating,
    })
}

fn caller_mcp_manager_blocker(permission_mode: Option<&str>) -> Option<ToolOutput> {
    super::daemon_client::caller_requires_full_access(
        permission_mode,
        "mcp_manager_requires_full_access",
        "Limited agent sessions cannot mutate CLI MCP registrations via mcp_server_update.",
    )
}

pub fn handle_call(
    skill_dir: &Path,
    args: &Map<String, Value>,
) -> Result<ToolOutput, BadArguments> {
    let caller_mode = std::env::var(super::daemon_client::PERMISSION_MODE_ENV).ok();
    handle_call_with_permission(skill_dir, args, caller_mode.as_deref())
}

fn handle_call_with_permission(
    skill_dir: &Path,
    args: &Map<String, Value>,
    caller_permission_mode: Option<&str>,
) -> Result<ToolOutput, BadArguments> {
    let request = request(args)?;
    if request.mutating {
        if let Some(blocker) = caller_mcp_manager_blocker(caller_permission_mode) {
            return Ok(blocker);
        }
    }
    let result = load_local_api(skill_dir).and_then(|endpoint| {
        loopback_request(
            &endpoint,
            request.method,
            &request.route,
            &request.body,
            Instant::now() + TIMEOUT,
        )
        .map_err(|err| match err {
            DaemonError::Unavailable => "mcp_manager_unavailable",
            other => other.reason(),
        })
    });
    Ok(match result {
        Ok(payload) => ToolOutput {
            payload,
            is_error: false,
        },
        Err(reason) => ToolOutput {
            payload: json!({"available": false, "reason": reason}),
            is_error: true,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    #[test]
    fn constructs_all_three_operations() {
        let list = json!({"action": "list", "targets": ["codex", "claude-settings"]});
        let get = request(list.as_object().unwrap()).unwrap();
        assert_eq!(
            (get.method, get.route.as_str(), get.body.as_str()),
            ("GET", "/v1/mcp?targets=codex,claude-settings", "")
        );

        let upsert = json!({"action": "upsert", "name": "example", "command": "example-client", "targets": ["codex"]});
        let post = request(upsert.as_object().unwrap()).unwrap();
        assert_eq!(
            (post.method, post.route.as_str()),
            ("POST", "/v1/mcp/servers")
        );
        assert_eq!(
            serde_json::from_str::<Value>(&post.body).unwrap(),
            json!({
                "name": "example", "command": "example-client", "args": [], "env": {}, "targets": ["codex"]
            })
        );

        let remote = json!({
            "action": "upsert", "name": "docs", "transport": "http",
            "url": "https://mcp.example.com/v1", "headers": {"Authorization": "Bearer test"},
            "targets": ["claude"]
        });
        let post_remote = request(remote.as_object().unwrap()).unwrap();
        assert_eq!((post_remote.method, post_remote.route.as_str()), ("POST", "/v1/mcp/servers"));
        assert_eq!(
            serde_json::from_str::<Value>(&post_remote.body).unwrap(),
            json!({
                "name": "docs", "transport": "http", "url": "https://mcp.example.com/v1",
                "headers": {"Authorization": "Bearer test"}, "env": {}, "targets": ["claude"]
            })
        );

        let toggle = json!({"action": "toggle", "name": "docs", "enabled": false, "targets": ["claude"]});
        let patch = request(toggle.as_object().unwrap()).unwrap();
        assert_eq!((patch.method, patch.route.as_str()), ("PATCH", "/v1/mcp/servers/docs"));
        assert_eq!(
            serde_json::from_str::<Value>(&patch.body).unwrap(),
            json!({"enabled": false, "targets": ["claude"]})
        );

        let remove = json!({"action": "remove", "name": "a.b-c_1", "targets": ["antigravity"]});
        let delete = request(remove.as_object().unwrap()).unwrap();
        assert_eq!(
            (delete.method, delete.route.as_str(), delete.body.as_str()),
            ("DELETE", "/v1/mcp/servers/a.b-c_1?targets=antigravity", "")
        );
    }

    #[test]
    fn rejects_invalid_parameters_before_contacting_daemon() {
        for args in [
            json!({"action": "list", "name": "unused"}),
            json!({"action": "upsert", "name": "sample", "command": "sample"}),
            json!({"action": "upsert", "name": "sample", "command": "sample", "targets": ["claude", "claude"]}),
            json!({"action": "list", "targets": ["codex&other=1"]}),
            json!({"action": "remove", "name": "../example"}),
            json!({"action": "remove", "name": "%2e%2e"}),
            json!({"action": "remove", "name": ".."}),
            json!({"action": "remove", "name": "a\r\nX-Header: value"}),
        ] {
            assert!(handle_call(Path::new("unused"), args.as_object().unwrap()).is_err());
        }
    }

    #[test]
    fn forwards_only_to_local_daemon_and_returns_its_redacted_inventory() {
        let root = std::env::temp_dir().join(format!(
            "fw-mcp-manager-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("daemon")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let token = "synthetic-loopback-test-credential";
        fs::write(
            root.join("daemon/local-api.json"),
            json!({"http_port": listener.local_addr().unwrap().port(), "token": token}).to_string(),
        )
        .unwrap();
        let receipt =
            json!({"servers": [{"name": "example", "target": "codex", "env": {"DEMO": "***"}}]});
        assert!(load_local_api(&root).is_ok());
        let reply = receipt.to_string();
        // Keep listener acceptance bounded in case the call fails before opening a socket.
        let output = thread::scope(|scope| {
            let call = scope.spawn(|| {
                let args = json!({"action": "list", "targets": ["codex"]});
                handle_call(&root, args.as_object().unwrap()).unwrap()
            });
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + TIMEOUT;
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("test daemon did not receive request: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut head = String::new();
            let mut line = String::new();
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            assert!(head.starts_with("GET /v1/mcp?targets=codex HTTP/1.1\r\n"));
            assert!(head.contains(&format!("Authorization: Bearer {token}\r\n")));
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
            call.join().unwrap()
        });
        fs::remove_dir_all(root).unwrap();
        assert!(!output.is_error);
        assert_eq!(output.payload, receipt);
    }

    #[test]
    fn mutating_actions_refuse_limited_caller_permission_modes_while_list_stays_open() {
        let mutating = [
            json!({"action": "upsert", "name": "fw", "command": "fw-mcp", "targets": ["codex"]}),
            json!({"action": "toggle", "name": "fw", "enabled": false, "targets": ["codex"]}),
            json!({"action": "remove", "name": "fw", "targets": ["codex"]}),
        ];
        let list = json!({"action": "list", "targets": ["codex"]});
        let missing = Path::new("unused-nonexistent-skill-dir");

        for mode in ["read_only", "supervised", "auto_accept_edits", "auto", "unknown"] {
            for args in &mutating {
                let out = handle_call_with_permission(missing, args.as_object().unwrap(), Some(mode))
                    .expect("limited caller returns structured blocker");
                assert!(out.is_error, "{args} {mode}");
                assert_eq!(out.payload["ok"], false, "{args} {mode}");
                assert_eq!(
                    out.payload["reason"], "mcp_manager_requires_full_access",
                    "{args} {mode}"
                );
                assert_eq!(out.payload["caller_permission_mode"], mode, "{args} {mode}");
            }
            let list_out =
                handle_call_with_permission(missing, list.as_object().unwrap(), Some(mode))
                    .expect("list stays open under limited mode");
            assert_ne!(
                list_out.payload["reason"], "mcp_manager_requires_full_access",
                "list {mode}"
            );
        }

        for allowed in [None, Some(""), Some("full_access"), Some(" FULL_ACCESS ")] {
            assert!(caller_mcp_manager_blocker(allowed).is_none(), "{allowed:?}");
            let out = handle_call_with_permission(missing, mutating[0].as_object().unwrap(), allowed)
                .expect("allowed caller reaches daemon lookup");
            assert_ne!(
                out.payload["reason"], "mcp_manager_requires_full_access",
                "upsert {allowed:?}"
            );
        }
    }
}
