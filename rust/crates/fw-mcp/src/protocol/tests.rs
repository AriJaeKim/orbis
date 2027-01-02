//! Protocol-level unit tests verifying raw-schema lookup on `tools/call` vs sanitized
//! descriptors on `tools/list`.

use super::*;
use crate::strict_json::encode_frame;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static PROTO_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_skill_dir(label: &str) -> PathBuf {
    // `create_dir` fails on an existing path, so nothing planted there is reused or deleted.
    let dir = loop {
        let id = PROTO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let candidate = std::env::temp_dir().join(format!(
            "fw_mcp_protocol_unit_{}_{label}_{nanos}_{id}",
            std::process::id()
        ));
        match fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => panic!("create temp skill dir: {err}"),
        }
    };
    dir
}

fn echo_args_handler(args: &Map<String, Value>) -> Result<ToolOutput, BadArguments> {
    Ok(ToolOutput {
        payload: Value::Object(args.clone()),
        is_error: false,
    })
}

#[test]
fn trace_context_metadata_reaches_mcp_outbound_headers() {
    use fw_core::trace_context::{TraceContext, current, mcp_headers};
    let mut server = McpServer::new(ServerConfig::eager(PathBuf::new()));
    server.register_test_tool(
        json!({"name":"trace_echo","description":"Echo trace headers",
            "inputSchema":{"type":"object","properties":{}}}),
        |_| Ok(ToolOutput { payload: json!({"headers":mcp_headers()}), is_error:false }),
    );
    let parent = TraceContext::root().traceparent();
    let response = server.handle_value(json!({
        "jsonrpc":"2.0", "id":1, "method":"tools/call",
        "params":{"name":"trace_echo","arguments":{},
            "_meta":{"traceparent":parent,"tracestate":"vendor=123"}}
    })).unwrap();
    let payload: Value = serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let headers = payload["headers"].as_str().unwrap();
    let child = TraceContext::from_headers(headers.as_bytes()).unwrap();
    assert_eq!(child.tracestate(), "vendor=123");
    assert_eq!(child.traceparent()[3..35], parent[3..35]);
    assert_ne!(child.traceparent()[36..52], parent[36..52]);
    assert!(current().is_none());
}

