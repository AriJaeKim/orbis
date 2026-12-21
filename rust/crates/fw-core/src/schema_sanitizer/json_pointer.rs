//! Local `#/...` JSON Pointer `$ref` resolution with cycle detection and max-depth guards.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/schema_sanitizer.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use serde_json::Value;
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
    let ref_str = schema.as_object()?.get("$ref")?.as_str()?;
    let fragment = ref_str.strip_prefix('#')?;
    let pointer = percent_decode(fragment)?;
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

fn resolve_ref_inner(
    schema: &Value,
    root_schema: &Value,
    max_depth: usize,
    depth: usize,
    seen: &mut HashSet<String>,
) -> Result<Value, SchemaRefError> {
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

    let resolved = if target
        .as_object()
        .is_some_and(|m| m.contains_key("$ref"))
    {
        resolve_ref_inner(target, root_schema, max_depth, depth + 1, seen)?
    } else {
        target.clone()
    };

    let Some(resolved_obj) = resolved.as_object() else {
        return Err(SchemaRefError::NonObjectTarget);
    };
    if obj.len() == 1 {
        return Ok(resolved);
    }
    let mut combined = resolved_obj.clone();
    for (k, v) in obj {
        if k == "$ref" {
            continue;
        }
        // Sibling `properties` add to the target's; the target wins on a shared name.
        if k == "properties"
            && let Some(siblings) = v.as_object()
            && let Some(Value::Object(merged)) = combined.get_mut(k)
        {
            for (name, sub) in siblings {
                merged.entry(name.clone()).or_insert_with(|| sub.clone());
            }
            continue;
        }
        combined.entry(k.clone()).or_insert_with(|| v.clone());
    }
    Ok(Value::Object(combined))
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
