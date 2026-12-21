//! Tool JSON Schema sanitization, safe local `$ref` resolution, and deterministic
//! reversible property-key renaming for strict local and cloud LLM backends.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/schema_sanitizer.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

mod json_pointer;
mod key_rename;

pub(crate) use json_pointer::canonical_local_ref_pointer;
pub use json_pointer::{
    MAX_REF_DEPTH, SchemaRefError, resolve_local_schema_ref, resolve_local_schema_ref_checked,
};
pub use key_rename::{
    KeyRenameMap, MAX_PROPERTY_KEY_LEN, is_valid_property_key, rename_property_keys,
    reverse_property_key_map, sanitize_property_key, unrename_tool_args, unrename_tool_args_map,
    unrename_tool_args_with_root,
};

use key_rename::build_key_rename_map;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

/// Maximum JSON Schema nesting depth walked before stopping fail-closed.
pub const MAX_SCHEMA_DEPTH: usize = 64;
/// Maximum total schema nodes visited during `$ref` / combinator traversal before failing closed.
pub const MAX_SCHEMA_VISITS: usize = 4096;

const UNION_KEYS: [&str; 2] = ["anyOf", "oneOf"];
const UNION_META_KEYS: [&str; 4] = ["title", "description", "default", "examples"];
const LITERAL_VALUE_KEYS: [&str; 4] = ["enum", "examples", "default", "const"];
const REF_FORBIDDEN_SIBLINGS: [&str; 1] = ["default"];
const TOP_LEVEL_FORBIDDEN_KEYS: [&str; 5] = ["allOf", "anyOf", "oneOf", "enum", "not"];
const BARE_TYPE_NAMES: [&str; 7] = [
    "object", "string", "number", "integer", "boolean", "array", "null",
];
const NON_SCHEMA_LIST_KEYS: [&str; 4] = ["required", "enum", "examples", "dependentRequired"];
const SCHEMA_MAP_KEYS: [&str; 5] = [
    "properties",
    "$defs",
    "definitions",
    "patternProperties",
    "dependentSchemas",
];
const SCHEMA_CHILD_KEYS: [&str; 15] = [
    "items",
    "additionalItems",
    "additionalProperties",
    "unevaluatedItems",
    "unevaluatedProperties",
    "contains",
    "propertyNames",
    "not",
    "if",
    "then",
    "else",
    "anyOf",
    "oneOf",
    "allOf",
    "prefixItems",
];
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
    let key_map = build_key_rename_map(params, params);
    let schema = sanitize_parameter_schema(params);
    SanitizedSchema { schema, key_map }
}

