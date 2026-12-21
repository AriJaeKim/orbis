//! Deterministic, collision-free 64-char property key sanitization and reversible unrenaming.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/schema_sanitizer.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use super::MAX_SCHEMA_DEPTH;
use super::json_pointer::resolve_local_schema_ref;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};

/// Maximum length in ASCII bytes/characters for sanitized provider property keys.
pub const MAX_PROPERTY_KEY_LEN: usize = 64;
const FALLBACK_KEY: &str = "param";

/// Deterministic, reversible property-key map for unrenaming model tool arguments
/// back to the original schema wire keys across nested objects and array items.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyRenameMap {
    /// `sanitized_key -> original_key` at this object scope (identity entries omitted).
    sanitized_to_original: BTreeMap<String, String>,
    /// Nested object key maps, keyed by original property name.
    children: BTreeMap<String, KeyRenameMap>,
    /// Array item key map, when this schema describes an array of objects/arrays.
    items: Option<Box<KeyRenameMap>>,
}

impl KeyRenameMap {
    /// True when neither this scope nor any nested child/item scope renamed a key.
    pub fn is_empty(&self) -> bool {
        self.sanitized_to_original.is_empty()
            && self.children.values().all(Self::is_empty)
            && self.items.as_deref().is_none_or(Self::is_empty)
    }

    /// Number of renamed keys directly at this object scope.
    pub fn len(&self) -> usize {
        self.sanitized_to_original.len()
    }

    /// Total renamed keys across this scope and all nested scopes.
    pub fn total_renames(&self) -> usize {
        self.sanitized_to_original.len()
            + self.children.values().map(Self::total_renames).sum::<usize>()
            + self.items.as_deref().map_or(0, Self::total_renames)
    }

    /// Look up the original key name for a sanitized key at this scope.
    pub fn original_for(&self, sanitized_key: &str) -> Option<&str> {
        self.sanitized_to_original.get(sanitized_key).map(String::as_str)
    }

    /// Return the direct `sanitized -> original` mapping at this scope.
    pub fn entries(&self) -> &BTreeMap<String, String> {
        &self.sanitized_to_original
    }

    /// Map sanitized keys in `args` back to their original wire keys using this map.
    pub fn unrename_value(&self, args: &Value) -> Value {
        self.unrename_value_depth(args, 0)
    }

    /// Map sanitized keys in an argument object back to their original wire keys.
    pub fn unrename_object(&self, args: &Map<String, Value>) -> Map<String, Value> {
        self.unrename_object_depth(args, 0)
    }

    fn unrename_value_depth(&self, value: &Value, depth: usize) -> Value {
        if depth >= MAX_SCHEMA_DEPTH {
            return value.clone();
        }
        match value {
            Value::Object(map) => Value::Object(self.unrename_object_depth(map, depth)),
            Value::Array(items) => {
                if let Some(item_map) = self.items.as_deref() {
                    Value::Array(
                        items
                            .iter()
                            .map(|item| item_map.unrename_value_depth(item, depth + 1))
                            .collect(),
                    )
                } else {
                    value.clone()
                }
            }
            _ => value.clone(),
        }
    }

    fn unrename_object_depth(&self, args: &Map<String, Value>, depth: usize) -> Map<String, Value> {
        if depth >= MAX_SCHEMA_DEPTH {
            return args.clone();
        }
        let mut out = Map::with_capacity(args.len());
        for (key, value) in args {
            let orig = self
                .sanitized_to_original
                .get(key)
                .map_or(key.as_str(), String::as_str);
            let mapped = if let Some(child) = self.children.get(orig) {
                child.unrename_value_depth(value, depth + 1)
            } else {
                value.clone()
            };
            out.insert(orig.to_owned(), mapped);
        }
        out
    }
}

/// True when `key` matches the strict provider parameter regex `^[a-zA-Z0-9_-]{1,64}$`.
pub fn is_valid_property_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_PROPERTY_KEY_LEN
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Deterministically map an arbitrary property key to a valid `^[a-zA-Z0-9_-]{1,64}$` key.
pub fn sanitize_property_key(key: &str) -> String {
    let mut sanitized = String::with_capacity(key.len().min(MAX_PROPERTY_KEY_LEN));
    for ch in key.chars().take(MAX_PROPERTY_KEY_LEN) {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            sanitized.push(ch);
        } else {
            sanitized.push('_');
        }
    }
    if sanitized.is_empty() {
        FALLBACK_KEY.to_owned()
    } else {
        sanitized
    }
}

