//! Regressions for collapse conflicts, reference hoisting and conditional scopes.

use super::reshape::MAX_HOISTED_REF_TARGETS;
use super::*;
use serde_json::{Map, Value, json};

fn assert_both(schema: &Value, args: Value, expected: Value) {
    assert_eq!(
        unrename_tool_args(schema, &args),
        expected,
        "stateless: {schema}"
    );
    let mapped = sanitize_parameter_schema_with_map(schema).key_map;
    assert_eq!(mapped.unrename_value(&args), expected, "key map: {schema}");
}

fn property(schema: Value) -> Value {
    let params = json!({"type": "object", "properties": {"p": schema}});
    sanitize_parameter_schema(&params)["properties"]["p"].clone()
}

/// Every local `$ref` in `node` must point at something in `root`.
fn assert_refs_resolve(node: &Value, root: &Value) {
    match node {
        Value::Object(map) => {
            if let Some(reference) = map.get("$ref").and_then(Value::as_str) {
                let pointer = reference.strip_prefix('#').expect("local ref");
                assert!(
                    root.pointer(pointer).is_some(),
                    "dangling {reference} in {root}"
                );
            }
            map.values().for_each(|v| assert_refs_resolve(v, root));
        }
        Value::Array(items) => items.iter().for_each(|v| assert_refs_resolve(v, root)),
        _ => {}
    }
}

#[test]
fn collapse_keeps_unions_that_disagree_with_their_siblings() {
    let length = property(json!({
        "minLength": 8,
        "anyOf": [{"type": "string", "minLength": 2}, {"type": "null"}]
    }));
    assert_eq!(length["minLength"], 8);
    assert_eq!(length["anyOf"][0]["minLength"], 2);

    let listed = property(json!({
        "enum": ["a", null],
        "anyOf": [{"enum": ["a", "b"]}, {"type": "null"}]
    }));
    assert_eq!(listed["enum"], json!(["a", null]));
    assert_eq!(listed["anyOf"][0]["enum"], json!(["a", "b"]));

    let nested = property(json!({
        "properties": {"x": {"maxLength": 1}},
        "anyOf": [{"type": "object", "properties": {"x": {"maxLength": 9}}}, {"type": "null"}]
    }));
    assert!(nested.get("anyOf").is_some(), "{nested}");
}

#[test]
fn collapse_leaves_a_boolean_branch() {
    let out = property(json!({"anyOf": [false, {"type": "null"}]}));
    assert_eq!(out["anyOf"][0], json!(false));
}

#[test]
fn collapse_unions_dependent_required_lists() {
    let out = property(json!({
        "dependentRequired": {"a": ["b"]},
        "anyOf": [{"type": "object", "dependentRequired": {"a": ["c"]}}, {"type": "null"}]
    }));
    assert_eq!(out["dependentRequired"], json!({"a": ["c", "b"]}));
}

#[test]
fn root_required_keeps_keys_declared_in_root_all_of() {
    let schema = json!({
        "type": "object",
        "$defs": {"Base": {"type": "object", "properties": {"c": {}}, "required": ["c"]}},
        "properties": {"a": {"type": "string"}},
        "allOf": [
            {"type": "object", "properties": {"b": {"type": "integer"}}},
            {"$ref": "#/$defs/Base"}
        ],
        "required": ["a", "b"]
    });
    let out = sanitize_parameter_schema(&schema);
    assert_eq!(out["required"], json!(["a", "b", "c"]));
    assert_eq!(out["properties"]["b"], json!({"type": "integer"}));
    assert!(out["properties"].get("c").is_some());
    assert!(out.get("allOf").is_none());
}

#[test]
fn root_required_drops_keys_only_a_stripped_union_declared() {
    let out = sanitize_parameter_schema(&json!({
        "type": "object",
        "anyOf": [{"properties": {"z": {}}}, {"properties": {"y": {}}}],
        "required": ["z"]
    }));
    assert!(out.get("required").is_none(), "empty required must be omitted: {out}");
}

#[test]
fn required_is_filtered_after_collapse_and_sees_branches() {
    let collapsed = sanitize_parameter_schema(&json!({
        "type": "object",
        "required": ["x"],
        "anyOf": [{"type": "object", "properties": {"x": {}}}, {"type": "null"}]
    }));
    assert_eq!(collapsed["required"], json!(["x"]));

    for union in ["anyOf", "oneOf"] {
        let out = property(json!({
            "type": "object",
            "required": ["kind"],
            union: [
                {"properties": {"kind": {"const": "a"}}},
                {"properties": {"kind": {"const": "b"}}}
            ]
        }));
        assert_eq!(out["required"], json!(["kind"]), "{union}");
    }
    let conditional = property(json!({
        "type": "object",
        "required": ["t", "e", "d"],
        "then": {"properties": {"t": {}}},
        "else": {"properties": {"e": {}}},
        "dependentSchemas": {"t": {"properties": {"d": {}}}}
    }));
    assert_eq!(conditional["required"], json!(["t", "e", "d"]));
}

