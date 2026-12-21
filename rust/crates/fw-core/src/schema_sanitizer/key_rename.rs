//! Deterministic, collision-free 64-char property key sanitization and reversible unrenaming.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/schema_sanitizer.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use super::MAX_SCHEMA_DEPTH;
use super::json_pointer::{percent_decode, unescape_pointer_token};
use super::scope::{unrename_tool_args, unrename_tool_args_map};
use super::walk::{SCHEMA_CHILD_KEYS, SCHEMA_MAP_KEYS};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Maximum length in ASCII bytes/characters for sanitized provider property keys.
pub const MAX_PROPERTY_KEY_LEN: usize = 64;
const FALLBACK_KEY: &str = "param";

/// Deterministic, reversible property-key map for unrenaming model tool arguments
/// back to the original schema wire keys across nested objects and array items.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyRenameMap {
    /// `sanitized_key -> original_key` at the root object (identity entries omitted).
    sanitized_to_original: BTreeMap<String, String>,
    total_renames: usize,
    /// Unsanitized schema: nested restoration depends on the instance's keys.
    source: Value,
}

impl KeyRenameMap {
    pub(super) fn new(
        sanitized_to_original: BTreeMap<String, String>,
        total_renames: usize,
        source: Value,
    ) -> Self {
        Self {
            sanitized_to_original,
            total_renames,
            source,
        }
    }

    /// True when no property name anywhere in the schema was renamed.
    pub fn is_empty(&self) -> bool {
        self.total_renames == 0
    }

    /// Number of renamed keys directly at the root object.
    pub fn len(&self) -> usize {
        self.sanitized_to_original.len()
    }

    /// Distinct renamed property names across the whole schema.
    pub fn total_renames(&self) -> usize {
        self.total_renames
    }

    /// Look up the original key name for a sanitized key at the root object.
    pub fn original_for(&self, sanitized_key: &str) -> Option<&str> {
        self.sanitized_to_original.get(sanitized_key).map(String::as_str)
    }

    /// Return the root `sanitized -> original` mapping.
    pub fn entries(&self) -> &BTreeMap<String, String> {
        &self.sanitized_to_original
    }

    /// Map sanitized keys in `args` back to their original wire keys.
    pub fn unrename_value(&self, args: &Value) -> Value {
        unrename_tool_args(&self.source, args)
    }

    /// Map sanitized keys in an argument object back to their original wire keys.
    pub fn unrename_object(&self, args: &Map<String, Value>) -> Map<String, Value> {
        unrename_tool_args_map(&self.source, args)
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

/// Alias every invalid name. The set is ordered, so `_2`, `_3`, ... suffixes are stable.
fn rename_names(names: &BTreeSet<&str>) -> BTreeMap<String, String> {
    let mut taken: HashSet<String> = names
        .iter()
        .filter(|name| is_valid_property_key(name))
        .map(|name| (*name).to_owned())
        .collect();
    let mut renames = BTreeMap::new();
    for name in names.iter().filter(|name| !is_valid_property_key(name)) {
        let base = sanitize_property_key(name);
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
        renames.insert((*name).to_owned(), candidate);
    }
    renames
}

/// Compute deterministic, collision-free `{original_key -> sanitized_key}` renames for
/// one `properties` object (valid identity keys are omitted from the returned map).
#[cfg(test)]
pub fn rename_property_keys(props: &Map<String, Value>) -> BTreeMap<String, String> {
    rename_names(&props.keys().map(String::as_str).collect())
}

/// Every property name the document mentions in a schema position.
fn collect_names<'a>(node: &'a Value, depth: usize, names: &mut BTreeSet<&'a str>) {
    if depth >= MAX_SCHEMA_DEPTH {
        return;
    }
    let obj = match node {
        Value::Object(obj) => obj,
        Value::Array(items) => {
            for item in items {
                collect_names(item, depth + 1, names);
            }
            return;
        }
        _ => return,
    };
    for (key, value) in obj {
        match (key.as_str(), value) {
            ("required", Value::Array(list)) => {
                names.extend(list.iter().filter_map(Value::as_str));
            }
            (
                "properties" | "dependentSchemas" | "dependentRequired" | "dependencies",
                Value::Object(entries),
            ) => {
                for (name, entry) in entries {
                    names.insert(name);
                    match entry {
                        Value::Array(list) if key != "properties" => {
                            names.extend(list.iter().filter_map(Value::as_str));
                        }
                        _ => collect_names(entry, depth + 1, names),
                    }
                }
            }
            (name, Value::Object(entries)) if SCHEMA_MAP_KEYS.contains(&name) => {
                for entry in entries.values() {
                    collect_names(entry, depth + 1, names);
                }
            }
            (name, _) if SCHEMA_CHILD_KEYS.contains(&name) => {
                collect_names(value, depth + 1, names);
            }
            _ => {}
        }
    }
}

/// What the next JSON Pointer token means while rewriting a local `$ref`.
#[derive(Clone, Copy)]
enum PointerToken {
    Keyword,
    PropertyName,
    OtherName,
    IndexOrKeyword,
}

/// Document-wide alias table. Each invalid property name has one alias, unique across the
/// whole schema, so merged combinator and `$ref` scopes cannot collide.
#[derive(Debug, Default)]
pub(super) struct KeyPlan {
    forward: BTreeMap<String, String>,
    reverse: BTreeMap<String, String>,
}

impl KeyPlan {
    pub(super) fn from_document(root_schema: &Value) -> Self {
        let mut names = BTreeSet::new();
        collect_names(root_schema, 0, &mut names);
        let forward = rename_names(&names);
        let reverse = forward
            .iter()
            .map(|(orig, alias)| (alias.clone(), orig.clone()))
            .collect();
        Self { forward, reverse }
    }