/// Compute deterministic, collision-free `{original_key -> sanitized_key}` renames for
/// one `properties` object (valid identity keys are omitted from the returned map).
pub fn rename_property_keys(props: &Map<String, Value>) -> BTreeMap<String, String> {
    let mut taken: HashSet<String> = props
        .keys()
        .filter(|k| is_valid_property_key(k))
        .cloned()
        .collect();
    let mut renames = BTreeMap::new();
    for key in props.keys() {
        if is_valid_property_key(key) {
            continue;
        }
        let base = sanitize_property_key(key);
        let mut candidate = base.clone();
        let mut suffix_index: usize = 2;
        while taken.contains(&candidate) {
            let suffix = format!("_{suffix_index}");
            let prefix_len = MAX_PROPERTY_KEY_LEN.saturating_sub(suffix.len());
            let prefix = &base[..base.len().min(prefix_len)];
            candidate = format!("{prefix}{suffix}");
            suffix_index = suffix_index.saturating_add(1);
        }
        taken.insert(candidate.clone());
        renames.insert(key.clone(), candidate);
    }
    renames
}

/// Compute the deterministic `{sanitized_key -> original_key}` reverse map for `props`.
pub fn reverse_property_key_map(props: &Map<String, Value>) -> BTreeMap<String, String> {
    rename_property_keys(props)
        .into_iter()
        .map(|(orig, sanitized)| (sanitized, orig))
        .collect()
}

/// Map sanitized keys in model-emitted tool arguments back to original schema wire names.
/// `original_params_schema` is the unsanitized schema; local `$ref`s are resolved safely.
pub fn unrename_tool_args(original_params_schema: &Value, args: &Value) -> Value {
    unrename_value_against_schema(original_params_schema, args, original_params_schema, 0)
}

/// Same as [`unrename_tool_args`] when `sub_schema` is nested inside `root_schema`
/// (so local `#/...` `$ref`s resolve against `root_schema`).
pub fn unrename_tool_args_with_root(
    sub_schema: &Value,
    root_schema: &Value,
    args: &Value,
) -> Value {
    unrename_value_against_schema(sub_schema, args, root_schema, 0)
}

/// Map-typed wrapper around [`unrename_tool_args`] for MCP/JSON-RPC object arguments.
pub fn unrename_tool_args_map(
    original_params_schema: &Value,
    args: &Map<String, Value>,
) -> Map<String, Value> {
    unrename_object_against_schema(original_params_schema, args, original_params_schema, 0)
}

pub(super) fn build_key_rename_map(
    schema: &Value,
    root_schema: &Value,
    depth: usize,
) -> KeyRenameMap {
    if depth >= MAX_SCHEMA_DEPTH {
        return KeyRenameMap::default();
    }
    let resolved = resolve_local_schema_ref(schema, root_schema);
    let Some(obj) = resolved.as_object() else {
        return KeyRenameMap::default();
    };
    let mut map = KeyRenameMap::default();
    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        map.sanitized_to_original = reverse_property_key_map(props);
        for (orig_key, prop_schema) in props {
            if prop_schema.is_object() {
                let child = build_key_rename_map(prop_schema, root_schema, depth + 1);
                if !child.is_empty() {
                    map.children.insert(orig_key.clone(), child);
                }
            }
        }
    }
    if let Some(items_schema) = obj.get("items").filter(|v| v.is_object()) {
        let item_map = build_key_rename_map(items_schema, root_schema, depth + 1);
        if !item_map.is_empty() {
            map.items = Some(Box::new(item_map));
        }
    }
    map
}

fn unrename_value_against_schema(
    params_schema: &Value,
    value: &Value,
    root_schema: &Value,
    depth: usize,
) -> Value {
    if depth >= MAX_SCHEMA_DEPTH {
        return value.clone();
    }
    match value {
        Value::Object(map) => {
            Value::Object(unrename_object_against_schema(params_schema, map, root_schema, depth))
        }
        Value::Array(items) => {
            let resolved = resolve_local_schema_ref(params_schema, root_schema);
            if let Some(item_schema) = resolved.get("items").filter(|v| v.is_object()) {
                Value::Array(
                    items
                        .iter()
                        .map(|item| {
                            unrename_value_against_schema(item_schema, item, root_schema, depth + 1)
                        })
                        .collect(),
                )
            } else {
                value.clone()
            }
        }
        _ => value.clone(),
    }
}

fn unrename_object_against_schema(
    params_schema: &Value,
    args: &Map<String, Value>,
    root_schema: &Value,
    depth: usize,
) -> Map<String, Value> {
    if depth >= MAX_SCHEMA_DEPTH {
        return args.clone();
    }
    let resolved = resolve_local_schema_ref(params_schema, root_schema);
    let Some(props) = resolved.get("properties").and_then(Value::as_object) else {
        return args.clone();
    };
    let reverse = reverse_property_key_map(props);
    let mut out = Map::with_capacity(args.len());
    for (key, value) in args {
        let orig = reverse.get(key).map_or(key.as_str(), String::as_str);
        let mapped = match props.get(orig) {
            Some(sub_raw) if sub_raw.is_object() => {
                unrename_value_against_schema(sub_raw, value, root_schema, depth + 1)
            }
            _ => value.clone(),
        };
        out.insert(orig.to_owned(), mapped);
    }
    out
}