/// Sanitize a tool parameter JSON Schema for strict local and cloud LLM backends.
pub fn sanitize_parameter_schema(params: &Value) -> Value {
    if !params.is_object() {
        return empty_object_schema();
    }
    let sanitized = sanitize_node(params, 0);
    let mut top = match sanitized {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    top.insert("type".to_owned(), Value::String("object".to_owned()));
    if !top.get("properties").is_some_and(Value::is_object) {
        top.insert("properties".to_owned(), Value::Object(Map::new()));
    }
    if !top.get("required").is_some_and(Value::is_array) {
        top.insert("required".to_owned(), Value::Array(Vec::new()));
    }
    let collapsed = strip_nullable_unions(&Value::Object(top), true);
    let stripped_top = strip_top_level_combinators(collapsed);
    strip_ref_siblings(&stripped_top, 0)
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

/// Normalize JSON Schema `type: [...]` arrays into singular `type` or `anyOf` + `nullable`.
pub fn normalize_type_array(values: &[Value], out: &mut Map<String, Value>) {
    let has_null = values.iter().any(|v| v.as_str() == Some("null"));
    let non_null: Vec<&str> = values
        .iter()
        .filter_map(Value::as_str)
        .filter(|&t| t != "null")
        .collect();
    if non_null.is_empty() {
        out.insert(
            "type".to_owned(),
            Value::String(if has_null { "null" } else { "object" }.to_owned()),
        );
        return;
    }
    if non_null.len() == 1 {
        out.insert("type".to_owned(), Value::String(non_null[0].to_owned()));
    } else {
        out.insert(
            "anyOf".to_owned(),
            Value::Array(
                non_null
                    .into_iter()
                    .map(|t| json!({ "type": t }))
                    .collect(),
            ),
        );
    }
    if has_null {
        out.entry("nullable".to_owned())
            .or_insert(Value::Bool(true));
    }
}

fn sanitize_node(node: &Value, depth: usize) -> Value {
    if depth >= MAX_SCHEMA_DEPTH {
        return node.clone();
    }
    match node {
        Value::String(s) => {
            if BARE_TYPE_NAMES.contains(&s.as_str()) {
                if s == "object" {
                    empty_object_schema()
                } else {
                    json!({ "type": s })
                }
            } else {
                empty_object_schema()
            }
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| sanitize_node(item, depth + 1))
                .collect(),
        ),
        Value::Object(obj) => sanitize_object_node(obj, depth),
        _ => node.clone(),
    }
}

fn sanitize_object_node(obj: &Map<String, Value>, depth: usize) -> Value {
    let props_in = obj.get("properties").and_then(Value::as_object);
    let prop_renames = props_in.map(rename_property_keys).unwrap_or_default();
    let mut out = Map::with_capacity(obj.len());

    for (key, value) in obj {
        if key == "type"
            && let Some(types) = value.as_array()
        {
            normalize_type_array(types, &mut out);
        } else if SCHEMA_MAP_KEYS.contains(&key.as_str())
            && let Some(map) = value.as_object()
        {
            let mut next_map = Map::with_capacity(map.len());
            for (k, v) in map {
                let target_key = if key == "properties" {
                    prop_renames.get(k).cloned().unwrap_or_else(|| k.clone())
                } else {
                    k.clone()
                };
                next_map.insert(target_key, sanitize_node(v, depth + 1));
            }
            out.insert(key.clone(), Value::Object(next_map));
        } else if key == "dependencies"
            && let Some(map) = value.as_object()
        {
            let mut next_map = Map::with_capacity(map.len());
            for (k, v) in map {
                let next_v = if v.is_object() {
                    sanitize_node(v, depth + 1)
                } else {
                    v.clone()
                };
                next_map.insert(k.clone(), next_v);
            }
            out.insert(key.clone(), Value::Object(next_map));
        } else if matches!(key.as_str(), "items" | "additionalProperties") {
            let next_v = if value.is_boolean() {
                value.clone()
            } else {
                sanitize_node(value, depth + 1)
            };
            out.insert(key.clone(), next_v);
        } else if NON_SCHEMA_LIST_KEYS.contains(&key.as_str()) {
            if key == "required" && value.is_boolean() {
                continue;
            }
            if key == "required"
                && !prop_renames.is_empty()
                && let Some(req_list) = value.as_array()
            {
                let remapped = req_list
                    .iter()
                    .map(|item| match item.as_str() {
                        Some(r) => Value::String(
                            prop_renames.get(r).cloned().unwrap_or_else(|| r.to_owned()),
                        ),
                        None => item.clone(),
                    })
                    .collect();
                out.insert(key.clone(), Value::Array(remapped));
            } else {
                out.insert(key.clone(), value.clone());
            }
        } else if SCHEMA_CHILD_KEYS.contains(&key.as_str()) {
            out.insert(key.clone(), sanitize_node(value, depth + 1));
        } else {
            out.insert(key.clone(), value.clone());
        }
    }

    if let Some(props) = props_in {
        let lifted: Vec<String> = props
            .iter()
            .filter_map(|(k, v)| {
                v.as_object()
                    .and_then(|m| m.get("required"))
                    .and_then(Value::as_bool)
                    .filter(|&is_req| is_req)
                    .map(|_| prop_renames.get(k).cloned().unwrap_or_else(|| k.clone()))
            })
            .collect();
        if !lifted.is_empty() {
            let mut required: Vec<Value> = out
                .get("required")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for key in lifted {
                if !required.iter().any(|r| r.as_str() == Some(key.as_str())) {
                    required.push(Value::String(key));
                }
            }
            out.insert("required".to_owned(), Value::Array(required));
        }
    }

    if out.get("type").and_then(Value::as_str) == Some("object") {
        if !out.get("properties").is_some_and(Value::is_object) {
            out.insert("properties".to_owned(), Value::Object(Map::new()));
        }
        let valid_props: HashSet<String> = out
            .get("properties")
            .and_then(Value::as_object)
            .map(|p| p.keys().cloned().collect())
            .unwrap_or_default();
        let filtered = out
            .get("required")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter(|r| valid_props.contains(*r))
                    .map(|r| Value::String(r.to_owned()))
                    .collect()
            })
            .unwrap_or_default();
        out.insert("required".to_owned(), Value::Array(filtered));
    }

    Value::Object(out)
}

fn is_null_branch(item: &Value) -> bool {
    item.as_object()
        .and_then(|m| m.get("type"))
        .and_then(Value::as_str)
        == Some("null")
}

fn carry_union_meta(
    outer: &Map<String, Value>,
    replacement: &mut Map<String, Value>,
    skip_default_on_ref: bool,
) {
    for meta_key in UNION_META_KEYS {
        if let Some(val) = outer.get(meta_key) {
            let blocked =
                skip_default_on_ref && meta_key == "default" && replacement.contains_key("$ref");
            if !blocked && !replacement.contains_key(meta_key) {
                replacement.insert(meta_key.to_owned(), val.clone());
            }
        }
    }
}

