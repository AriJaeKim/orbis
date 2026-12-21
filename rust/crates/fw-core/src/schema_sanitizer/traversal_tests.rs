//! Regressions for schema-context traversal, renaming and unrenaming.

use super::*;
use serde_json::{Value, json};

fn both_ways(schema: &Value, args: &Value) -> [Value; 2] {
    let sanitized = sanitize_parameter_schema_with_map(schema);
    [
        unrename_tool_args(schema, args),
        sanitized.key_map.unrename_value(args),
    ]
}

fn assert_unrenames(schema: &Value, args: Value, expected: Value) {
    let [stateless, mapped] = both_ways(schema, &args);
    assert_eq!(stateless, expected, "stateless: {schema}");
    assert_eq!(mapped, expected, "key map: {schema}");
}

#[test]
fn properties_named_like_literal_keywords_are_walked() {
    let schema = json!({
        "type": "object",
        "properties": {
            "enum": {"type": "object", "properties": {"a.b": {"type": "string"}}},
            "default": {"anyOf": [{"type": "string"}, {"type": "null"}]},
            "const": {"type": ["integer", "null"]},
            "examples": {"type": "object", "properties": {"c.d": {"type": "string"}}},
            "$ref": {"type": "string"}
        }
    });
    let out = sanitize_parameter_schema(&schema);
    assert!(out["properties"]["enum"]["properties"].get("a_b").is_some());
    assert!(out["properties"]["examples"]["properties"].get("c_d").is_some());
    assert_eq!(out["properties"]["default"]["type"], "string");
    assert_eq!(out["properties"]["const"]["type"], "integer");
    // A property literally named `$ref` must not turn its container into a reference.
    assert!(out["properties"].get("default").is_some());
    assert_unrenames(&schema, json!({"enum": {"a_b": "x"}}), json!({"enum": {"a.b": "x"}}));
}

#[test]
fn nullable_collapse_keeps_outer_constraints_and_root_shape() {
    let schema = json!({
        "$defs": {"d": {"type": "string"}},
        "type": "object",
        "properties": {
            "p": {
                "description": "outer",
                "minLength": 2,
                "anyOf": [{"type": "string", "maxLength": 5}, {"type": "null"}]
            }
        },
        "required": ["p"],
        "anyOf": [{"type": "object"}, {"type": "null"}]
    });
    let out = sanitize_parameter_schema(&schema);
    assert_eq!(out["type"], "object");
    assert!(out["$defs"].get("d").is_some());
    assert_eq!(out["required"], json!(["p"]));
    let p = &out["properties"]["p"];
    assert_eq!(p["minLength"], 2);
    assert_eq!(p["maxLength"], 5);
    assert_eq!(p["description"], "outer");
    assert!(p.get("anyOf").is_none());
}

#[test]
fn combinator_branches_cannot_collide_on_an_alias() {
    let schema = json!({
        "type": "object",
        "allOf": [
            {"properties": {"a.b": {"type": "string"}}},
            {"properties": {"a_b": {"type": "string"}, "a/b": {"type": "string"}}}
        ]
    });
    assert_unrenames(
        &schema,
        json!({"a_b_2": "dot", "a_b": "literal", "a_b_3": "slash"}),
        json!({"a.b": "dot", "a_b": "literal", "a/b": "slash"}),
    );
}

#[test]
fn refs_and_dependency_keywords_follow_renamed_keys() {
    let schema = json!({
        "type": "object",
        "properties": {
            "a.b": {"type": "object", "properties": {"c.d": {"type": "string"}}},
            "alias": {"$ref": "#/properties/a.b"},
            "deep": {"$ref": "#/properties/a.b/properties/c.d"},
            "n": {"type": "object", "properties": {"e f": {"type": "string"}}, "required": ["e f"]}
        },
        "dependentRequired": {"a.b": ["n"]},
        "dependencies": {"a.b": ["alias"]},
        "dependentSchemas": {"a.b": {"required": ["a.b"]}}
    });
    let out = sanitize_parameter_schema(&schema);
    assert_eq!(out["properties"]["alias"]["$ref"], "#/properties/a_b");
    assert_eq!(out["properties"]["deep"]["$ref"], "#/properties/a_b/properties/c_d");
    assert_eq!(out["properties"]["n"]["required"], json!(["e_f"]));
    assert_eq!(out["dependentRequired"], json!({"a_b": ["n"]}));
    assert_eq!(out["dependencies"], json!({"a_b": ["alias"]}));
    assert_eq!(out["dependentSchemas"], json!({"a_b": {"required": ["a_b"]}}));
}