#[test]
fn tools_list_sanitizes_dotted_keys_and_tools_call_unrenames_via_raw_schema() {
    let dir = temp_skill_dir("dotted_unrename");
    let mut server = McpServer::new(ServerConfig::eager(dir.clone()));
    server.register_test_tool(
        json!({
            "name": "dotted_echo",
            "description": "Test tool with dotted schema keys.",
            "outputSchema": {"type": "object"},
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
    assert_eq!(call_resp["result"]["content"][0]["text"], received.to_string());
    assert_eq!(received["foo.bar"], json!(42));
    assert!(received.get("foo_bar").is_none());
    assert_eq!(received["nested.cfg"]["enable.flag"], json!(true));
    assert!(received.get("nested_cfg").is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tools_call_rejects_nul_revealed_by_argument_coercion() {
    let dir = temp_skill_dir("coerced_nul");
    let mut server = McpServer::new(ServerConfig::eager(dir.clone()));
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

#[test]
fn a_large_answer_is_cut_to_fit_a_small_output_frame() {
    const FRAME: usize = 65_536;
    let mut config = ServerConfig::eager(PathBuf::new());
    config.max_output_bytes = FRAME;
    let mut server = McpServer::new(config);
    server.register_test_tool(
        json!({"name":"large","description":"Large quoted answer",
            "inputSchema":{"type":"object","properties":{}}}),
        // Under the default text cap. Every quote doubles again in the text copy.
        |_| Ok(ToolOutput { payload: json!({"available":true, "text":"\"".repeat(40_000)}), is_error:false }),
    );
    let response = server.handle_value(json!({
        "jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":"large","arguments":{}}
    })).unwrap();
    assert!(response["result"].get("structuredContent").is_none());
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.ends_with(crate::compact::TRUNCATION_MARKER));
    crate::strict_json::encode_frame(&response, FRAME).expect("the answer fits the frame");
}

#[test]
fn text_only_budget_fits_a_payload_that_dual_output_must_cut() {
    const FRAME: usize = 1024;
    let request = json!({
        "jsonrpc": "2.0", "id": "quoted\"id", "method": "tools/call",
        "params": {"name": "echo", "arguments": {"value": "\"".repeat(180)}}
    });
    for dual in [false, true] {
        let mut config = ServerConfig::eager(PathBuf::new());
        config.max_output_bytes = FRAME;
        config.compact.dual_output = dual;
        let mut server = McpServer::new(config);
        server.register_test_tool(
            json!({"name": "echo", "inputSchema": {"type": "object"}}),
            echo_args_handler,
        );
        let response = server.handle_value(request.clone()).unwrap();
        crate::strict_json::encode_frame(&response, FRAME).expect("fits including id and newline");
        let result = &response["result"];
        let text = result["content"][0]["text"].as_str().unwrap();
        if dual {
            assert!(text.ends_with(crate::compact::TRUNCATION_MARKER));
            assert_eq!(result["structuredContent"]["truncated"], true);
        } else {
            assert_eq!(text, request["params"]["arguments"].to_string());
            assert!(result.get("structuredContent").is_none());
        }
    }
}

#[test]
fn discovery_accounts_for_escaped_ids_and_reports_omissions_in_both_outputs() {
    for dual in [false, true] {
        let mut config = ServerConfig::new(PathBuf::new());
        config.compact.dual_output = dual;
        let mut server = McpServer::new(config);
        for n in 0..14 {
            server.register_test_tool(
                json!({"name":format!("quasar_{n}"), "description":"quoted\"\\\n".repeat(500),
                    "inputSchema":{"type":"object","properties":{}}}),
                echo_args_handler,
            );
        }
        let response = server
            .handle_value(json!({
                "jsonrpc":"2.0", "id":"\"".repeat(4000), "method":"tools/call",
                "params":{"name":"tool_search","arguments":{"query":"quasar","detail":"full"}}
            }))
            .unwrap();
        encode_frame(&response, INLINE_TOOL_FRAME_BYTES).unwrap();
        let result = &response["result"];
        let payload: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        let tools = payload["tools"].as_array().unwrap();
        assert!(!tools.is_empty() && tools.len() <= 10);
        assert_eq!(payload["omitted_count"], 14 - tools.len());
        assert_eq!(payload["schema_omitted"], true);
        assert!(tools[0].get("inputSchema").is_none());
        if dual {
            assert_eq!(result["structuredContent"], payload);
        }
    }
}

#[test]
fn deferred_pages_fit_the_wire_budget_and_resume_at_the_first_omitted_tool() {
    let mut config = ServerConfig::new(PathBuf::new());
    config.exposure_mode = ToolExposureMode::Deferred;
    let mut server = McpServer::new(config);
    let mut expected = Vec::new();
    for n in 0..12 {
        let name = format!("nebula_{n}");
        server.register_test_tool(
            json!({"name":name, "description":"quoted\"\\\n".repeat(180),
                "inputSchema":{"type":"object","properties":{}}}),
            echo_args_handler,
        );
        let args = json!({"query":name});
        server.search_tools(json!(1), args.as_object().unwrap());
        expected.push(name);
    }
    let mut cursor = None;
    let mut seen = Vec::new();
    let mut count = 0;
    loop {
        let page = server.deferred_tool_page(json!("\"".repeat(500)), cursor.as_ref());
        encode_frame(&page, INLINE_TOOL_FRAME_BYTES).unwrap();
        let entries = page["result"]["tools"].as_array().unwrap();
        assert!(!entries.is_empty());
        count += entries.len();
        seen.extend(
            entries
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_string())
                .filter(|name| name.starts_with("nebula_")),
        );
        cursor = page["result"].get("nextCursor").cloned();
        let Some(next) = &cursor else { break };
        assert_eq!(next, &json!(count.to_string()));
    }
    assert_eq!(seen, expected);
}
