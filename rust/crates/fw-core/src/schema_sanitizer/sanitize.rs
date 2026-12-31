//! Outbound schema node rewriting: key aliases, `type` arrays and `required` filtering.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/schema_sanitizer.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use super::key_rename::KeyPlan;
use super::nullable::push_all_of;
use super::walk::{SCHEMA_CHILD_KEYS, SCHEMA_MAP_KEYS};
use super::{MAX_SCHEMA_DEPTH, empty_object_schema};
use serde_json::{Map, Value, json};

const BARE_TYPE_NAMES: [&str; 7] = [
    "object", "string", "number", "integer", "boolean", "array", "null",
];

/// Normalize JSON Schema `type: [...]` arrays into singular `type` or `anyOf` + `nullable`.
/// An `anyOf` already present in `out` is kept and the type union is added under `allOf`.
pub(super) fn normalize_type_array(values: &[Value], out: &mut Map<String, Value>) {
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
        let branches = Value::Array(
            non_null
                .into_iter()
                .map(|t| {
                    if t == "object" {
                        empty_object_schema()
                    } else {
                        json!({ "type": t })
                    }
                })
                .collect(),
        );
        if out.contains_key("anyOf") {
            push_all_of(out, json!({ "anyOf": branches }));
        } else {
            out.insert("anyOf".to_owned(), branches);
        }
    }
    if has_null {
        out.entry("nullable".to_owned())
            .or_insert(Value::Bool(true));
    }
}

pub(super) fn sanitize_node(node: &Value, plan: &KeyPlan, depth: usize) -> Value {
    if depth >= MAX_SCHEMA_DEPTH {
        return node.clone();
    }
    match node {
        Value::String(s) => {
            if BARE_TYPE_NAMES.contains(&s.as_str()) && s != "object" {
                json!({ "type": s })
            } else {
                empty_object_schema()
            }
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| sanitize_node(item, plan, depth + 1))
                .collect(),
        ),
        Value::Object(obj) => sanitize_object_node(obj, plan, depth),
        _ => node.clone(),
    }
}

/// Rewrite a name-keyed map. `rename` applies when the keys are property names.
fn sanitize_entries(
    entries: &Map<String, Value>,
    plan: &KeyPlan,
    depth: usize,
    rename: bool,
) -> Value {
    let mut out = Map::with_capacity(entries.len());
    for (name, value) in entries {
        let name = if rename { plan.alias(name) } else { name };
        out.insert(name.to_owned(), sanitize_node(value, plan, depth + 1));
    }
    Value::Object(out)
}

/// `dependentRequired` / `dependencies`: keys and list entries are property names.
fn sanitize_dependencies(entries: &Map<String, Value>, plan: &KeyPlan, depth: usize) -> Value {
    let mut out = Map::with_capacity(entries.len());
    for (name, value) in entries {
        let value = match value {
            Value::Array(list) => Value::Array(plan.alias_list(list)),
            Value::Object(_) => sanitize_node(value, plan, depth + 1),
            _ => value.clone(),
        };
        out.insert(plan.alias(name).to_owned(), value);
    }
    Value::Object(out)
}

fn sanitize_object_node(obj: &Map<String, Value>, plan: &KeyPlan, depth: usize) -> Value {
    let mut out = Map::with_capacity(obj.len());
    let mut type_array = None;
    for (key, value) in obj {
        let next = match (key.as_str(), value) {
            ("type", Value::Array(types)) => {
                type_array = Some(types);
                continue;
            }
            ("required", Value::Bool(_)) => continue,
            ("required", Value::Array(list)) => Value::Array(plan.alias_list(list)),
            ("$ref", Value::String(reference)) => Value::String(plan.rewrite_ref(reference)),
            ("dependentRequired" | "dependencies", Value::Object(entries)) => {
                sanitize_dependencies(entries, plan, depth)
            }
            ("properties" | "dependentSchemas", Value::Object(entries)) => {
                sanitize_entries(entries, plan, depth, true)
            }
            (name, Value::Object(entries)) if SCHEMA_MAP_KEYS.contains(&name) => {
                sanitize_entries(entries, plan, depth, false)
            }
            ("items" | "additionalProperties", Value::Bool(_)) => value.clone(),
            (name, _) if SCHEMA_CHILD_KEYS.contains(&name) => {
                sanitize_node(value, plan, depth + 1)
            }
            _ => value.clone(),
        };
        out.insert(key.clone(), next);
    }

    lift_boolean_required(obj, plan, &mut out);
    if let Some(types) = type_array {
        normalize_type_array(types, &mut out);
    }
    if out.get("type").and_then(Value::as_str) == Some("object")
        && !out.get("properties").is_some_and(Value::is_object)
    {
        out.insert("properties".to_owned(), Value::Object(Map::new()));
    }
    Value::Object(out)
}

/// Move legacy per-property `"required": true` flags into the parent's `required` list.
fn lift_boolean_required(
    obj: &Map<String, Value>,
    plan: &KeyPlan,
    out: &mut Map<String, Value>,
) {
    let Some(props) = obj.get("properties").and_then(Value::as_object) else {
        return;
    };
    let lifted: Vec<&str> = props
        .iter()
        .filter(|(_, v)| v.get("required").and_then(Value::as_bool) == Some(true))
        .map(|(name, _)| plan.alias(name))
        .collect();
    if lifted.is_empty() {
        return;
    }
    let mut required = out
        .get("required")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for name in lifted {
        if !required.iter().any(|r| r.as_str() == Some(name)) {
            required.push(Value::String(name.to_owned()));
        }
    }
    out.insert("required".to_owned(), Value::Array(required));
}

/// True when some keyword of `node` can supply the property `name`.
fn may_supply(node: &Map<String, Value>, name: &str, depth: usize) -> bool {
    let direct = node
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|props| props.contains_key(name))
        || node.contains_key("$ref")
        || node.contains_key("patternProperties")
        || node
            .get("additionalProperties")
            .is_some_and(|extra| *extra != Value::Bool(false));
    if direct || depth >= MAX_SCHEMA_DEPTH {
        return direct;
    }
    let branches = ["allOf", "anyOf", "oneOf"]
        .iter()
        .filter_map(|key| node.get(*key).and_then(Value::as_array))
        .flatten();
    let conditionals = ["then", "else"].iter().filter_map(|key| node.get(*key));
    let dependents = ["dependentSchemas", "dependencies"]
        .iter()
        .filter_map(|key| node.get(*key).and_then(Value::as_object))
        .flat_map(Map::values);
    branches
        .chain(conditionals)
        .chain(dependents)
        .filter_map(Value::as_object)
        .any(|sub| may_supply(sub, name, depth + 1))
}

/// Drop `required` entries that nothing on the node can supply, omitting empty `"required": []`.
pub(super) fn retain_satisfiable_required(node: &mut Map<String, Value>) {
    let kept: Vec<Value> = node
        .get("required")
        .and_then(Value::as_array)
        .map(|required| {
            required
                .iter()
                .filter(|r| r.as_str().is_some_and(|name| may_supply(node, name, 0)))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if kept.is_empty() {
        node.remove("required");
    } else {
        node.insert("required".to_owned(), Value::Array(kept));
    }
}