    pub(super) fn len(&self) -> usize {
        self.forward.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.forward.is_empty()
    }

    /// The outbound name for `name` (unchanged when it is already valid).
    pub(super) fn alias<'a>(&'a self, name: &'a str) -> &'a str {
        self.forward.get(name).map_or(name, String::as_str)
    }

    pub(super) fn original(&self, alias: &str) -> Option<&str> {
        self.reverse.get(alias).map(String::as_str)
    }

    pub(super) fn alias_list(&self, list: &[Value]) -> Vec<Value> {
        list.iter()
            .map(|item| match item.as_str() {
                Some(name) => Value::String(self.alias(name).to_owned()),
                None => item.clone(),
            })
            .collect()
    }

    /// Point a local `#/...` `$ref` that passes through renamed properties at their aliases.
    pub(super) fn rewrite_ref(&self, reference: &str) -> String {
        self.try_rewrite_ref(reference)
            .unwrap_or_else(|| reference.to_owned())
    }

    fn try_rewrite_ref(&self, reference: &str) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let mut segments: Vec<String> = reference
            .strip_prefix("#/")?
            .split('/')
            .map(str::to_owned)
            .collect();
        let mut expected = PointerToken::Keyword;
        for segment in &mut segments {
            let decoded = percent_decode(segment)?;
            if decoded.contains('/') {
                return None;
            }
            let token = unescape_pointer_token(&decoded).ok()?;
            expected = match expected {
                PointerToken::PropertyName => {
                    if let Some(alias) = self.forward.get(&token) {
                        segment.clone_from(alias);
                    }
                    PointerToken::Keyword
                }
                PointerToken::OtherName => PointerToken::Keyword,
                PointerToken::IndexOrKeyword if token.bytes().all(|b| b.is_ascii_digit()) => {
                    PointerToken::Keyword
                }
                PointerToken::Keyword | PointerToken::IndexOrKeyword => match token.as_str() {
                    "properties" | "dependentSchemas" | "dependencies" => {
                        PointerToken::PropertyName
                    }
                    name if SCHEMA_MAP_KEYS.contains(&name) => PointerToken::OtherName,
                    name if SCHEMA_CHILD_KEYS.contains(&name) => PointerToken::IndexOrKeyword,
                    // Literal or unknown position: nothing past here is a property name.
                    _ => break,
                },
            };
        }
        Some(format!("#/{}", segments.join("/")))
    }
}