#[test]
fn additional_properties_never_applies_to_declared_properties() {
    let schema = json!({
        "type": "object",
        "properties": {"fixed": {"type": "object"}},
        "additionalProperties": {"type": "object", "properties": {"x.y": {"type": "string"}}}
    });
    assert_unrenames(
        &schema,
        json!({"fixed": {"x_y": "keep"}, "extra": {"x_y": "map"}}),
        json!({"fixed": {"x_y": "keep"}, "extra": {"x.y": "map"}}),
    );
}

#[test]
fn type_arrays_keep_object_shape_and_existing_any_of() {
    let schema = json!({
        "type": "object",
        "properties": {
            "p": {"type": ["object", "array"]},
            "q": {
                "type": ["string", "integer"],
                "anyOf": [{"minLength": 1}, {"minimum": 1}]
            }
        }
    });
    let out = sanitize_parameter_schema(&schema);
    assert_eq!(out["properties"]["p"]["anyOf"][0]["properties"], json!({}));
    let q = &out["properties"]["q"];
    assert_eq!(q["anyOf"], json!([{"minLength": 1}, {"minimum": 1}]));
    assert!(q["allOf"].to_string().contains("integer"), "{q}");
}

#[test]
fn bare_shorthand_properties_are_unrenamed() {
    let schema = json!({"properties": {"a.b": "string", "c d": true}});
    assert_unrenames(
        &schema,
        json!({"a_b": "1", "c_d": 2}),
        json!({"a.b": "1", "c d": 2}),
    );
}

#[test]
fn required_is_filtered_only_when_nothing_can_supply_the_key() {
    let ghost = sanitize_parameter_schema(&json!({
        "properties": {"a": {"type": "string"}},
        "required": ["a", "ghost"]
    }));
    assert_eq!(ghost["required"], json!(["a"]));

    for supplier in [
        json!({"additionalProperties": {"type": "string"}}),
        json!({"allOf": [{"properties": {"ghost": {"type": "string"}}}]}),
        json!({"$ref": "#/$defs/base", "$defs": {"base": {"properties": {"ghost": {}}}}}),
    ] {
        let mut nested = supplier.clone();
        nested["type"] = json!("object");
        nested["required"] = json!(["ghost"]);
        let out = sanitize_parameter_schema(&json!({
            "type": "object",
            "properties": {"n": nested},
            "$defs": supplier.get("$defs").cloned().unwrap_or_else(|| json!({}))
        }));
        assert_eq!(out["properties"]["n"]["required"], json!(["ghost"]), "{supplier}");
    }
}

#[test]
fn ref_siblings_are_unrenamed() {
    let schema = json!({
        "type": "object",
        "$defs": {"base": {"type": "object", "properties": {"a.b": {"type": "string"}}}},
        "properties": {"p": {
            "$ref": "#/$defs/base",
            "properties": {"c.d": {"type": "string"}}
        }}
    });
    assert_unrenames(
        &schema,
        json!({"p": {"a_b": "1", "c_d": "2"}}),
        json!({"p": {"a.b": "1", "c.d": "2"}}),
    );
}

