//! Regressions for precision, budget accounting and string preservation.

use super::*;
use serde_json::json;

fn one(schema: Value, text: &str) -> Value {
    let params = json!({"type": "object", "properties": {"v": schema}});
    coerce_tool_args(&params, &json!({ "v": text }))["v"].clone()
}

#[test]
fn exponent_literals_beyond_exact_f64_digits_stay_strings() {
    let number = json!({"type": "number"});
    for text in [
        "20000000000000001e3",
        "20000000000000000001e3",
        "1234567890123456e10",
    ] {
        assert_eq!(one(number.clone(), text), json!(text));
    }
    assert_eq!(one(number.clone(), "1e30"), json!(1e30));
    assert_eq!(
        one(number, "123456789012345e10"),
        json!(1_234_567_890_123_450_000_000_000.0)
    );
}

#[test]
fn ref_resolution_spends_the_visit_budget() {
    let mut branches: Vec<Value> = (0..5000).map(|_| json!({"$ref": "#/$defs/I"})).collect();
    let schema = json!({"anyOf": branches});
    let params = json!({
        "type": "object",
        "$defs": {"I": {"type": "integer"}},
        "properties": {"v": schema, "w": {"type": "integer"}}
    });
    let out = coerce_tool_args(&params, &json!({"v": "1", "w": "2"}));
    assert_eq!(out, json!({"v": "1", "w": "2"}));

    branches.truncate(4);
    assert_eq!(one_with_defs(json!({"anyOf": branches}), "7"), json!(7));
}

fn one_with_defs(schema: Value, text: &str) -> Value {
    let params = json!({
        "type": "object", "$defs": {"I": {"type": "integer"}}, "properties": {"v": schema}
    });
    coerce_tool_args(&params, &json!({ "v": text }))["v"].clone()
}

#[test]
fn a_schema_that_accepts_strings_never_rewrites_them() {
    for schema in [
        json!({"type": ["string", "integer"]}),
        json!({"type": "integer", "anyOf": [{"type": "string"}, {"type": "integer"}]}),
    ] {
        assert_eq!(one(schema, "42"), json!("42"));
    }
    for schema in [
        json!({"nullable": true}),
        json!({"anyOf": [{"minLength": 1}, {"type": "null"}]}),
        json!({"oneOf": [{}, {"type": "null"}]}),
    ] {
        assert_eq!(one(schema.clone(), "null"), json!("null"), "{schema}");
    }
    assert_eq!(
        one(
            json!({"anyOf": [{"type": "integer"}, {"type": "null"}]}),
            "null"
        ),
        Value::Null
    );
    assert_eq!(
        one(json!({"type": "integer", "nullable": true}), "null"),
        Value::Null
    );
}

#[test]
fn coercion_follows_dependent_schemas_only_when_triggered() {
    let params = json!({
        "type": "object",
        "properties": {"mode": {}},
        "dependentSchemas": {"mode": {"properties": {"count": {"type": "integer"}}}}
    });
    let idle = coerce_tool_args(&params, &json!({"count": "3"}));
    assert_eq!(idle, json!({"count": "3"}));
    let triggered = coerce_tool_args(&params, &json!({"mode": "x", "count": "3"}));
    assert_eq!(triggered, json!({"mode": "x", "count": 3}));
}
