//! MCP front end for `GET`/`PATCH /v1/ui/theme` (`theme_set` tool).
//!
//! Lets agents read or update Orbis's theme preset, interface style, and
//! sidebar thread-row density/metadata preferences through the daemon API
//! without touching raw config files.

use super::{
    rag_search::{DaemonError, load_local_api, loopback_request},
    BadArguments, ToolOutput,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    path::Path,
    time::{Duration, Instant},
};

const ROUTE: &str = "/v1/ui/theme";
const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BODY_BYTES: usize = 16 * 1024;
const MAX_PRESET_LEN: usize = 32;

pub const INTERFACE_STYLES: [&str; 3] = ["gallery", "instrument", "glass"];
pub const SIDEBAR_DENSITIES: [&str; 3] = ["compact", "comfortable", "spacious"];

fn valid_preset_slug(preset: &str) -> bool {
    !preset.is_empty()
        && preset.len() <= MAX_PRESET_LEN
        && preset
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn descriptor() -> Value {
    json!({
        "name": "theme_set",
        "description": "Read or update Orbis UI theme preset, interface style, and sidebar thread row density/metadata preferences via /v1/ui/theme without editing raw config files.",
        "annotations": {
            "readOnlyHint": false,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["get", "set", "reset"],
                    "description": "Optional action. Defaults to 'set' when preferences are provided, or 'get' when omitted."
                },
                "theme_preset": {
                    "type": "string",
                    "pattern": "^[a-z0-9-]{1,32}$",
                    "description": "Curated theme preset slug (call with action='get' to inspect supported_theme_presets)."
                },
                "interface_style": {
                    "type": "string",
                    "enum": INTERFACE_STYLES
                },
                "sidebar_rows": {
                    "type": "object",
                    "properties": {
                        "density": { "type": "string", "enum": SIDEBAR_DENSITIES },
                        "show_snippet": { "type": "boolean" },
                        "show_meta": { "type": "boolean" },
                        "show_badges": { "type": "boolean" },
                        "show_status_dot": { "type": "boolean" }
                    },
                    "additionalProperties": false
                }
            },
            "additionalProperties": false
        }
    })
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SidebarRowsArg {
    density: Option<String>,
    show_snippet: Option<bool>,
    show_meta: Option<bool>,
    show_badges: Option<bool>,
    show_status_dot: Option<bool>,
}

impl SidebarRowsArg {
    fn is_empty(&self) -> bool {
        self.density.is_none()
            && self.show_snippet.is_none()
            && self.show_meta.is_none()
            && self.show_badges.is_none()
            && self.show_status_dot.is_none()
    }