/// Collapse `anyOf`/`oneOf` nullable unions with a single non-null branch.
pub fn strip_nullable_unions(schema: &Value, keep_nullable_hint: bool) -> Value {
    strip_nullable_unions_depth(schema, keep_nullable_hint, 0)
}

fn strip_nullable_unions_depth(schema: &Value, keep_nullable_hint: bool, depth: usize) -> Value {
    if depth >= MAX_SCHEMA_DEPTH {
        return schema.clone();
    }
    match schema {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| strip_nullable_unions_depth(item, keep_nullable_hint, depth + 1))
                .collect(),
        ),
        Value::Object(obj) => {
            let mut stripped = Map::with_capacity(obj.len());
            for (k, v) in obj {
                let next_v = if LITERAL_VALUE_KEYS.contains(&k.as_str()) {
                    v.clone()
                } else {
                    strip_nullable_unions_depth(v, keep_nullable_hint, depth + 1)
                };
                stripped.insert(k.clone(), next_v);
            }
            collapse_nullable_union_obj(stripped, keep_nullable_hint, depth)
        }
        _ => schema.clone(),
    }
}

fn collapse_nullable_union_obj(
    stripped: Map<String, Value>,
    keep_nullable_hint: bool,
    depth: usize,
) -> Value {
    if depth >= MAX_SCHEMA_DEPTH {
        return Value::Object(stripped);
    }
    for key in UNION_KEYS {
        if let Some(variants) = stripped.get(key).and_then(Value::as_array) {
            let non_null: Vec<&Value> = variants.iter().filter(|v| !is_null_branch(v)).collect();
            if non_null.len() == 1 && non_null.len() != variants.len() {
                let mut replacement = non_null[0]
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                if keep_nullable_hint {
                    replacement
                        .entry("nullable".to_owned())
                        .or_insert(Value::Bool(true));
                }
                carry_union_meta(&stripped, &mut replacement, true);
                return strip_nullable_unions_depth(
                    &Value::Object(replacement),
                    keep_nullable_hint,
                    depth + 1,
                );
            }
        }
    }
    Value::Object(stripped)
}

fn strip_top_level_combinators(params: Value) -> Value {
    let Value::Object(mut obj) = params else {
        return params;
    };
    for key in TOP_LEVEL_FORBIDDEN_KEYS {
        obj.remove(key);
    }
    Value::Object(obj)
}

fn strip_ref_siblings(node: &Value, depth: usize) -> Value {
    if depth >= MAX_SCHEMA_DEPTH {
        return node.clone();
    }
    match node {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| strip_ref_siblings(item, depth + 1))
                .collect(),
        ),
        Value::Object(obj) => {
            let mut out = Map::with_capacity(obj.len());
            let has_ref = obj.contains_key("$ref");
            for (k, v) in obj {
                if has_ref && REF_FORBIDDEN_SIBLINGS.contains(&k.as_str()) {
                    continue;
                }
                let next_v = if LITERAL_VALUE_KEYS.contains(&k.as_str()) {
                    v.clone()
                } else {
                    strip_ref_siblings(v, depth + 1)
                };
                out.insert(k.clone(), next_v);
            }
            Value::Object(out)
        }
        _ => node.clone(),
    }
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
            stripped += walk_objects_mut(params, 0, &mut strip_node);
        } else if obj.get("parameters").is_some_and(Value::is_object) {
            if let Some(params) = obj.get_mut("parameters") {
                stripped += walk_objects_mut(params, 0, &mut strip_node);
            }
        } else if let Some(params) = obj.get_mut("inputSchema").filter(|v| v.is_object()) {
            stripped += walk_objects_mut(params, 0, &mut strip_node);
        }
    }
    stripped
}

fn walk_objects_mut(
    node: &mut Value,
    depth: usize,
    strip_node: &mut impl FnMut(&mut Map<String, Value>) -> usize,
) -> usize {
    if depth >= MAX_SCHEMA_DEPTH {
        return 0;
    }
    match node {
        Value::Object(map) => {
            let mut count = strip_node(map);
            for (k, value) in map.iter_mut() {
                if LITERAL_VALUE_KEYS.contains(&k.as_str()) {
                    continue;
                }
                count += walk_objects_mut(value, depth + 1, strip_node);
            }
            count
        }
        Value::Array(items) => items
            .iter_mut()
            .map(|item| walk_objects_mut(item, depth + 1, strip_node))
            .sum(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests;
