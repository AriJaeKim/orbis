//! Local `#/...` JSON Pointer `$ref` resolution with cycle detection and max-depth guards.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/schema_sanitizer.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use super::nullable::{extend_unique, push_all_of};
use serde_json::{Map, Value};
use std::collections::HashSet;

/// Maximum number of local `$ref` hops followed before failing closed.
pub const MAX_REF_DEPTH: usize = 32;

/// Failure modes for strict local `#/...` JSON Pointer `$ref` resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaRefError {
    NotAnObject,
    NoRef,
    NonLocalRef,
    MalformedPointer,
    BadEscape,
    DanglingRef,
    NonObjectTarget,
    CycleDetected,
    MaxDepthExceeded,
}

/// Follow document-local `#/...` JSON Pointer `$ref` definitions against `root_schema`
/// with explicit cycle detection and a max-depth guard.
pub fn resolve_local_schema_ref_checked(
    schema: &Value,
    root_schema: &Value,
    max_depth: usize,
) -> Result<Value, SchemaRefError> {
    let mut seen = HashSet::new();
    resolve_ref_inner(schema, root_schema, max_depth, 0, &mut seen)
}

/// Fail-closed wrapper around [`resolve_local_schema_ref_checked`] using [`MAX_REF_DEPTH`].
/// Remote, malformed, dangling, cyclic, or over-deep `$ref`s return `schema.clone()`.
pub fn resolve_local_schema_ref(schema: &Value, root_schema: &Value) -> Value {
    resolve_local_schema_ref_checked(schema, root_schema, MAX_REF_DEPTH)
        .unwrap_or_else(|_| schema.clone())
}

/// Return the canonical percent-decoded local JSON Pointer (`""` or `"/..."`) if `schema`
/// carries a local `#...` `$ref` string, or `None` otherwise.
pub(crate) fn canonical_local_ref_pointer(schema: &Value) -> Option<String> {
    decode_local_ref(schema.as_object()?.get("$ref")?.as_str()?)
}

/// Percent-decode the JSON Pointer of a local `#...` reference string.
pub(super) fn decode_local_ref(ref_str: &str) -> Option<String> {
    let pointer = percent_decode(ref_str.strip_prefix('#')?)?;
    if !pointer.is_empty() && !pointer.starts_with('/') {
        return None;
    }
    Some(pointer)
}

/// Borrow the object a local `$ref` on `schema` points at (one hop).
pub(crate) fn local_ref_target<'a>(schema: &Value, root_schema: &'a Value) -> Option<&'a Value> {
    let pointer = canonical_local_ref_pointer(schema)?;
    lookup_json_pointer(root_schema, &pointer)
        .ok()
        .filter(|target| target.is_object())
}

/// Borrow `schema` followed by each object its local `$ref` chain passes through, without
/// cloning. `charge` pays for every hop; an unpaid, cyclic, dangling or over-deep chain
/// yields only `schema`, matching the fail-closed resolver.
pub(crate) fn local_ref_chain<'a>(
    schema: &'a Value,
    root_schema: &'a Value,
    mut charge: impl FnMut() -> bool,
) -> Vec<&'a Value> {
    let mut chain = vec![schema];
    let mut seen = HashSet::new();
    let mut current = schema;
    while current.get("$ref").is_some() {
        let hop = chain.len() - 1;
        if !charge() {
            return vec![schema];
        }
        match ref_hop(current, root_schema, MAX_REF_DEPTH, hop, &mut seen) {
            Ok(next) => {
                chain.push(next);
                current = next;
            }
            Err(_) => return vec![schema],
        }
    }
    chain
}

/// Validate and follow the single `$ref` on `schema`.
fn ref_hop<'a>(
    schema: &Value,
    root_schema: &'a Value,
    max_depth: usize,
    depth: usize,
    seen: &mut HashSet<String>,
) -> Result<&'a Value, SchemaRefError> {
    let Some(obj) = schema.as_object() else {
        return Err(SchemaRefError::NotAnObject);
    };
    if !root_schema.is_object() {
        return Err(SchemaRefError::NotAnObject);
    }
    let Some(ref_val) = obj.get("$ref") else {
        return Err(SchemaRefError::NoRef);
    };
    let Some(ref_str) = ref_val.as_str() else {
        return Err(SchemaRefError::NonLocalRef);
    };
    let Some(fragment) = ref_str.strip_prefix('#') else {
        return Err(SchemaRefError::NonLocalRef);
    };
    let pointer = percent_decode(fragment).ok_or(SchemaRefError::MalformedPointer)?;
    if !pointer.is_empty() && !pointer.starts_with('/') {
        return Err(SchemaRefError::MalformedPointer);
    }
    if depth >= max_depth {
        return Err(SchemaRefError::MaxDepthExceeded);
    }
    if !seen.insert(pointer.clone()) {
        return Err(SchemaRefError::CycleDetected);
    }

    let target = lookup_json_pointer(root_schema, &pointer)?;
    if !target.is_object() {
        return Err(SchemaRefError::NonObjectTarget);
    }
    Ok(target)
}

