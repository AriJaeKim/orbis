//! Schema-guided safe tool-argument coercion and deterministic key unrenaming.
//!
//! Repairs string-typed values that LLMs emit against a tool's JSON Schema (such as
//! `"42"` for integers, `"true"` for booleans, or JSON-encoded strings for objects and
//! arrays) without silently corrupting invalid inputs or overflowing 64-bit integers.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/arg_coercion.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

mod number;

use crate::json::{Limits, parse_strict};
use crate::schema_sanitizer::{
    MAX_SCHEMA_DEPTH, ScopeCache, local_ref_target, resolve_local_schema_ref, schema_id,
};
use number::coerce_number;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Maximum UTF-8 byte length of a single stringified JSON argument eligible for parsing.
pub const MAX_COERCED_JSON_STRING_BYTES: usize = 256 * 1024;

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
    let mut coercer = Coercer::new(params_schema);
    let mut out = coercer.cache.unrename_object(&[params_schema], args, 0);
    // Merged across `$ref`, combinators and conditionals, so no root `properties` is needed.
    let scope = coercer.cache.scope(&[params_schema]);
    for (key, slot) in &mut out {
        let candidates = object_schemas(scope.property(key));
        if candidates.is_empty() {
            continue;
        }
        if let Some(next) = coercer.coerce_property(&candidates, slot, options) {
            *slot = next;
        }
    }
    out
}

fn object_schemas<'a>(schemas: &[&'a Value]) -> Vec<&'a Value> {
    schemas.iter().copied().filter(|s| s.is_object()).collect()
}

/// What one declared schema says about a value.
struct Expectation {
    expected: Option<ExpectedType>,
    allows_null: bool,
    accepts_string: bool,
}

/// Per-call memo over one [`ScopeCache`], which holds the shared visit budget.
struct Coercer<'a> {
    cache: ScopeCache<'a>,
    kinds: HashMap<(usize, &'static str), bool>,
    expectations: HashMap<usize, Rc<Expectation>>,
}

impl<'a> Coercer<'a> {
    fn new(root: &'a Value) -> Self {
        Self {
            cache: ScopeCache::new(root),
            kinds: HashMap::new(),
            expectations: HashMap::new(),
        }
    }

    fn accepts(&mut self, schema: &'a Value, kind: &'static str) -> bool {
        let key = (schema_id(schema), kind);
        if let Some(&known) = self.kinds.get(&key) {
            return known;
        }
        let found = self.accepts_inner(schema, kind, 0, &mut HashSet::new());
        self.kinds.insert(key, found);
        found
    }

