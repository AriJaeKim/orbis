//! Tool JSON Schema sanitization, safe local `$ref` resolution, and deterministic
//! reversible property-key renaming for strict local and cloud LLM backends.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/schema_sanitizer.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

mod json_pointer;
mod key_rename;
mod nullable;
mod sanitize;
mod scope;
mod walk;

pub(crate) use json_pointer::local_ref_target;
pub use json_pointer::{
    MAX_REF_DEPTH, SchemaRefError, resolve_local_schema_ref, resolve_local_schema_ref_checked,
};
pub use key_rename::{
    KeyRenameMap, MAX_PROPERTY_KEY_LEN, is_valid_property_key, rename_property_keys,
    reverse_property_key_map, sanitize_property_key,
};
pub use nullable::strip_nullable_unions;
pub use sanitize::normalize_type_array;
pub(crate) use scope::{ScopeCache, schema_id};
pub use scope::{unrename_tool_args, unrename_tool_args_map, unrename_tool_args_with_root};

use key_rename::KeyPlan;
use sanitize::{retain_satisfiable_required, sanitize_node};
use scope::build_key_rename_map;
use serde_json::{Map, Value, json};
use walk::walk_schemas_mut;

/// Maximum JSON Schema nesting depth walked before stopping fail-closed.
pub const MAX_SCHEMA_DEPTH: usize = 64;
/// Maximum total schema nodes visited during `$ref` / combinator traversal before failing closed.
pub const MAX_SCHEMA_VISITS: usize = 4096;

const REF_FORBIDDEN_SIBLINGS: [&str; 1] = ["default"];
const TOP_LEVEL_FORBIDDEN_KEYS: [&str; 5] = ["allOf", "anyOf", "oneOf", "enum", "not"];
const STRIP_ON_RECOVERY_KEYS: [&str; 2] = ["pattern", "format"];
const SCHEMA_MARKERS: [&str; 4] = ["type", "anyOf", "oneOf", "allOf"];

/// Output of sanitizing a tool parameter schema together with its reversible key map.
#[derive(Debug, Clone, PartialEq)]
pub struct SanitizedSchema {
    pub schema: Value,
    pub key_map: KeyRenameMap,
}

/// Sanitize a tool parameter JSON Schema and produce its reversible [`KeyRenameMap`].
pub fn sanitize_parameter_schema_with_map(params: &Value) -> SanitizedSchema {
    let key_map = build_key_rename_map(params);
    let schema = sanitize_parameter_schema(params);
    SanitizedSchema { schema, key_map }
}

/// Sanitize a tool parameter JSON Schema for strict local and cloud LLM backends.
pub fn sanitize_parameter_schema(params: &Value) -> Value {
    if !params.is_object() {
        return empty_object_schema();
    }
    let plan = KeyPlan::from_document(params);
    let mut top = match sanitize_node(params, &plan, 0) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    enforce_object_root(&mut top);
    let mut top = match strip_nullable_unions(&Value::Object(top), true) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    enforce_object_root(&mut top);
    // Filter while root combinators are still visible, then remove them.
    retain_satisfiable_required(&mut top);
    for key in TOP_LEVEL_FORBIDDEN_KEYS {
        top.remove(key);
    }
    strip_ref_siblings(Value::Object(top))
}

fn enforce_object_root(top: &mut Map<String, Value>) {
    top.insert("type".to_owned(), Value::String("object".to_owned()));
    if !top.get("properties").is_some_and(Value::is_object) {
        top.insert("properties".to_owned(), Value::Object(Map::new()));
    }
    if !top.get("required").is_some_and(Value::is_array) {
        top.insert("required".to_owned(), Value::Array(Vec::new()));
    }
}

/// Sanitize one OpenAI-format tool declaration (`{"type":"function","function":{"parameters":...}}`)
/// and return the sanitized tool together with its reversible [`KeyRenameMap`].
/// Non-function objects without a `"function"` object are returned unchanged with an empty map.
pub fn sanitize_openai_tool_with_map(tool: &Value) -> (Value, KeyRenameMap) {
    let mut out = tool.clone();
    let Some(fn_obj) = out.get_mut("function").and_then(Value::as_object_mut) else {
        return (out, KeyRenameMap::default());
    };
    match fn_obj.get("parameters") {
        Some(params) if params.is_object() => {
            let sanitized = sanitize_parameter_schema_with_map(params);
            fn_obj.insert("parameters".to_owned(), sanitized.schema);
            (out, sanitized.key_map)
        }
        _ => {
            fn_obj.insert("parameters".to_owned(), empty_object_schema());
            (out, KeyRenameMap::default())
        }
    }
}