fn resolve_ref_inner(
    schema: &Value,
    root_schema: &Value,
    max_depth: usize,
    depth: usize,
    seen: &mut HashSet<String>,
) -> Result<Value, SchemaRefError> {
    let target = ref_hop(schema, root_schema, max_depth, depth, seen)?;
    let resolved = if target.get("$ref").is_some() {
        resolve_ref_inner(target, root_schema, max_depth, depth + 1, seen)?
    } else {
        target.clone()
    };

    let Some(siblings) = schema.as_object().filter(|obj| obj.len() > 1) else {
        return Ok(resolved);
    };
    let Value::Object(mut combined) = resolved else {
        return Err(SchemaRefError::NonObjectTarget);
    };
    merge_siblings(&mut combined, siblings, 0);
    Ok(Value::Object(combined))
}

const CONDITIONAL_KEYS: [&str; 3] = ["if", "then", "else"];

/// Apply the keywords written next to a `$ref` to its resolved target. Both constrain the
/// value, so declarations from either side are kept.
fn merge_siblings(target: &mut Map<String, Value>, siblings: &Map<String, Value>, depth: usize) {
    // `if`/`then`/`else` only mean something together: keep a second triple intact.
    let separate_conditional = siblings.contains_key("if")
        && CONDITIONAL_KEYS.iter().any(|key| target.contains_key(*key));
    if separate_conditional {
        let clause: Map<String, Value> = CONDITIONAL_KEYS
            .iter()
            .filter_map(|key| Some(((*key).to_owned(), siblings.get(*key)?.clone())))
            .collect();
        push_all_of(target, Value::Object(clause));
    }
    for (key, value) in siblings {
        let name = key.as_str();
        if name == "$ref" || (separate_conditional && CONDITIONAL_KEYS.contains(&name)) {
            continue;
        }
        let Some(existing) = target.get_mut(key) else {
            target.insert(key.clone(), value.clone());
            continue;
        };
        match name {
            // The target wins on a shared entry name.
            "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas" => {
                if let (Value::Object(into), Value::Object(from)) = (existing, value) {
                    for (entry, sub) in from {
                        into.entry(entry.clone()).or_insert_with(|| sub.clone());
                    }
                }
            }
            "required" | "allOf" => {
                if let (Value::Array(into), Value::Array(from)) = (existing, value) {
                    extend_unique(into, from.clone());
                }
            }
            "additionalProperties" | "unevaluatedProperties" | "additionalItems" | "items"
            | "propertyNames" | "contains" => merge_subschema(existing, value, depth),
            "anyOf" | "oneOf" | "not" if existing != value => {
                let mut clause = Map::new();
                clause.insert(key.clone(), value.clone());
                push_all_of(target, Value::Object(clause));
            }
            _ => {}
        }
    }
}

fn merge_subschema(target: &mut Value, sibling: &Value, depth: usize) {
    match (target, sibling) {
        (Value::Object(into), Value::Object(from)) if depth < MAX_REF_DEPTH => {
            merge_siblings(into, from, depth + 1);
        }
        (target @ Value::Bool(true), _) => *target = sibling.clone(),
        (target, Value::Bool(false)) => *target = Value::Bool(false),
        _ => {}
    }
}

pub(super) fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(super) fn unescape_pointer_token(raw: &str) -> Result<String, SchemaRefError> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '~' {
            match chars.next() {
                Some('0') => out.push('~'),
                Some('1') => out.push('/'),
                _ => return Err(SchemaRefError::BadEscape),
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_pointer_index(token: &str) -> Option<usize> {
    if token == "0" {
        return Some(0);
    }
    let bytes = token.as_bytes();
    if bytes.is_empty() || bytes[0] == b'0' || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    token.parse::<usize>().ok()
}

fn lookup_json_pointer<'a>(root: &'a Value, pointer: &str) -> Result<&'a Value, SchemaRefError> {
    if pointer.is_empty() {
        return Ok(root);
    }
    let mut current = root;
    for raw_token in pointer.split('/').skip(1) {
        let token = unescape_pointer_token(raw_token)?;
        match current {
            Value::Object(map) => {
                current = map.get(&token).ok_or(SchemaRefError::DanglingRef)?;
            }
            Value::Array(arr) => {
                let idx = parse_pointer_index(&token).ok_or(SchemaRefError::DanglingRef)?;
                current = arr.get(idx).ok_or(SchemaRefError::DanglingRef)?;
            }
            _ => return Err(SchemaRefError::DanglingRef),
        }
    }
    Ok(current)
}