    fn accepts_inner(
        &mut self,
        schema: &'a Value,
        kind: &str,
        depth: usize,
        seen_refs: &mut HashSet<usize>,
    ) -> bool {
        let Some(obj) = schema.as_object() else {
            return false;
        };
        if depth >= MAX_SCHEMA_DEPTH || !self.cache.charge() {
            return false;
        }
        let typed = obj.get("type").is_some_and(|t| {
            t.as_str() == Some(kind)
                || t.as_array()
                    .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(kind)))
        });
        // A literal string value (such as `const: "null"`) is a legal string.
        let literal = kind == "string"
            && (obj.get("const").is_some_and(Value::is_string)
                || obj
                    .get("enum")
                    .and_then(Value::as_array)
                    .is_some_and(|vals| vals.iter().any(Value::is_string)));
        if typed || literal {
            return true;
        }
        for union_key in ["anyOf", "oneOf", "allOf"] {
            if let Some(branches) = obj.get(union_key).and_then(Value::as_array) {
                for branch in branches {
                    if self.accepts_inner(branch, kind, depth + 1, seen_refs) {
                        return true;
                    }
                }
            }
        }
        match local_ref_target(schema, self.cache.root()) {
            Some(target) if seen_refs.insert(schema_id(target)) => {
                self.accepts_inner(target, kind, depth + 1, seen_refs)
            }
            _ => false,
        }
    }

    fn expectation(&mut self, schema: &'a Value) -> Rc<Expectation> {
        if let Some(known) = self.expectations.get(&schema_id(schema)) {
            return Rc::clone(known);
        }
        let root = self.cache.root();
        let resolved = resolve_local_schema_ref(schema, root);
        let nullable = resolved.get("nullable").and_then(Value::as_bool) == Some(true);
        let expectation = Rc::new(Expectation {
            expected: extract_expected_type(&resolved, root),
            allows_null: nullable || self.accepts(schema, "null"),
            accepts_string: self.accepts(schema, "string"),
        });
        self.expectations
            .insert(schema_id(schema), Rc::clone(&expectation));
        expectation
    }

    /// Combine every declaration of one property (root combinators can repeat it).
    fn merged_expectation(&mut self, candidates: &[&'a Value]) -> Expectation {
        let mut kinds: Vec<String> = Vec::new();
        let mut allows_null = false;
        let mut accepts_string = false;
        for schema in candidates {
            let one = self.expectation(schema);
            allows_null |= one.allows_null;
            accepts_string |= one.accepts_string;
            let declared = match &one.expected {
                Some(ExpectedType::Single(kind)) => std::slice::from_ref(kind),
                Some(ExpectedType::Union(list)) => list.as_slice(),
                None => &[],
            };
            for kind in declared {
                if !kinds.contains(kind) {
                    kinds.push(kind.clone());
                }
            }
        }
        // When declarations disagree and one takes a string, the string stays.
        if candidates.len() > 1 && accepts_string {
            kinds.clear();
        }
        let expected = match kinds.len() {
            0 => None,
            1 => kinds.pop().map(ExpectedType::Single),
            _ => Some(ExpectedType::Union(kinds)),
        };
        Expectation {
            expected,
            allows_null,
            accepts_string,
        }
    }

    /// `None` leaves the value unchanged.
    fn coerce_property(
        &mut self,
        candidates: &[&'a Value],
        value: &Value,
        options: CoerceOptions,
    ) -> Option<Value> {
        let want = self.merged_expectation(candidates);
        // A truncated schema walk proves nothing, so leave the value alone.
        if self.cache.exhausted() {
            return None;
        }
        let expects_array = matches!(&want.expected, Some(ExpectedType::Single(t)) if t == "array");
        if expects_array && !value.is_null() && !value.is_array() {
            if let Some(coerced) = value.as_str().and_then(|s| coerce_string_value(s, &want)) {
                return Some(self.finish(candidates, coerced));
            }
            return options
                .wrap_bare_array_scalar
                .then(|| Value::Array(vec![value.clone()]));
        }
        if let Some(s) = value.as_str() {
            let coerced = coerce_string_value(s, &want)?;
            return Some(self.finish(candidates, coerced));
        }
        let is_matching_container = match (&want.expected, value) {
            (Some(ExpectedType::Single(t)), Value::Array(_)) => t == "array",
            (Some(ExpectedType::Single(t)), Value::Object(_)) => t == "object",
            (Some(ExpectedType::Union(ts)), Value::Array(_)) => ts.iter().any(|t| t == "array"),
            (Some(ExpectedType::Union(ts)), Value::Object(_)) => ts.iter().any(|t| t == "object"),
            _ => false,
        };
        is_matching_container.then(|| self.normalize(candidates, value.clone(), 0))
    }

    fn finish(&mut self, candidates: &[&'a Value], coerced: Value) -> Value {
        if !(coerced.is_array() || coerced.is_object()) {
            return coerced;
        }
        let unrenamed = self.cache.unrename(candidates, &coerced, 0);
        self.normalize(candidates, unrenamed, 0)
    }

    /// Parse nested JSON-encoded containers where the schema expects a container and
    /// not a string. Instance size is bounded by the caller, so it costs no budget.
    fn normalize(&mut self, candidates: &[&'a Value], value: Value, depth: usize) -> Value {
        if depth >= MAX_SCHEMA_DEPTH || candidates.is_empty() {
            return value;
        }
        let current = match value {
            Value::String(s) => match self.parse_nested(candidates, &s, depth) {
                Some(parsed) => parsed,
                None => return Value::String(s),
            },
            other => other,
        };
        match current {
            Value::Array(items) => {
                let scope = self.cache.scope(candidates);
                Value::Array(
                    items
                        .into_iter()
                        .enumerate()
                        .map(|(index, item)| {
                            let element = object_schemas(scope.element(index));
                            self.normalize(&element, item, depth + 1)
                        })
                        .collect(),
                )
            }
            Value::Object(map) => {
                let scope = self.cache.scope(candidates);
                Value::Object(
                    map.into_iter()
                        .map(|(key, item)| {
                            let declared = object_schemas(scope.property(&key));
                            let next = self.normalize(&declared, item, depth + 1);
                            (key, next)
                        })
                        .collect(),
                )
            }
            other => other,
        }
    }

    fn parse_nested(
        &mut self,
        candidates: &[&'a Value],
        text: &str,
        depth: usize,
    ) -> Option<Value> {
        let trimmed = text.trim();
        let (mut array, mut object, mut string) = (false, false, false);
        for schema in candidates {
            array |= self.accepts(schema, "array");
            object |= self.accepts(schema, "object");
            string |= self.accepts(schema, "string");
        }
        let looks_right =
            (array && trimmed.starts_with('[')) || (object && trimmed.starts_with('{'));
        if string || !looks_right || self.cache.exhausted() {
            return None;
        }
        let parsed = parse_strict_json_string(trimmed)?;
        if !((parsed.is_array() && array) || (parsed.is_object() && object)) {
            return None;
        }
        Some(self.cache.unrename(candidates, &parsed, depth))
    }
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

fn coerce_string_value(value: &str, want: &Expectation) -> Option<Value> {
    if want.allows_null && !want.accepts_string && value.trim().eq_ignore_ascii_case("null") {
        return Some(Value::Null);
    }
    match want.expected.as_ref()? {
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

#[cfg(test)]
mod tests;
