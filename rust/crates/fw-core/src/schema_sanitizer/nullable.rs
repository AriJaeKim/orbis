//! Nullable `anyOf`/`oneOf` collapse that keeps the outer node's sibling keywords.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/schema_sanitizer.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use super::MAX_SCHEMA_DEPTH;
use super::walk::walk_schemas_mut;
use serde_json::{Map, Value};

const UNION_KEYS: [&str; 2] = ["anyOf", "oneOf"];
/// Object-valued keywords whose entries are merged rather than replaced.
const MERGED_MAP_KEYS: [&str; 6] = [
    "properties",
    "$defs",
    "definitions",
    "patternProperties",
    "dependentSchemas",
    "dependentRequired",
];
/// Array-valued keywords whose entries are concatenated without duplicates.
const MERGED_LIST_KEYS: [&str; 2] = ["required", "allOf"];

/// Collapse `anyOf`/`oneOf` nullable unions with a single non-null branch. Keywords next to
/// the union (`type`, `properties`, `required`, `$defs`, `enum`, ...) are kept.
pub fn strip_nullable_unions(schema: &Value, keep_nullable_hint: bool) -> Value {
    let mut out = schema.clone();
    walk_schemas_mut(&mut out, 0, &mut |node, depth| {
        collapse(node, keep_nullable_hint, depth);
    });
    out
}

fn is_null_branch(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("null")
}

/// The only non-null branch of a union that also has at least one `null` branch.
fn single_non_null(variants: &Value) -> Option<Map<String, Value>> {
    let variants = variants.as_array()?;
    let mut non_null = variants.iter().filter(|variant| !is_null_branch(variant));
    let only = non_null.next()?;
    if non_null.next().is_some() || variants.len() < 2 {
        return None;
    }
    Some(only.as_object().cloned().unwrap_or_default())
}

fn collapse(node: &mut Map<String, Value>, keep_nullable_hint: bool, depth: usize) {
    // A collapsed branch can expose another nullable union; repeat within the depth budget.
    for level in depth..MAX_SCHEMA_DEPTH {
        let Some((key, branch)) = UNION_KEYS.iter().find_map(|key| {
            single_non_null(node.get(*key)?).map(|branch| (*key, branch))
        }) else {
            return;
        };
        node.remove(key);
        let outer = std::mem::take(node);
        *node = merge(branch, outer, level);
        if keep_nullable_hint {
            node.entry("nullable".to_owned())
                .or_insert(Value::Bool(true));
        }
    }
}

/// Merge `outer` into `branch`. The branch wins on scalar conflicts.
fn merge(
    mut branch: Map<String, Value>,
    outer: Map<String, Value>,
    depth: usize,
) -> Map<String, Value> {
    for (key, value) in outer {
        if key == "default" && branch.contains_key("$ref") {
            continue;
        }
        let Some(existing) = branch.get_mut(&key) else {
            branch.insert(key, value);
            continue;
        };
        if MERGED_LIST_KEYS.contains(&key.as_str()) {
            if let (Value::Array(into), Value::Array(from)) = (existing, value) {
                for item in from {
                    if !into.contains(&item) {
                        into.push(item);
                    }
                }
            }
        } else if MERGED_MAP_KEYS.contains(&key.as_str()) {
            if let (Value::Object(into), Value::Object(from)) = (existing, value) {
                merge_entries(into, from, depth);
            }
        } else if UNION_KEYS.contains(&key.as_str()) && *existing != value {
            // Both unions constrain the value, so keep the outer one under `allOf`.
            let mut clause = Map::new();
            clause.insert(key, value);
            push_all_of(&mut branch, Value::Object(clause));
        }
    }
    branch
}

fn merge_entries(into: &mut Map<String, Value>, from: Map<String, Value>, depth: usize) {
    for (name, value) in from {
        match into.get_mut(&name) {
            None => {
                into.insert(name, value);
            }
            Some(Value::Object(existing)) if depth < MAX_SCHEMA_DEPTH => {
                if let Value::Object(value) = value {
                    let merged = merge(std::mem::take(existing), value, depth + 1);
                    *existing = merged;
                }
            }
            Some(_) => {}
        }
    }
}

/// Append a clause to `node.allOf`, creating the list when absent.
pub(super) fn push_all_of(node: &mut Map<String, Value>, clause: Value) {
    let all_of = node
        .entry("allOf".to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Value::Array(clauses) = all_of {
        clauses.push(clause);
    }
}
