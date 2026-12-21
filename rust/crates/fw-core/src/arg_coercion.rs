//! Schema-guided safe tool-argument coercion and deterministic key unrenaming.
//!
//! Repairs string-typed values that LLMs emit against a tool's JSON Schema (such as
//! `"42"` for integers, `"true"` for booleans, or JSON-encoded strings for objects and
//! arrays) without silently corrupting invalid inputs or overflowing 64-bit integers.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/arg_coercion.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use crate::json::{Limits, parse_strict};
use crate::schema_sanitizer::{
    MAX_SCHEMA_DEPTH, MAX_SCHEMA_VISITS, canonical_local_ref_pointer, resolve_local_schema_ref,
    unrename_tool_args_map, unrename_tool_args_with_root,
};
use serde_json::{Map, Number, Value};
use std::collections::HashSet;

/// Maximum UTF-8 byte length of a single stringified JSON argument eligible for parsing.
pub const MAX_COERCED_JSON_STRING_BYTES: usize = 256 * 1024;
/// Maximum exponent magnitude accepted during exact decimal integer parsing.
const MAX_EXACT_INT_EXP: u64 = 1_000;
/// Maximum decimal digits in `u64::MAX` (`18_446_744_073_709_551_615`).
const MAX_U64_DECIMAL_DIGITS: usize = 20;

/// Policy knobs for schema-guided argument coercion.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoerceOptions {
    /// When `true`, wrap a bare non-array scalar (that failed JSON array parsing) into a
    /// one-element array if the schema expects `"array"`. Defaults to `false` so strict
    /// schema validators still reject malformed non-array values.
    pub wrap_bare_array_scalar: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExpectedType {
    Single(String),
    Union(Vec<String>),
}

/// Coerce tool arguments against `params_schema` using default conservative options.
/// First maps any sanitized provider keys back to original wire names via `params_schema`.
pub fn coerce_tool_args(params_schema: &Value, args: &Value) -> Value {
    coerce_tool_args_with_options(params_schema, args, CoerceOptions::default())
}

/// Coerce tool arguments against `params_schema` with explicit [`CoerceOptions`].
pub fn coerce_tool_args_with_options(
    params_schema: &Value,
    args: &Value,
    options: CoerceOptions,
) -> Value {
    let Some(map) = args.as_object() else {
        return args.clone();
    };
    Value::Object(coerce_tool_args_map_with_options(params_schema, map, options))
}

/// Map-typed coercion helper using default conservative options.
pub fn coerce_tool_args_map(
    params_schema: &Value,
    args: &Map<String, Value>,
) -> Map<String, Value> {
    coerce_tool_args_map_with_options(params_schema, args, CoerceOptions::default())
}

/// Map-typed coercion helper with explicit [`CoerceOptions`].
pub fn coerce_tool_args_map_with_options(
    params_schema: &Value,
    args: &Map<String, Value>,
    options: CoerceOptions,
) -> Map<String, Value> {
    if args.is_empty() {
        return args.clone();
    }
    let resolved_root = resolve_local_schema_ref(params_schema, params_schema);
    let Some(properties) = resolved_root.get("properties").and_then(Value::as_object) else {
        return args.clone();
    };

    let mut out = unrename_tool_args_map(params_schema, args);
    let keys: Vec<String> = out.keys().cloned().collect();
    for key in keys {
        let Some(raw_prop_schema) = properties.get(&key) else {
            continue;
        };
        if !raw_prop_schema.is_object() {
            continue;
        }
        let prop_schema = resolve_local_schema_ref(raw_prop_schema, params_schema);
        let expected = extract_expected_type(&prop_schema, params_schema);
        let Some(value) = out.get(&key).cloned() else {
            continue;
        };

        if matches!(&expected, Some(ExpectedType::Single(t)) if t == "array")
            && !value.is_null()
            && !value.is_array()
        {
            if let Some(s) = value.as_str() {
                if let Some(coerced) =
                    coerce_string_value(s, expected.as_ref(), &prop_schema, params_schema)
                {
                    let normalized = if coerced.is_array() || coerced.is_object() {
                        let unrenamed =
                            unrename_tool_args_with_root(&prop_schema, params_schema, &coerced);
                        normalize_json_strings_for_schema(&unrenamed, &prop_schema, params_schema, 0)
                    } else {
                        coerced
                    };
                    out.insert(key, normalized);
                    continue;
                }
                if options.wrap_bare_array_scalar {
                    out.insert(key, Value::Array(vec![value]));
                }
                continue;
            }
            if options.wrap_bare_array_scalar {
                out.insert(key, Value::Array(vec![value]));
            }
            continue;
        }

        if let Some(s) = value.as_str() {
            if expected.is_none() && !schema_allows_null(&prop_schema, params_schema) {
                continue;
            }
            if let Some(coerced) =
                coerce_string_value(s, expected.as_ref(), &prop_schema, params_schema)
            {
                let normalized = if coerced.is_array() || coerced.is_object() {
                    let unrenamed =
                        unrename_tool_args_with_root(&prop_schema, params_schema, &coerced);
                    normalize_json_strings_for_schema(&unrenamed, &prop_schema, params_schema, 0)
                } else {
                    coerced
                };
                out.insert(key, normalized);
            }
            continue;
        }

        let is_matching_container = match (&expected, &value) {
            (Some(ExpectedType::Single(t)), Value::Array(_)) if t == "array" => true,
            (Some(ExpectedType::Single(t)), Value::Object(_)) if t == "object" => true,
            (Some(ExpectedType::Union(ts)), Value::Array(_)) => ts.iter().any(|t| t == "array"),
            (Some(ExpectedType::Union(ts)), Value::Object(_)) => ts.iter().any(|t| t == "object"),
            _ => false,
        };
        if is_matching_container {
            let normalized =
                normalize_json_strings_for_schema(&value, &prop_schema, params_schema, 0);
            out.insert(key, normalized);
        }
    }
    out
}

