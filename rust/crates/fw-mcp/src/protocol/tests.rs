//! Protocol-level unit tests verifying raw-schema lookup on `tools/call` vs sanitized
//! descriptors on `tools/list`.

use super::*;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

static PROTO_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_skill_dir(label: &str) -> PathBuf {
    let id = PROTO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "fw_mcp_protocol_unit_{}_{}_{}",
        std::process::id(),
        label,
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp skill dir");
    dir
}

fn echo_args_handler(args: &Map<String, Value>) -> Result<ToolOutput, BadArguments> {
    Ok(ToolOutput {
        payload: Value::Object(args.clone()),
        is_error: false,
    })
}

#[test]
fn tools_list_sanitizes_dotted_keys_and_tools_call_unrenames_via_raw_schema() {
    let dir = temp_skill_dir("dotted_unrename");
    let mut server = McpServer::new(ServerConfig::new(dir.clone()));
    server.register_test_tool(
        json!({
            "name": "dotted_echo",
            "description": "Test tool with dotted schema keys.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "foo.bar": { "type": "integer" },
                    "nested.cfg": {
                        "type": "object",
                        "properties": {
                            "enable.flag": { "type": "boolean" }
                        }
                    }
                },
                "required": ["foo.bar"]
            }
        }),
        echo_args_handler,
    );

    // 1. tools/list must expose sanitized keys (`foo_bar`, `nested_cfg`, `enable_flag`).
    let list_resp = server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": {}
        }))
        .expect("list response");
    let tools = list_resp["result"]["tools"].as_array().expect("tools array");
    let listed = tools
        .iter()
        .find(|t| t["name"] == "dotted_echo")
        .expect("dotted_echo listed");
    let listed_props = listed["inputSchema"]["properties"]
        .as_object()
        .expect("properties");
    assert!(listed_props.contains_key("foo_bar"));
    assert!(!listed_props.contains_key("foo.bar"));
    assert!(listed_props.contains_key("nested_cfg"));
    assert!(
        listed_props["nested_cfg"]["properties"]
            .as_object()
            .expect("nested props")
            .contains_key("enable_flag")
    );
    assert_eq!(listed["inputSchema"]["required"], json!(["foo_bar"]));

    // 2. tools/call using sanitized keys + stringified values must unrename via the raw schema
    //    AND coerce stringified scalars/JSON objects before dispatch.
    let call_resp = server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "dotted_echo",
                "arguments": {
                    "foo_bar": "42",
                    "nested_cfg": "{\"enable_flag\": true}"
                }
            }
        }))
        .expect("call response");
    assert!(
        call_resp.get("error").is_none(),
        "call must succeed: {call_resp}"
    );
    let received = &call_resp["result"]["structuredContent"];
    assert_eq!(received["foo.bar"], json!(42));
    assert!(received.get("foo_bar").is_none());
    assert_eq!(received["nested.cfg"]["enable.flag"], json!(true));
    assert!(received.get("nested_cfg").is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tools_call_rejects_nul_revealed_by_argument_coercion() {
    let dir = temp_skill_dir("coerced_nul");
    let mut server = McpServer::new(ServerConfig::new(dir.clone()));
    server.register_test_tool(
        json!({
            "name": "nul_echo",
            "description": "Test tool taking an object argument.",
            "inputSchema": {
                "type": "object",
                "properties": { "cfg": { "type": "object" }, "list": { "type": "array" } }
            }
        }),
        echo_args_handler,
    );

    // The wire strings are NUL-free: the escape only becomes a NUL once parsed.
    for arguments in [
        json!({ "cfg": "{\"v\": \"a\\u0000b\"}" }),
        json!({ "cfg": "{\"a\\u0000b\": 1}" }),
        json!({ "list": "[[\"\\u0000\"]]" }),
    ] {
        let response = server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "nul_echo", "arguments": arguments }
            }))
            .expect("call response");
        assert_eq!(response["error"]["code"], json!(ERR_INVALID_PARAMS), "{response}");
        assert!(response.get("result").is_none());
    }

    let _ = fs::remove_dir_all(&dir);
}
