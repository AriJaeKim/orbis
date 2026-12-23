//! Schema-context-aware traversal: only keyword positions that hold subschemas are visited.

#![forbid(unsafe_code)]

use super::MAX_SCHEMA_DEPTH;
use serde_json::{Map, Value};

/// Keywords whose object value maps names to subschemas. The container is not a schema, and
/// its keys are names (so a property called `default` or `$ref` is never read as a keyword).
pub(super) const SCHEMA_MAP_KEYS: [&str; 6] = [
    "properties",
    "$defs",
    "definitions",
    "patternProperties",
    "dependentSchemas",
    "dependencies",
];

/// Keywords whose value is a subschema or an array of subschemas.
pub(super) const SCHEMA_CHILD_KEYS: [&str; 16] = [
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
    "contentSchema",
];

/// Depth-bounded post-order walk calling `visit` on every schema object. Map containers and
/// literal values (`enum`, `const`, `default`, `examples`) are never passed to `visit`.
pub(super) fn walk_schemas_mut(
    node: &mut Value,
    depth: usize,
    visit: &mut dyn FnMut(&mut Map<String, Value>, usize),
) {
    if depth >= MAX_SCHEMA_DEPTH {
        return;
    }
    match node {
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                if SCHEMA_MAP_KEYS.contains(&key.as_str()) {
                    if let Value::Object(entries) = value {
                        for entry in entries.values_mut().filter(|entry| entry.is_object()) {
                            walk_schemas_mut(entry, depth + 1, visit);
                        }
                    }
                } else if SCHEMA_CHILD_KEYS.contains(&key.as_str()) {
                    walk_schemas_mut(value, depth + 1, visit);
                }
            }
            visit(map, depth);
        }
        Value::Array(items) => {
            for item in items {
                walk_schemas_mut(item, depth + 1, visit);
            }
        }
        _ => {}
    }
}
