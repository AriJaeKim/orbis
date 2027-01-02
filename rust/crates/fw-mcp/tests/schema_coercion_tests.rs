//! Integration tests verifying live wiring of `fw_core::schema_sanitizer` and
//! `fw_core::arg_coercion` into `fw-mcp` `tools/list` and `tools/call`.

use crate::tool_payload;
use fw_core::schema_sanitizer::{is_valid_property_key, sanitize_mcp_tool_descriptor};
use fw_mcp::protocol::{McpServer, ServerConfig, ERR_INVALID_PARAMS};
use fw_mcp::tools::{list_tools_with_context, raw_tool_descriptor_with_context};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempSkillDir(PathBuf);

impl TempSkillDir {
    fn new(label: &str) -> Self {
        // `create_dir` fails on an existing path, so nothing planted there is reused or deleted.
        let dir = loop {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos());
            let candidate = std::env::temp_dir().join(format!(
                "fw_mcp_schema_coercion_{}_{label}_{nanos}_{id}",
                std::process::id()
            ));
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => panic!("create temp skill dir: {err}"),
            }
        };
        fs::create_dir(dir.join("daemon")).expect("create daemon dir");
        Self(dir)
    }
}

impl Drop for TempSkillDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rpc(server: &mut McpServer, method: &str, params: Value) -> Value {
    server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params
        }))
        .expect("json-rpc response")
}

fn assert_object_schemas_sanitized(node: &Value) {
    match node {
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("object") {
                assert!(
                    map.get("properties").is_some_and(Value::is_object),
                    "object schema missing properties: {node}"
                );
                if let Some(req) = map.get("required") {
                    assert!(
                        req.as_array().is_some_and(|a| !a.is_empty()),
                        "empty required array must be omitted: {node}"
                    );
                }
            }
            if map.contains_key("$ref") {
                assert!(
                    map.get("default").is_none(),
                    "$ref must not carry sibling default: {node}"
                );
            }
            if let Some(props) = map.get("properties").and_then(Value::as_object) {
                for (key, sub) in props {
                    assert!(
                        is_valid_property_key(key),
                        "property key does not satisfy strict 64-char regex: {key}"
                    );
                    assert_object_schemas_sanitized(sub);
                }
            }
            for (k, v) in map {
                if k != "properties" {
                    assert_object_schemas_sanitized(v);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                assert_object_schemas_sanitized(item);
            }
        }
        _ => {}
    }
}

#[test]
fn tools_list_emits_sanitized_schemas_for_all_registered_tools() {
    let tmp = TempSkillDir::new("list");
    let collab = tmp.0.join("collab.md");
    fs::write(&collab, "").expect("write collab");
    let mut cfg = ServerConfig::eager(tmp.0.clone());
    cfg.collab_file = Some(collab);
    let mut server = McpServer::new(cfg);

    let resp = rpc(&mut server, "tools/list", json!({}));
    let tools = resp["result"]["tools"].as_array().expect("tools array");
    assert!(!tools.is_empty());
    for tool in tools {
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object", "tool={}", tool["name"]);
        assert_object_schemas_sanitized(schema);
    }
}

#[test]
fn tools_call_coerces_stringified_booleans_and_integers_but_rejects_invalid_values() {
    let tmp = TempSkillDir::new("call");
    let queue = tmp.0.join("queue.md");
    fs::write(
        &queue,
        "# To-Do\n- **Item A** | owner: N | updated: 2026-11-19 00:00 UTC\n\n# Done\n- **Item B** | owner: N | updated: 2026-11-19 00:00 UTC\n",
    )
    .expect("write queue");
    let mut cfg = ServerConfig::eager(tmp.0.clone());
    cfg.queue_file = Some(queue);
    cfg.fixed_now = Some(1_795_155_900.0);
    let mut server = McpServer::new(cfg);

    // Stringified boolean & integer are safely coerced to native JSON types before tool dispatch.
    let coerced = rpc(
        &mut server,
        "tools/call",
        json!({
            "name": "queue_status",
            "arguments": {
                "format": "full",
                "stale_min": "60",
                "include_done": "true"
            }
        }),
    );
    assert!(
        coerced.get("error").is_none(),
        "coerced call must succeed: {coerced}"
    );
    assert_eq!(coerced["result"]["isError"], false);
    let text = coerced["result"]["content"][0]["text"]
        .as_str()
        .expect("text content");
    assert!(
        text.contains("Item B"),
        "coerced include_done=\"true\" must include Done item B: {text}"
    );
    let payload = tool_payload(&coerced["result"]);
    let items = payload["items"]
        .as_array()
        .expect("items array");
    assert!(
        items.iter().any(|item| item["title"] == "Item B"),
        "full items must contain Item B: {items:?}"
    );

    // Coerced include_done="false" must omit Done items, proving boolean coercion actually applied.
    let without_done = rpc(
        &mut server,
        "tools/call",
        json!({
            "name": "queue_status",
            "arguments": {
                "format": "full",
                "stale_min": "60",
                "include_done": "false"
            }
        }),
    );
    assert_eq!(without_done["result"]["isError"], false);
    let payload = tool_payload(&without_done["result"]);
    let items_no_done = payload["items"]
        .as_array()
        .expect("items array");
    assert!(
        !items_no_done.iter().any(|item| item["title"] == "Item B"),
        "include_done=\"false\" must exclude Item B: {items_no_done:?}"
    );

    // Invalid boolean ("yes") and overflowing integer are NOT corrupted and still rejected.
    let bad_bool = rpc(
        &mut server,
        "tools/call",
        json!({
            "name": "queue_status",
            "arguments": { "include_done": "yes" }
        }),
    );
    assert_eq!(bad_bool["error"]["code"], ERR_INVALID_PARAMS);

    let bad_overflow = rpc(
        &mut server,
        "tools/call",
        json!({
            "name": "queue_status",
            "arguments": { "stale_min": "999999999999999999999999999999" }
        }),
    );
    assert_eq!(bad_overflow["error"]["code"], ERR_INVALID_PARAMS);
}