fn extract_expected_type(schema: &Value, root_schema: &Value) -> Option<ExpectedType> {
    if let Some(t) = schema.get("type") {
        if let Some(single) = t.as_str() {
            return Some(ExpectedType::Single(single.to_owned()));
        }
        if let Some(arr) = t.as_array() {
            let mut types = Vec::new();
            for item in arr {
                if let Some(s) = item.as_str()
                    && !types.iter().any(|seen: &String| seen == s)
                {
                    types.push(s.to_owned());
                }
            }
            return match types.len() {
                0 => None,
                1 => Some(ExpectedType::Single(types.remove(0))),
                _ => Some(ExpectedType::Union(types)),
            };
        }
    }
    union_branch_types(schema, root_schema)
}

fn union_branch_types(schema: &Value, root_schema: &Value) -> Option<ExpectedType> {
    for union_key in ["anyOf", "oneOf"] {
        let Some(branches) = schema.get(union_key).and_then(Value::as_array) else {
            continue;
        };
        if branches.is_empty() {
            continue;
        }
        let mut types = Vec::new();
        for branch in branches {
            let resolved = resolve_local_schema_ref(branch, root_schema);
            let branch_type = resolved.get("type").and_then(Value::as_str)?;
            if branch_type == "string" {
                return None;
            }
            if !types.iter().any(|seen: &String| seen == branch_type) {
                types.push(branch_type.to_owned());
            }
        }
        return match types.len() {
            0 => None,
            1 => Some(ExpectedType::Single(types.remove(0))),
            _ => Some(ExpectedType::Union(types)),
        };
    }
    None
}

fn schema_allows_null(schema: &Value, root_schema: &Value) -> bool {
    if schema
        .as_object()
        .and_then(|obj| obj.get("nullable"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    schema_accepts_kind(schema, "null", root_schema)
}

fn schema_accepts_kind(schema: &Value, kind: &str, root_schema: &Value) -> bool {
    let mut visits = 0usize;
    let mut visited_refs = HashSet::new();
    schema_accepts_kind_inner(schema, kind, root_schema, 0, &mut visits, &mut visited_refs)
}

fn schema_accepts_kind_inner(
    schema: &Value,
    kind: &str,
    root_schema: &Value,
    depth: usize,
    visits: &mut usize,
    visited_refs: &mut HashSet<String>,
) -> bool {
    if depth >= MAX_SCHEMA_DEPTH || *visits >= MAX_SCHEMA_VISITS || !schema.is_object() {
        return false;
    }
    *visits += 1;

    if let Some(ptr) = canonical_local_ref_pointer(schema)
        && !visited_refs.insert(ptr)
    {
        return false;
    }

    let resolved = resolve_local_schema_ref(schema, root_schema);
    if let Some(t) = resolved.get("type") {
        if t.as_str() == Some(kind) {
            return true;
        }
        if t.as_array()
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(kind)))
        {
            return true;
        }
    }
    ["anyOf", "oneOf", "allOf"].iter().any(|union_key| {
        resolved
            .get(*union_key)
            .and_then(Value::as_array)
            .is_some_and(|branches| {
                branches.iter().any(|branch| {
                    schema_accepts_kind_inner(
                        branch,
                        kind,
                        root_schema,
                        depth + 1,
                        visits,
                        visited_refs,
                    )
                })
            })
    })
}