    fn to_json(&self) -> Result<Value, BadArguments> {
        let mut map = Map::new();
        if let Some(ref density) = self.density {
            if !SIDEBAR_DENSITIES.contains(&density.as_str()) {
                return Err(BadArguments("invalid sidebar_rows.density".into()));
            }
            map.insert("density".into(), Value::String(density.clone()));
        }
        if let Some(v) = self.show_snippet {
            map.insert("show_snippet".into(), Value::Bool(v));
        }
        if let Some(v) = self.show_meta {
            map.insert("show_meta".into(), Value::Bool(v));
        }
        if let Some(v) = self.show_badges {
            map.insert("show_badges".into(), Value::Bool(v));
        }
        if let Some(v) = self.show_status_dot {
            map.insert("show_status_dot".into(), Value::Bool(v));
        }
        Ok(Value::Object(map))
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeArgs {
    action: Option<String>,
    theme_preset: Option<String>,
    interface_style: Option<String>,
    sidebar_rows: Option<SidebarRowsArg>,
}

struct Request {
    method: &'static str,
    route: &'static str,
    body: String,
}

fn build_request(args: &Map<String, Value>) -> Result<Request, BadArguments> {
    let parsed: ThemeArgs = serde_json::from_value(Value::Object(args.clone()))
        .map_err(|_| BadArguments("invalid theme_set arguments".into()))?;
    let has_updates = parsed.theme_preset.is_some()
        || parsed.interface_style.is_some()
        || parsed
            .sidebar_rows
            .as_ref()
            .is_some_and(|rows| !rows.is_empty());

    let action = match parsed.action.as_deref() {
        Some("get") => "get",
        Some("set") => "set",
        Some("reset") => "reset",
        Some(_) => return Err(BadArguments("invalid theme_set action".into())),
        None => {
            if has_updates {
                "set"
            } else {
                "get"
            }
        }
    };

    if action == "get" {
        if has_updates || parsed.sidebar_rows.is_some() {
            return Err(BadArguments(
                "theme_set get does not accept update fields".into(),
            ));
        }
        return Ok(Request {
            method: "GET",
            route: ROUTE,
            body: String::new(),
        });
    }

    let mut patch = Map::new();
    if action == "reset" {
        patch.insert("reset".into(), Value::Bool(true));
    } else if !has_updates {
        return Err(BadArguments(
            "theme_set set requires at least one preference field".into(),
        ));
    }

    if let Some(ref preset) = parsed.theme_preset {
        if !valid_preset_slug(preset) {
            return Err(BadArguments("invalid theme_preset".into()));
        }
        patch.insert("theme_preset".into(), Value::String(preset.clone()));
    }
    if let Some(ref style) = parsed.interface_style {
        if !INTERFACE_STYLES.contains(&style.as_str()) {
            return Err(BadArguments("invalid interface_style".into()));
        }
        patch.insert("interface_style".into(), Value::String(style.clone()));
    }
    if let Some(ref rows) = parsed.sidebar_rows {
        if !rows.is_empty() {
            patch.insert("sidebar_rows".into(), rows.to_json()?);
        }
    }

    let body = Value::Object(patch).to_string();
    if body.len() > MAX_BODY_BYTES {
        return Err(BadArguments("theme_set payload is too large".into()));
    }
    Ok(Request {
        method: "PATCH",
        route: ROUTE,
        body,
    })
}

fn caller_theme_blocker(permission_mode: Option<&str>) -> Option<ToolOutput> {
    super::daemon_client::caller_requires_full_access(
        permission_mode,
        "theme_update_requires_full_access",
        "Limited agent sessions cannot change UI theme preferences via theme_set.",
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
    let req = build_request(args)?;
    if req.method != "GET" {
        if let Some(blocker) = caller_theme_blocker(caller_permission_mode) {
            return Ok(blocker);
        }
    }
    let result = load_local_api(skill_dir).and_then(|endpoint| {
        loopback_request(
            &endpoint,
            req.method,
            req.route,
            &req.body,
            Instant::now() + TIMEOUT,
        )
        .map_err(|err| match err {
            DaemonError::Unavailable => "ui_theme_unavailable",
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
        io::{Read, Write},
        net::TcpListener,
        path::PathBuf,
        thread,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temp_skill_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "fw-mcp-theme-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn map(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn empty_args_defaults_to_get() {
        let req = build_request(&map(json!({}))).unwrap();
        assert_eq!(req.method, "GET");
        assert_eq!(req.route, "/v1/ui/theme");
        assert!(req.body.is_empty());
    }

    #[test]
    fn set_builds_validated_patch() {
        let req = build_request(&map(json!({
            "theme_preset": "amber-terminal",
            "interface_style": "instrument",
            "sidebar_rows": { "density": "compact", "show_snippet": false }
        })))
        .unwrap();
        assert_eq!(req.method, "PATCH");
        assert_eq!(req.route, "/v1/ui/theme");
        let parsed: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(parsed["theme_preset"], "amber-terminal");
        assert_eq!(parsed["interface_style"], "instrument");
        assert_eq!(parsed["sidebar_rows"]["density"], "compact");
        assert_eq!(parsed["sidebar_rows"]["show_snippet"], false);
    }

    #[test]
    fn reset_sends_reset_flag() {
        let req = build_request(&map(json!({ "action": "reset" }))).unwrap();
        assert_eq!(req.method, "PATCH");
        let parsed: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(parsed["reset"], true);
    }

    #[test]
    fn rejects_invalid_inputs() {
        for bad in [
            json!({ "action": "set" }),
            json!({ "action": "get", "theme_preset": "obsidian" }),
            json!({ "action": "unknown" }),
            json!({ "theme_preset": "INVALID_UPPER" }),
            json!({ "interface_style": "invalid" }),
            json!({ "sidebar_rows": { "density": "huge" } }),
            json!({ "extra_field": 1 }),
        ] {
            assert!(build_request(&map(bad)).is_err());
        }
    }

    #[test]
    fn theme_mutations_refuse_limited_caller_permission_modes_while_get_stays_open() {
        let missing = Path::new("unused-nonexistent-skill-dir");
        let get = map(json!({ "action": "get" }));
        let set = map(json!({ "action": "set", "theme_preset": "forest-calm" }));
        let reset = map(json!({ "action": "reset" }));
        for mode in ["read_only", "supervised", "auto_accept_edits", "auto", "unknown"] {
            for args in [&set, &reset] {
                let out = handle_call_with_permission(missing, args, Some(mode)).unwrap();
                assert!(out.is_error);
                assert_eq!(out.payload["reason"], "theme_update_requires_full_access");
                assert_eq!(out.payload["caller_permission_mode"], mode);
            }
            let get_out = handle_call_with_permission(missing, &get, Some(mode)).unwrap();
            assert_ne!(get_out.payload["reason"], "theme_update_requires_full_access");
        }
        for allowed in [None, Some(""), Some("full_access"), Some(" FULL_ACCESS ")] {
            assert!(caller_theme_blocker(allowed).is_none());
        }
    }

    #[test]
    fn handle_call_roundtrips_with_local_daemon_endpoint() {
        let tmp = temp_skill_dir("roundtrip");
        let daemon_dir = tmp.join("daemon");
        std::fs::create_dir_all(&daemon_dir).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let token = "synthetic-loopback-test-credential";
        std::fs::write(
            daemon_dir.join("local-api.json"),
            json!({
                "http_port": listener.local_addr().unwrap().port(),
                "token": token
            })
            .to_string(),
        )
        .unwrap();
        assert!(load_local_api(&tmp).is_ok());

        let out = thread::scope(|scope| {
            let call = scope.spawn(|| {
                handle_call(
                    &tmp,
                    &map(json!({
                        "theme_preset": "forest-calm",
                        "sidebar_rows": { "density": "compact", "show_snippet": false }
                    })),
                )
                .unwrap()
            });
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + TIMEOUT;
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(err)
                        if err.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(err) => panic!("test daemon did not receive request: {err}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).into_owned();
            assert!(req_text.starts_with("PATCH /v1/ui/theme HTTP/1.1"));
            assert!(req_text.contains(&format!("Authorization: Bearer {token}")));
            let body = json!({
                "ok": true,
                "revision": 3,
                "theme_preset": "forest-calm",
                "interface_style": "glass",
                "sidebar_rows": {
                    "density": "compact",
                    "show_snippet": false,
                    "show_meta": true,
                    "show_badges": true,
                    "show_status_dot": true
                }
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
            call.join().unwrap()
        });
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(!out.is_error);
        assert_eq!(out.payload["ok"], true);
        assert_eq!(out.payload["theme_preset"], "forest-calm");
        assert_eq!(out.payload["sidebar_rows"]["density"], "compact");
    }
}