#[test]
fn every_supported_applicator_is_unrenamed() {
    let leaf = json!({"type": "object", "properties": {"a.b": {"type": "string"}}});
    let sent = json!({"a_b": "v"});
    let real = json!({"a.b": "v"});
    let cases = [
        (
            json!({"patternProperties": {"^x": leaf}}),
            json!({"x1": sent}),
            json!({"x1": real}),
        ),
        (
            json!({"properties": {"t": {"type": "array", "prefixItems": [{}, leaf]}}}),
            json!({"t": [sent, sent]}),
            json!({"t": [sent, real]}),
        ),
        (
            json!({"properties": {"t": {"type": "array", "items": [leaf], "additionalItems": {}}}}),
            json!({"t": [sent, sent]}),
            json!({"t": [real, sent]}),
        ),
        (
            json!({"if": {"required": ["k"]}, "then": leaf, "else": {"properties": {"c d": {}}}}),
            json!({"a_b": "v", "c_d": 1}),
            json!({"a.b": "v", "c d": 1}),
        ),
        (
            json!({"properties": {"k": {}}, "dependentSchemas": {"k": leaf}}),
            json!({"k": 1, "a_b": "v"}),
            json!({"k": 1, "a.b": "v"}),
        ),
        (
            json!({"oneOf": [leaf, {"type": "object"}]}),
            sent.clone(),
            real.clone(),
        ),
    ];
    for (schema, args, expected) in cases {
        assert_unrenames(&schema, args, expected);
    }
}

#[test]
fn contains_not_property_names_and_content_schema_are_not_unrenamed() {
    // Documented limit: these keywords assert or negate; they do not declare argument keys.
    let leaf = json!({"type": "object", "properties": {"a.b": {}}});
    for schema in [
        json!({"properties": {"t": {"type": "array", "contains": leaf}}}),
        json!({"properties": {"t": {"not": leaf}}}),
        json!({"properties": {"t": {"propertyNames": leaf}}}),
        json!({"properties": {"t": {"type": "string", "contentSchema": leaf}}}),
    ] {
        let args = json!({"t": [{"a_b": 1}]});
        assert_unrenames(&schema, args.clone(), args);
    }
}

#[test]
fn large_instances_do_not_consume_the_schema_budget() {
    let schema = json!({
        "type": "object",
        "properties": {"rows": {"type": "array", "items": {
            "type": "object", "properties": {"a.b": {"type": "integer"}}
        }}}
    });
    let rows = MAX_SCHEMA_VISITS + 1000;
    let out = unrename_tool_args(&schema, &json!({"rows": vec![json!({"a_b": 1}); rows]}));
    let out_rows = out["rows"].as_array().expect("rows");
    assert_eq!(out_rows.len(), rows);
    assert!(out_rows.iter().all(|row| row.get("a.b").is_some()));
}

#[test]
fn one_visit_budget_covers_all_distinct_subschemas() {
    let count = MAX_SCHEMA_VISITS;
    let mut properties = serde_json::Map::new();
    let mut args = serde_json::Map::new();
    for index in 0..count {
        properties.insert(
            format!("p{index}"),
            json!({"anyOf": [{"type": "object", "properties": {"a.b": {}}}]}),
        );
        args.insert(format!("p{index}"), json!({"a_b": index}));
    }
    let schema = json!({"type": "object", "properties": properties});
    let out = unrename_tool_args(&schema, &Value::Object(args));
    let renamed = (0..count)
        .filter(|index| out[format!("p{index}")].get("a.b").is_some())
        .count();
    assert!(renamed > 0 && renamed < count, "renamed {renamed}");
}

#[test]
fn ref_resolution_keeps_sibling_properties() {
    let root = json!({"$defs": {"b": {"type": "object", "properties": {"z": {"type": "string"}}}}});
    let node = json!({"$ref": "#/$defs/b", "properties": {"x.y": {}, "z": {"type": "integer"}}});
    let resolved = resolve_local_schema_ref(&node, &root);
    assert_eq!(
        resolved["properties"],
        json!({"z": {"type": "string"}, "x.y": {}})
    );
}

#[test]
fn reactive_strip_walks_schemas_and_not_property_containers() {
    let mut tools = vec![json!({"type": "function", "function": {"parameters": {
        "type": "object",
        "properties": {
            "default": {"type": "string", "pattern": "^a", "format": "uri"},
            "pattern": {"type": "string"},
            "type": {"type": "string", "enum": ["a/b"]}
        }
    }}})];
    assert_eq!(strip_pattern_and_format(&mut tools), 2);
    assert_eq!(strip_slash_enum(&mut tools), 1);
    let props = &tools[0]["function"]["parameters"]["properties"];
    assert_eq!(props["default"], json!({"type": "string"}));
    assert!(props.get("pattern").is_some());
}