#[test]
fn refs_into_collapsed_or_stripped_paths_stay_resolvable() {
    let schema = json!({
        "type": "object",
        "properties": {
            "p": {"anyOf": [{"type": "string", "properties": {"a.b": {}}}, {"type": "null"}]},
            "q": {"$ref": "#/properties/p/anyOf/0/properties/a.b"},
            "r": {"$ref": "#/oneOf/0"},
            "s": {"$ref": "#/allOf/0/properties/inner"}
        },
        "oneOf": [{"type": "object"}, {"type": "array"}],
        "allOf": [{"properties": {"inner": {"$ref": "#/oneOf/1"}}}]
    });
    let out = sanitize_parameter_schema(&schema);
    assert_refs_resolve(&out, &out);
    assert!(out["properties"]["q"].get("$ref").is_some(), "{out}");
}

#[test]
fn self_referencing_hoist_terminates() {
    let out = sanitize_parameter_schema(&json!({
        "type": "object",
        "properties": {"p": {"$ref": "#/anyOf/0"}},
        "anyOf": [
            {"type": "object", "properties": {"next": {"$ref": "#/anyOf/0"}}},
            {"type": "string"}
        ]
    }));
    assert_refs_resolve(&out, &out);
}

#[test]
fn hoisted_targets_are_capped() {
    let over = MAX_HOISTED_REF_TARGETS + 4;
    let branches: Vec<Value> = (0..over).map(|i| json!({"const": i})).collect();
    let properties: Map<String, Value> = (0..over)
        .map(|i| (format!("p{i}"), json!({"$ref": format!("#/anyOf/{i}")})))
        .collect();
    let out = sanitize_parameter_schema(&json!({
        "type": "object", "properties": properties, "anyOf": branches
    }));
    assert_eq!(
        out["$defs"].as_object().unwrap().len(),
        MAX_HOISTED_REF_TARGETS
    );
    assert_refs_resolve(&out, &out);
}

#[test]
fn ref_siblings_merge_nested_subschemas() {
    let schema = json!({
        "type": "object",
        "$defs": {"Map": {
            "type": "object",
            "additionalProperties": {"type": "object", "properties": {"a.b": {}}},
            "patternProperties": {"^x": {"type": "object", "properties": {"e.f": {}}}}
        }},
        "properties": {"m": {
            "$ref": "#/$defs/Map",
            "additionalProperties": {"type": "object", "properties": {"c.d": {}}},
            "patternProperties": {"^y": {"type": "object", "properties": {"g.h": {}}}}
        }}
    });
    let resolved = resolve_local_schema_ref(&schema["properties"]["m"], &schema);
    let extra = &resolved["additionalProperties"]["properties"];
    assert!(
        extra.get("a.b").is_some() && extra.get("c.d").is_some(),
        "{resolved}"
    );
    assert!(resolved["patternProperties"].get("^x").is_some());
    assert!(resolved["patternProperties"].get("^y").is_some());
    assert_both(
        &schema,
        json!({"m": {"k": {"a_b": 1, "c_d": 2}}}),
        json!({"m": {"k": {"a.b": 1, "c.d": 2}}}),
    );
}

#[test]
fn pattern_properties_apply_only_to_matching_undeclared_keys() {
    let schema = json!({
        "type": "object",
        "properties": {"xfixed": {"type": "object"}},
        "patternProperties": {"^x": {"type": "object", "properties": {"a.b": {}}}}
    });
    assert_both(
        &schema,
        json!({"other": {"a_b": 1}, "xfixed": {"a_b": 2}, "x1": {"a_b": 3}}),
        json!({"other": {"a_b": 1}, "xfixed": {"a_b": 2}, "x1": {"a.b": 3}}),
    );
}

#[test]
fn dependent_schemas_need_their_trigger() {
    let schema = json!({
        "type": "object",
        "properties": {"k.k": {}},
        "dependentSchemas": {
            "k.k": {"properties": {"a.b": {}}, "dependentSchemas": {"a.b": {"properties": {"c.d": {}}}}}
        }
    });
    assert_both(
        &schema,
        json!({"a_b": 1, "c_d": 2}),
        json!({"a_b": 1, "c_d": 2}),
    );
    // Triggered through the sanitized alias, and through the trigger it introduces.
    assert_both(
        &schema,
        json!({"k_k": 0, "a_b": 1, "c_d": 2}),
        json!({"k.k": 0, "a.b": 1, "c.d": 2}),
    );
}