#[test]
fn schedule_task_strips_top_level_oneof_for_llm_compat_and_enforces_modes() {
    let tmp = TempSkillDir::new("schedule_oneof");
    let mut server = McpServer::new(ServerConfig::eager(tmp.0.clone()));

    let resp = rpc(&mut server, "tools/list", json!({}));
    let tools = resp["result"]["tools"].as_array().expect("tools array");
    let schedule = tools
        .iter()
        .find(|t| t["name"] == "schedule_task")
        .expect("schedule_task descriptor");
    assert!(
        schedule["inputSchema"].get("oneOf").is_none(),
        "top-level oneOf must be stripped for LLM provider compatibility"
    );
    let desc = schedule["description"].as_str().expect("description");
    assert!(desc.contains("four mutually exclusive modes"));
    assert!(desc.contains("schedule_id"));
    assert!(desc.contains("reset_compute=true"));
    assert!(desc.contains("run_now=true"));

    // Raw descriptor retains the 4-mode `oneOf` contract before sanitization.
    let raw = raw_tool_descriptor_with_context("schedule_task", &tmp.0, None, None)
        .expect("raw schedule_task descriptor");
    assert_eq!(raw["inputSchema"]["oneOf"].as_array().map(Vec::len), Some(4));

    // Runtime validation still rejects mixed/invalid mode combinations cleanly.
    let bad_mode = rpc(
        &mut server,
        "tools/call",
        json!({
            "name": "schedule_task",
            "arguments": {
                "schedule_id": "sch-1",
                "reset_compute": "true",
                "name": "extra-field"
            }
        }),
    );
    assert_eq!(bad_mode["error"]["code"], ERR_INVALID_PARAMS);
}

#[test]
fn raw_tool_descriptor_lookup_matches_full_catalog_after_sanitization() {
    let tmp = TempSkillDir::new("raw_parity");
    let collab = tmp.0.join("collab.md");
    fs::write(&collab, "").expect("write collab");
    let listed = list_tools_with_context(&tmp.0, Some(&collab), Some("N"));
    assert!(!listed.is_empty());
    for tool in &listed {
        let name = tool["name"].as_str().expect("tool name");
        let raw = raw_tool_descriptor_with_context(name, &tmp.0, Some(&collab), Some("N"))
            .unwrap_or_else(|| panic!("missing raw descriptor for {name}"));
        assert_eq!(
            sanitize_mcp_tool_descriptor(&raw),
            *tool,
            "sanitized raw descriptor must match tools/list for {name}"
        );
    }
    assert!(raw_tool_descriptor_with_context("nonexistent_tool", &tmp.0, None, None).is_none());
}

#[test]
fn disabled_tools_have_no_raw_descriptor() {
    let names_with = |enabled: bool| {
        let tmp = TempSkillDir::new("gating");
        let config = json!({
            "mcp_manager": {"mcp_tool": enabled},
            "dispatch_gate": {"mcp_tool": enabled},
            "pr_watch": {"enabled": enabled}
        });
        fs::write(tmp.0.join("config.json"), config.to_string()).expect("write config");
        let names: Vec<String> = list_tools_with_context(&tmp.0, None, None)
            .iter()
            .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
            .collect();
        (tmp, names)
    };
    let (on_dir, on) = names_with(true);
    let (off_dir, off) = names_with(false);
    let gated: Vec<&String> = on.iter().filter(|name| !off.contains(name)).collect();
    assert!(gated.iter().any(|name| *name == "mcp_server_update"), "{gated:?}");
    assert!(gated.iter().any(|name| *name == "team_gate"), "{gated:?}");
    assert!(gated.len() > 2, "no PR tool was gated: {gated:?}");
    for name in gated {
        assert!(raw_tool_descriptor_with_context(name, &on_dir.0, None, None).is_some());
        assert!(raw_tool_descriptor_with_context(name, &off_dir.0, None, None).is_none());
    }
    // Collab tools need a collab file.
    assert!(raw_tool_descriptor_with_context("collab_post", &on_dir.0, None, None).is_none());
}
