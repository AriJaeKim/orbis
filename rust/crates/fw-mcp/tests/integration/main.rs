use serde_json::Value;

/// Decode a complete result from a tool without an output schema.
fn tool_payload(result: &Value) -> Value {
    assert!(result.get("structuredContent").is_none());
    let text = result["content"][0]["text"].as_str().expect("tool result text");
    serde_json::from_str(text).expect("complete JSON payload")
}

#[path = "../args_adversarial.rs"]
mod args_adversarial;

#[path = "../collab_tools_tests.rs"]
mod collab_tools_tests;

#[path = "../compact_tests.rs"]
mod compact_tests;

#[path = "../mcp_tests.rs"]
mod mcp_tests;

#[path = "../mcp1_regressions.rs"]
mod mcp1_regressions;

#[path = "../orchestration_tools_tests.rs"]
mod orchestration_tools_tests;

#[path = "../rag_search_tests.rs"]
mod rag_search_tests;

#[path = "../schema_coercion_tests.rs"]
mod schema_coercion_tests;

#[path = "../tool_catalog_golden.rs"]
mod tool_catalog_golden;
