//! Deterministic, collision-free 64-char property key sanitization and reversible unrenaming.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/schema_sanitizer.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use super::json_pointer::{canonical_local_ref_pointer, resolve_local_schema_ref};
use super::{MAX_SCHEMA_DEPTH, MAX_SCHEMA_VISITS};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};

/// Maximum length in ASCII bytes/characters for sanitized provider property keys.
pub const MAX_PROPERTY_KEY_LEN: usize = 64;
const FALLBACK_KEY: &str = "param";
const COMBINATOR_KEYS: [&str; 3] = ["allOf", "anyOf", "oneOf"];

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
    /// Map for dynamic keys described by an object-valued `additionalProperties` schema.
    additional_properties: Option<Box<KeyRenameMap>>,
}

impl KeyRenameMap {
    /// True when neither this scope nor any nested child/item scope renamed a key.
    pub fn is_empty(&self) -> bool {
        self.sanitized_to_original.is_empty()
            && self.children.values().all(Self::is_empty)
            && self.items.as_deref().is_none_or(Self::is_empty)
            && self
                .additional_properties
                .as_deref()
                .is_none_or(Self::is_empty)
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
            + self
                .additional_properties
                .as_deref()
                .map_or(0, Self::total_renames)
    }

    fn merge_from(&mut self, other: KeyRenameMap) {
        for (sanitized, orig) in other.sanitized_to_original {
            self.sanitized_to_original.entry(sanitized).or_insert(orig);
        }
        for (orig, child) in other.children {
            match self.children.get_mut(&orig) {
                Some(existing) => existing.merge_from(child),
                None => {
                    self.children.insert(orig, child);
                }
            }
        }
        if let Some(other_items) = other.items {
            match self.items.as_deref_mut() {
                Some(existing) => existing.merge_from(*other_items),
                None => self.items = Some(other_items),
            }
        }
        if let Some(other_additional) = other.additional_properties {
            match self.additional_properties.as_deref_mut() {
                Some(existing) => existing.merge_from(*other_additional),
                None => self.additional_properties = Some(other_additional),
            }
        }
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
            let orig = match self.sanitized_to_original.get(key) {
                Some(orig) if orig != key && args.contains_key(orig) => {
                    // Never let a sanitized alias clobber an explicit literal original key.
                    continue;
                }
                Some(orig) => orig.as_str(),
                None => key.as_str(),
            };
            let mapped = if let Some(child) = self.children.get(orig) {
                child.unrename_value_depth(value, depth + 1)
            } else if let Some(add_map) = self.additional_properties.as_deref() {
                add_map.unrename_value_depth(value, depth + 1)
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
    let mut invalid_keys: Vec<&str> = props
        .keys()
        .map(String::as_str)
        .filter(|k| !is_valid_property_key(k))
        .collect();
    if invalid_keys.is_empty() {
        return BTreeMap::new();
    }
    // Sort lexicographically so collision suffixes (`_2`, `_3`, ...) are independent of map order.
    invalid_keys.sort_unstable();
    let mut taken: HashSet<String> = props
        .keys()
        .filter(|k| is_valid_property_key(k))
        .cloned()
        .collect();
    let mut renames = BTreeMap::new();
    for key in invalid_keys {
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
        renames.insert(key.to_owned(), candidate);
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

pub(super) fn build_key_rename_map(schema: &Value, root_schema: &Value) -> KeyRenameMap {
    let mut visits = 0usize;
    let mut active_refs = HashSet::new();
    build_key_rename_map_inner(schema, root_schema, 0, &mut visits, &mut active_refs)
}

fn build_key_rename_map_inner(
    schema: &Value,
    root_schema: &Value,
    depth: usize,
    visits: &mut usize,
    active_refs: &mut HashSet<String>,
) -> KeyRenameMap {
    if depth >= MAX_SCHEMA_DEPTH || *visits >= MAX_SCHEMA_VISITS {
        return KeyRenameMap::default();
    }
    *visits += 1;

    let ref_ptr = canonical_local_ref_pointer(schema);
    if let Some(ref ptr) = ref_ptr
        && !active_refs.insert(ptr.clone())
    {
        return KeyRenameMap::default();
    }

    let resolved = resolve_local_schema_ref(schema, root_schema);
    let mut map = KeyRenameMap::default();
    if let Some(obj) = resolved.as_object() {
        if let Some(props) = obj.get("properties").and_then(Value::as_object) {
            map.sanitized_to_original = reverse_property_key_map(props);
            for (orig_key, prop_schema) in props {
                if prop_schema.is_object() {
                    let child = build_key_rename_map_inner(
                        prop_schema,
                        root_schema,
                        depth + 1,
                        visits,
                        active_refs,
                    );
                    if !child.is_empty() {
                        map.children.insert(orig_key.clone(), child);
                    }
                }
            }
        }
        if let Some(items_schema) = obj.get("items").filter(|v| v.is_object()) {
            let item_map = build_key_rename_map_inner(
                items_schema,
                root_schema,
                depth + 1,
                visits,
                active_refs,
            );
            if !item_map.is_empty() {
                map.items = Some(Box::new(item_map));
            }
        }
        if let Some(add_schema) = obj.get("additionalProperties").filter(|v| v.is_object()) {
            let add_map = build_key_rename_map_inner(
                add_schema,
                root_schema,
                depth + 1,
                visits,
                active_refs,
            );
            if !add_map.is_empty() {
                map.additional_properties = Some(Box::new(add_map));
            }
        }
        for combinator in COMBINATOR_KEYS {
            if let Some(branches) = obj.get(combinator).and_then(Value::as_array) {
                for branch in branches {
                    if *visits >= MAX_SCHEMA_VISITS {
                        break;
                    }
                    if branch.is_object() {
                        let branch_map = build_key_rename_map_inner(
                            branch,
                            root_schema,
                            depth + 1,
                            visits,
                            active_refs,
                        );
                        if !branch_map.is_empty() {
                            map.merge_from(branch_map);
                        }
                    }
                }
            }
        }
    }

    if let Some(ptr) = ref_ptr {
        active_refs.remove(&ptr);
    }
    map
}

#[derive(Default)]
struct ResolvedObjectSchemaView {
    reverse: BTreeMap<String, String>,
    properties: BTreeMap<String, Value>,
    additional_properties: Option<Value>,
}

fn collect_object_schema_view(
    schema: &Value,
    root_schema: &Value,
    depth: usize,
    visits: &mut usize,
    seen_refs: &mut HashSet<String>,
    out: &mut ResolvedObjectSchemaView,
) {
    if depth >= MAX_SCHEMA_DEPTH || *visits >= MAX_SCHEMA_VISITS || !schema.is_object() {
        return;
    }
    *visits += 1;

    if let Some(ptr) = canonical_local_ref_pointer(schema)
        && !seen_refs.insert(ptr)
    {
        return;
    }
    let resolved = resolve_local_schema_ref(schema, root_schema);
    let Some(obj) = resolved.as_object() else {
        return;
    };
    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        for (sanitized, orig) in reverse_property_key_map(props) {
            out.reverse.entry(sanitized).or_insert(orig);
        }
        for (k, v) in props {
            if v.is_object() {
                out.properties.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    if out.additional_properties.is_none()
        && let Some(add) = obj.get("additionalProperties").filter(|v| v.is_object())
    {
        out.additional_properties = Some(add.clone());
    }
    for combinator in COMBINATOR_KEYS {
        if let Some(branches) = obj.get(combinator).and_then(Value::as_array) {
            for branch in branches {
                if *visits >= MAX_SCHEMA_VISITS {
                    return;
                }
                collect_object_schema_view(branch, root_schema, depth + 1, visits, seen_refs, out);
            }
        }
    }
}

fn find_items_schema(
    schema: &Value,
    root_schema: &Value,
    depth: usize,
    visits: &mut usize,
    seen_refs: &mut HashSet<String>,
) -> Option<Value> {
    if depth >= MAX_SCHEMA_DEPTH || *visits >= MAX_SCHEMA_VISITS || !schema.is_object() {
        return None;
    }
    *visits += 1;
    if let Some(ptr) = canonical_local_ref_pointer(schema)
        && !seen_refs.insert(ptr)
    {
        return None;
    }
    let resolved = resolve_local_schema_ref(schema, root_schema);
    let obj = resolved.as_object()?;
    if let Some(items) = obj.get("items").filter(|v| v.is_object()) {
        return Some(items.clone());
    }
    for combinator in COMBINATOR_KEYS {
        if let Some(branches) = obj.get(combinator).and_then(Value::as_array) {
            for branch in branches {
                if *visits >= MAX_SCHEMA_VISITS {
                    return None;
                }
                if let Some(found) =
                    find_items_schema(branch, root_schema, depth + 1, visits, seen_refs)
                {
                    return Some(found);
                }
            }
        }
    }
    None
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
            let mut visits = 0usize;
            let mut seen_refs = HashSet::new();
            if let Some(item_schema) =
                find_items_schema(params_schema, root_schema, depth, &mut visits, &mut seen_refs)
            {
                Value::Array(
                    items
                        .iter()
                        .map(|item| {
                            unrename_value_against_schema(&item_schema, item, root_schema, depth + 1)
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
    let mut visits = 0usize;
    let mut seen_refs = HashSet::new();
    let mut view = ResolvedObjectSchemaView::default();
    collect_object_schema_view(
        params_schema,
        root_schema,
        depth,
        &mut visits,
        &mut seen_refs,
        &mut view,
    );
    if view.properties.is_empty() && view.additional_properties.is_none() {
        return args.clone();
    }
    let mut out = Map::with_capacity(args.len());
    for (key, value) in args {
        let orig = match view.reverse.get(key) {
            Some(orig) if orig != key && args.contains_key(orig) => {
                // Never let a sanitized alias clobber an explicit literal original key.
                continue;
            }
            Some(orig) => orig.as_str(),
            None => key.as_str(),
        };
        let mapped = if let Some(sub_raw) = view.properties.get(orig) {
            unrename_value_against_schema(sub_raw, value, root_schema, depth + 1)
        } else if let Some(ref add_schema) = view.additional_properties {
            unrename_value_against_schema(add_schema, value, root_schema, depth + 1)
        } else {
            value.clone()
        };
        out.insert(orig.to_owned(), mapped);
    }
    out
}
