//! Integration tests verifying live wiring of `fw_core::schema_sanitizer` and
//! `fw_core::arg_coercion` into `fw-mcp` `tools/list` and `tools/call`.

use fw_core::schema_sanitizer::is_valid_property_key;
use fw_mcp::protocol::{McpServer, ServerConfig, ERR_INVALID_PARAMS};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempSkillDir(PathBuf);

impl TempSkillDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "fw_mcp_schema_coercion_{}_{}_{}",
            std::process::id(),
            label,
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("daemon")).expect("create temp skill dir");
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
                assert!(
                    map.get("required").is_some_and(Value::is_array),
                    "object schema missing required list: {node}"
                );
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
    let mut cfg = ServerConfig::new(tmp.0.clone());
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
        "# Work Queue\n\n## To-Do\n- [ ] Item A\n\n## Done\n- [x] Item B\n",
    )
    .expect("write queue");
    let mut cfg = ServerConfig::new(tmp.0.clone());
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