/// Sanitize one OpenAI-format tool declaration without building a [`KeyRenameMap`].
fn sanitize_openai_tool(tool: &Value) -> Value {
    let mut out = tool.clone();
    let Some(fn_obj) = out.get_mut("function").and_then(Value::as_object_mut) else {
        return out;
    };
    let sanitized = match fn_obj.get("parameters") {
        Some(params) if params.is_object() => sanitize_parameter_schema(params),
        _ => empty_object_schema(),
    };
    fn_obj.insert("parameters".to_owned(), sanitized);
    out
}

/// Sanitize a slice of OpenAI-format tool declarations without mutating the input.
pub fn sanitize_openai_tool_schemas(tools: &[Value]) -> Vec<Value> {
    tools.iter().map(sanitize_openai_tool).collect()
}

fn sanitize_mcp_tool_descriptor_in_place(tool: &mut Value) {
    let Some(obj) = tool.as_object_mut() else {
        return;
    };
    if let Some(schema) = obj.get("inputSchema") {
        let sanitized = sanitize_parameter_schema(schema);
        obj.insert("inputSchema".to_owned(), sanitized);
    }
}

/// Sanitize one MCP tool descriptor (`{"name": ..., "inputSchema": ...}`).
/// Descriptors without an `"inputSchema"` key are returned unchanged.
pub fn sanitize_mcp_tool_descriptor(tool: &Value) -> Value {
    let mut out = tool.clone();
    sanitize_mcp_tool_descriptor_in_place(&mut out);
    out
}

/// Sanitize a batch of MCP tool descriptors in place.
pub fn sanitize_mcp_tool_descriptors(mut tools: Vec<Value>) -> Vec<Value> {
    for tool in &mut tools {
        sanitize_mcp_tool_descriptor_in_place(tool);
    }
    tools
}

fn empty_object_schema() -> Value {
    json!({
        "type": "object",
        "properties": {},
        "required": []
    })
}

fn strip_ref_siblings(mut schema: Value) -> Value {
    walk_schemas_mut(&mut schema, 0, &mut |node, _| {
        if node.contains_key("$ref") {
            for key in REF_FORBIDDEN_SIBLINGS {
                node.remove(key);
            }
        }
    });
    schema
}

/// Reactive recovery: strip `pattern` and `format` keywords from schema nodes in place
/// (e.g. after a llama.cpp grammar-parse failure). Returns the number of removed keywords.
pub fn strip_pattern_and_format(tools: &mut [Value]) -> usize {
    reactive_strip(tools, |node| {
        let is_schema = SCHEMA_MARKERS.iter().any(|m| node.contains_key(*m));
        if !is_schema {
            return 0;
        }
        let mut removed = 0;
        for key in STRIP_ON_RECOVERY_KEYS {
            if node.remove(key).is_some() {
                removed += 1;
            }
        }
        removed
    })
}

/// Reactive recovery: strip `enum` keywords whose string values contain `/` in place.
/// Returns the number of removed `enum` keywords.
pub fn strip_slash_enum(tools: &mut [Value]) -> usize {
    reactive_strip(tools, |node| {
        let has_slash = node
            .get("enum")
            .and_then(Value::as_array)
            .is_some_and(|vals| vals.iter().any(|v| v.as_str().is_some_and(|s| s.contains('/'))));
        if has_slash && node.remove("enum").is_some() {
            1
        } else {
            0
        }
    })
}

fn reactive_strip(
    tools: &mut [Value],
    mut strip_node: impl FnMut(&mut Map<String, Value>) -> usize,
) -> usize {
    let mut stripped = 0;
    let mut visit = |node: &mut Map<String, Value>, _| stripped += strip_node(node);
    for tool in tools {
        let Some(obj) = tool.as_object_mut() else {
            continue;
        };
        if let Some(params) = obj
            .get_mut("function")
            .and_then(Value::as_object_mut)
            .and_then(|f| f.get_mut("parameters"))
            .filter(|v| v.is_object())
        {
            walk_schemas_mut(params, 0, &mut visit);
        } else if obj.get("parameters").is_some_and(Value::is_object) {
            if let Some(params) = obj.get_mut("parameters") {
                walk_schemas_mut(params, 0, &mut visit);
            }
        } else if let Some(params) = obj.get_mut("inputSchema").filter(|v| v.is_object()) {
            walk_schemas_mut(params, 0, &mut visit);
        }
    }
    stripped
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod traversal_tests;