fn normalize_json_strings_for_schema(
    value: &Value,
    schema: &Value,
    root_schema: &Value,
    depth: usize,
) -> Value {
    let mut visits = 0usize;
    normalize_json_strings_inner(value, schema, root_schema, depth, &mut visits)
}

fn normalize_json_strings_inner(
    value: &Value,
    schema: &Value,
    root_schema: &Value,
    depth: usize,
    visits: &mut usize,
) -> Value {
    if depth >= MAX_SCHEMA_DEPTH || *visits >= MAX_SCHEMA_VISITS || !schema.is_object() {
        return value.clone();
    }
    *visits += 1;
    let resolved = resolve_local_schema_ref(schema, root_schema);
    let current = if let Some(s) = value.as_str() {
        let trimmed = s.trim();
        let expects_array = schema_accepts_kind(&resolved, "array", root_schema);
        let expects_object = schema_accepts_kind(&resolved, "object", root_schema);
        let expects_string = schema_accepts_kind(&resolved, "string", root_schema);
        if expects_string
            || !((expects_array && trimmed.starts_with('['))
                || (expects_object && trimmed.starts_with('{')))
        {
            return value.clone();
        }
        let Some(parsed) = parse_strict_json_string(trimmed) else {
            return value.clone();
        };
        if !((parsed.is_array() && expects_array) || (parsed.is_object() && expects_object)) {
            return value.clone();
        }
        unrename_tool_args_with_root(&resolved, root_schema, &parsed)
    } else {
        value.clone()
    };

    match current {
        Value::Array(items) => {
            let Some(items_schema) = resolved.get("items").filter(|v| v.is_object()) else {
                return Value::Array(items);
            };
            Value::Array(
                items
                    .iter()
                    .map(|item| {
                        normalize_json_strings_inner(
                            item,
                            items_schema,
                            root_schema,
                            depth + 1,
                            visits,
                        )
                    })
                    .collect(),
            )
        }
        Value::Object(map) => {
            let Some(props) = resolved.get("properties").and_then(Value::as_object) else {
                return Value::Object(map);
            };
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                let next_v = match props.get(&k) {
                    Some(prop_schema) if prop_schema.is_object() => normalize_json_strings_inner(
                        &v,
                        prop_schema,
                        root_schema,
                        depth + 1,
                        visits,
                    ),
                    _ => v,
                };
                out.insert(k, next_v);
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn coerce_string_value(
    value: &str,
    expected: Option<&ExpectedType>,
    schema: &Value,
    root_schema: &Value,
) -> Option<Value> {
    if schema_allows_null(schema, root_schema)
        && !schema_accepts_kind(schema, "string", root_schema)
        && value.trim().eq_ignore_ascii_case("null")
    {
        return Some(Value::Null);
    }
    let expected = expected?;
    match expected {
        ExpectedType::Single(kind) => coerce_single_kind(value, kind),
        ExpectedType::Union(kinds) => {
            if kinds.iter().any(|k| k == "string") {
                return None;
            }
            kinds.iter().find_map(|kind| coerce_single_kind(value, kind))
        }
    }
}

fn coerce_single_kind(value: &str, kind: &str) -> Option<Value> {
    match kind {
        "integer" => coerce_number(value, true),
        "number" => coerce_number(value, false),
        "boolean" => coerce_boolean(value),
        "array" => parse_strict_json_string(value.trim()).filter(Value::is_array),
        "object" => parse_strict_json_string(value.trim()).filter(Value::is_object),
        "null" => value.trim().eq_ignore_ascii_case("null").then_some(Value::Null),
        _ => None,
    }
}

fn parse_strict_json_string(trimmed: &str) -> Option<Value> {
    if trimmed.is_empty() || trimmed.len() > MAX_COERCED_JSON_STRING_BYTES {
        return None;
    }
    let limits = Limits {
        max_bytes: MAX_COERCED_JSON_STRING_BYTES,
        max_depth: MAX_SCHEMA_DEPTH,
    };
    parse_strict(trimmed.as_bytes(), limits).ok()
}

fn coerce_boolean(value: &str) -> Option<Value> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("true") {
        Some(Value::Bool(true))
    } else if trimmed.eq_ignore_ascii_case("false") {
        Some(Value::Bool(false))
    } else {
        None
    }
}

fn coerce_number(value: &str, integer_only: bool) -> Option<Value> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(exact) = parse_exact_integer(trimmed) {
        return Some(Value::Number(exact));
    }
    if integer_only {
        return None;
    }
    // Reject non-ASCII or Rust-only suffixes; only finite decimal/scientific literals qualify.
    if !is_valid_json_like_number_syntax(trimmed) {
        return None;
    }
    let parsed = trimmed.parse::<f64>().ok()?;
    if !parsed.is_finite() {
        return None;
    }
    // Prevent silent underflow of non-zero literals such as "1e-500" to 0.0.
    if parsed == 0.0 && has_nonzero_significand_digit(trimmed) {
        return None;
    }
    Number::from_f64(parsed).map(Value::Number)
}

fn is_valid_json_like_number_syntax(s: &str) -> bool {
    let rest = s.strip_prefix(['+', '-']).unwrap_or(s);
    if rest.is_empty() {
        return false;
    }
    let (sig, exp_opt) = match rest.find(['e', 'E']) {
        Some(idx) => (&rest[..idx], Some(&rest[idx + 1..])),
        None => (rest, None),
    };
    let (int_part, frac_part) = match sig.find('.') {
        Some(idx) => (&sig[..idx], Some(&sig[idx + 1..])),
        None => (sig, None),
    };
    if int_part.is_empty() && frac_part.is_none_or(str::is_empty) {
        return false;
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if let Some(frac) = frac_part
        && !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    if let Some(exp) = exp_opt {
        let exp_digits = exp.strip_prefix(['+', '-']).unwrap_or(exp);
        if exp_digits.is_empty() || !exp_digits.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    true
}

fn has_nonzero_significand_digit(s: &str) -> bool {
    let rest = s.strip_prefix(['+', '-']).unwrap_or(s);
    let sig = match rest.find(['e', 'E']) {
        Some(idx) => &rest[..idx],
        None => rest,
    };
    sig.bytes().any(|b| matches!(b, b'1'..=b'9'))
}

/// Parse an exact integer string (including exact forms like `"2.0"`, `"1e3"`, `"1.5e2"`,
/// and full-precision 64-bit IDs) into a JSON integer within `i64::MIN..=u64::MAX`.
/// Returns `None` on syntax errors, non-zero fractional parts, or integer overflow.
fn parse_exact_integer(trimmed: &str) -> Option<Number> {
    if !is_valid_json_like_number_syntax(trimmed) {
        return None;
    }
    let (negative, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (false, r)
    } else {
        (false, trimmed)
    };
    let (sig, exp_opt) = match rest.find(['e', 'E']) {
        Some(idx) => (&rest[..idx], Some(&rest[idx + 1..])),
        None => (rest, None),
    };
    let (int_part, frac_part) = match sig.find('.') {
        Some(idx) => (&sig[..idx], &sig[idx + 1..]),
        None => (sig, ""),
    };
    let exp: i64 = match exp_opt {
        None => 0,
        Some(e) => {
            let parsed = e.parse::<i64>().ok()?;
            if parsed.unsigned_abs() > MAX_EXACT_INT_EXP {
                return None;
            }
            parsed
        }
    };
    let frac_trimmed = frac_part.trim_end_matches('0');
    let mut digits = String::with_capacity(int_part.len() + frac_trimmed.len());
    digits.push_str(int_part);
    digits.push_str(frac_trimmed);
    let sig_digits = digits.trim_start_matches('0');
    if sig_digits.is_empty() {
        return Some(Number::from(0i64));
    }

    let frac_len = i64::try_from(frac_trimmed.len()).ok()?;
    let mut net_exp = exp.checked_sub(frac_len)?;
    let sig_no_trailing = sig_digits.trim_end_matches('0');
    let trailing_zeros = i64::try_from(sig_digits.len() - sig_no_trailing.len()).ok()?;
    net_exp = net_exp.checked_add(trailing_zeros)?;
    if net_exp < 0 {
        return None;
    }
    let total_digits = sig_no_trailing.len().checked_add(net_exp as usize)?;
    if total_digits > MAX_U64_DECIMAL_DIGITS {
        return None;
    }

    let mut mag: u128 = 0;
    for b in sig_no_trailing.bytes() {
        mag = mag.checked_mul(10)?.checked_add(u128::from(b - b'0'))?;
    }
    for _ in 0..net_exp {
        mag = mag.checked_mul(10)?;
    }

    if negative {
        let min_abs = (i64::MAX as u128) + 1;
        if mag > min_abs {
            return None;
        }
        let signed = if mag == min_abs {
            i64::MIN
        } else {
            -(mag as i64)
        };
        Some(Number::from(signed))
    } else if mag <= i64::MAX as u128 {
        Some(Number::from(mag as i64))
    } else if mag <= u64::MAX as u128 {
        Some(Number::from(mag as u64))
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
