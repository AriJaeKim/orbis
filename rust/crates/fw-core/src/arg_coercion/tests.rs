use super::*;
use crate::schema_sanitizer::sanitize_parameter_schema_with_map;
use serde_json::json;

#[test]
fn coerces_stringified_scalars_objects_and_arrays_safely() {
    let schema = json!({
        "type": "object",
        "properties": {
            "count": { "type": "integer" },
            "ratio": { "type": "number" },
            "enabled": { "type": "boolean" },
            "disabled": { "type": "boolean" },
            "tags": { "type": "array", "items": { "type": "string" } },
            "meta": { "type": "object", "properties": { "nested": { "type": "object" } } },
            "raw_json_str": { "type": "string" },
            "nullable_id": { "type": ["integer", "null"] }
        }
    });
    let args = json!({
        "count": "42",
        "ratio": "2.75",
        "enabled": " TRUE ",
        "disabled": "false",
        "tags": "[\"a\", \"b\"]",
        "meta": "{\"nested\": \"{\\\"k\\\": 1}\"}",
        "raw_json_str": "{\"keep\": \"as-string\"}",
        "nullable_id": "null"
    });
    let out = coerce_tool_args(&schema, &args);
    assert_eq!(out["count"], json!(42));
    assert_eq!(out["ratio"], json!(2.75));
    assert_eq!(out["enabled"], json!(true));
    assert_eq!(out["disabled"], json!(false));
    assert_eq!(out["tags"], json!(["a", "b"]));
    assert_eq!(out["meta"], json!({ "nested": { "k": 1 } }));
    assert_eq!(out["raw_json_str"], json!("{\"keep\": \"as-string\"}"));
    assert_eq!(out["nullable_id"], Value::Null);
}

#[test]
fn preserves_64_bit_integer_precision_and_rejects_overflow_and_non_finite() {
    let schema = json!({
        "type": "object",
        "properties": {
            "snowflake": { "type": "integer" },
            "snowflake_exp": { "type": "integer" },
            "u64_max": { "type": "integer" },
            "i64_min": { "type": "integer" },
            "exact_float_int": { "type": "integer" },
            "exact_sci_int": { "type": "integer" },
            "overflow_pos": { "type": "integer" },
            "overflow_neg": { "type": "integer" },
            "overflow_sci": { "type": "integer" },
            "underflow_int": { "type": "integer" },
            "decimal_for_int": { "type": "integer" },
            "nan_num": { "type": "number" },
            "inf_num": { "type": "number" },
            "neg_inf_num": { "type": "number" },
            "huge_num": { "type": "number" },
            "underflow_num": { "type": "number" },
            "underscore_int": { "type": "integer" }
        }
    });
    let args = json!({
        "snowflake": "9007199254740993",
        "snowflake_exp": "9007199254740993e0",
        "u64_max": "18446744073709551615",
        "i64_min": "-9223372036854775808",
        "exact_float_int": "2.00",
        "exact_sci_int": "1.5e2",
        "overflow_pos": "18446744073709551616",
        "overflow_neg": "-9223372036854775809",
        "overflow_sci": "1e30",
        "underflow_int": "1e-500",
        "decimal_for_int": "3.14",
        "nan_num": "NaN",
        "inf_num": "Infinity",
        "neg_inf_num": "-inf",
        "huge_num": "1e400",
        "underflow_num": "1e-500",
        "underscore_int": "1_000"
    });

    let out = coerce_tool_args(&schema, &args);
    assert_eq!(out["snowflake"].as_i64(), Some(9_007_199_254_740_993));
    assert_eq!(out["snowflake_exp"].as_i64(), Some(9_007_199_254_740_993));
    assert_eq!(out["u64_max"].as_u64(), Some(u64::MAX));
    assert_eq!(out["i64_min"].as_i64(), Some(i64::MIN));
    assert_eq!(out["exact_float_int"].as_i64(), Some(2));
    assert_eq!(out["exact_sci_int"].as_i64(), Some(150));

    // Invalid, overflowing, non-finite, or underflowing inputs MUST stay untouched strings.
    for untouched in [
        "overflow_pos",
        "overflow_neg",
        "overflow_sci",
        "underflow_int",
        "decimal_for_int",
        "nan_num",
        "inf_num",
        "neg_inf_num",
        "huge_num",
        "underflow_num",
        "underscore_int",
    ] {
        assert_eq!(out[untouched], args[untouched], "field {untouched} must stay untouched");
    }
}

#[test]
fn does_not_corrupt_invalid_booleans_or_malformed_or_mismatched_json() {
    let schema = json!({
        "type": "object",
        "properties": {
            "flag_yes": { "type": "boolean" },
            "flag_one": { "type": "boolean" },
            "obj_bad": { "type": "object" },
            "obj_dup": { "type": "object" },
            "obj_wrong_type": { "type": "object" },
            "arr_wrong_type": { "type": "array" },
            "non_nullable": { "type": "integer" }
        }
    });
    let args = json!({
        "flag_yes": "yes",
        "flag_one": "1",
        "obj_bad": "{broken",
        "obj_dup": "{\"a\": 1, \"a\": 2}",
        "obj_wrong_type": "[1, 2]",
        "arr_wrong_type": "{\"k\": 1}",
        "non_nullable": "null"
    });
    let out = coerce_tool_args(&schema, &args);
    assert_eq!(out, args);
}

#[test]
fn supports_union_branches_refs_and_unrenaming_end_to_end() {
    let original_schema = json!({
        "type": "object",
        "$defs": {
            "Filter": {
                "type": "object",
                "properties": {
                    "min.score": { "type": "number" },
                    "tags": { "type": "array", "items": { "type": "string" } }
                }
            }
        },
        "properties": {
            "search.filter": { "$ref": "#/$defs/Filter" },
            "notify": {
                "anyOf": [
                    { "type": "boolean" },
                    { "type": "array", "items": { "type": "string" } }
                ]
            },
            "str_or_int": {
                "anyOf": [
                    { "type": "string" },
                    { "type": "integer" }
                ]
            },
            "nullable_ref": {
                "anyOf": [
                    { "$ref": "#/$defs/Filter" },
                    { "type": "null" }
                ]
            }
        }
    });
    let sanitized = sanitize_parameter_schema_with_map(&original_schema);
    assert!(sanitized.schema["properties"].get("search_filter").is_some());

    // Model calls tool using the sanitized key and stringified values.
    let model_args = json!({
        "search_filter": "{\"min_score\": 0.5, \"tags\": \"[\\\"rust\\\"]\"}",
        "notify": "true",
        "str_or_int": "42",
        "nullable_ref": "null"
    });
    let coerced = coerce_tool_args(&original_schema, &model_args);
    assert!(coerced.get("search.filter").is_some());
    assert_eq!(coerced["search.filter"]["min.score"], json!(0.5));
    assert_eq!(coerced["search.filter"]["tags"], json!(["rust"]));
    assert_eq!(coerced["notify"], json!(true));
    // Union that accepts string leaves string untouched.
    assert_eq!(coerced["str_or_int"], json!("42"));
    assert_eq!(coerced["nullable_ref"], Value::Null);
}

#[test]
fn bare_array_scalar_wrapping_is_opt_in() {
    let schema = json!({
        "type": "object",
        "properties": {
            "ids": { "type": "array", "items": { "type": "string" } },
            "nullable_ids": { "type": ["array", "null"], "items": { "type": "string" } }
        }
    });
    let args = json!({ "ids": "single", "nullable_ids": "null" });

    let strict = coerce_tool_args(&schema, &args);
    assert_eq!(strict["ids"], json!("single"));
    assert_eq!(strict["nullable_ids"], Value::Null);

    let lenient = coerce_tool_args_with_options(
        &schema,
        &args,
        CoerceOptions {
            wrap_bare_array_scalar: true,
        },
    );
    assert_eq!(lenient["ids"], json!(["single"]));
    assert_eq!(lenient["nullable_ids"], Value::Null);
}

#[test]
fn handles_cyclic_ref_in_coercion_without_infinite_recursion() {
    let cyclic = json!({
        "type": "object",
        "$defs": {
            "Loop": { "$ref": "#/$defs/Loop" }
        },
        "properties": {
            "x": { "$ref": "#/$defs/Loop" },
            "y": { "anyOf": [{ "$ref": "#/$defs/Loop" }, { "type": "integer" }] }
        }
    });
    let args = json!({ "x": "123", "y": "456" });
    let out = coerce_tool_args(&cyclic, &args);
    assert_eq!(out, args);
}

#[test]
fn extreme_exponents_never_panic_and_exceeding_max_exp_stays_untouched() {
    let schema = json!({
        "type": "object",
        "properties": {
            "i64_min_exp": { "type": "integer" },
            "zero_huge_exp": { "type": "integer" },
            "zero_valid_exp": { "type": "integer" },
            "i64_min_exp_num": { "type": "number" }
        }
    });
    let args = json!({
        "i64_min_exp": "1e-9223372036854775808",
        "zero_huge_exp": "0e1001",
        "zero_valid_exp": "0e0",
        "i64_min_exp_num": "1e-9223372036854775808"
    });
    let out = coerce_tool_args(&schema, &args);
    assert_eq!(out["i64_min_exp"], json!("1e-9223372036854775808"));
    assert_eq!(out["zero_huge_exp"], json!("0e1001"));
    assert_eq!(out["zero_valid_exp"], json!(0));
    assert_eq!(out["i64_min_exp_num"], json!("1e-9223372036854775808"));
}

#[test]
fn null_string_is_not_coerced_when_schema_also_accepts_string() {
    let schema = json!({
        "type": "object",
        "$defs": {
            "Text": { "type": "string" }
        },
        "properties": {
            "str_or_null": { "type": ["string", "null"] },
            "nullable_str": { "type": "string", "nullable": true },
            "anyof_str_or_null": { "anyOf": [{ "type": "string" }, { "type": "null" }] },
            "ref_str_or_null": { "anyOf": [{ "$ref": "#/$defs/Text" }, { "type": "null" }] },
            "int_or_null": { "type": ["integer", "null"] },
            "only_null": { "type": "null" }
        }
    });
    let args = json!({
        "str_or_null": "null",
        "nullable_str": "null",
        "anyof_str_or_null": "null",
        "ref_str_or_null": "null",
        "int_or_null": "null",
        "only_null": "null"
    });
    let out = coerce_tool_args(&schema, &args);
    assert_eq!(out["str_or_null"], json!("null"));
    assert_eq!(out["nullable_str"], json!("null"));
    assert_eq!(out["anyof_str_or_null"], json!("null"));
    assert_eq!(out["ref_str_or_null"], json!("null"));
    assert_eq!(out["int_or_null"], Value::Null);
    assert_eq!(out["only_null"], Value::Null);
}

#[test]
fn exponential_ref_dag_in_schema_accepts_kind_completes_within_budget() {
    let mut defs = Map::new();
    for i in 0..40 {
        let next = format!("#/$defs/u{}", i + 1);
        defs.insert(
            format!("u{i}"),
            json!({
                "anyOf": [
                    { "$ref": next },
                    { "$ref": next }
                ]
            }),
        );
    }
    defs.insert("u40".into(), json!({ "type": "object" }));
    let schema = json!({
        "type": "object",
        "$defs": defs,
        "properties": {
            "payload": { "$ref": "#/$defs/u0" }
        }
    });
    let start = std::time::Instant::now();
    let out = coerce_tool_args(&schema, &json!({ "payload": "{\"k\": 1}" }));
    let elapsed = start.elapsed();
    assert!(
        elapsed.as_millis() < 250,
        "exponential DAG in schema_accepts_kind must finish quickly, took {elapsed:?}"
    );
    assert!(out.is_object());
}

#[test]
fn literal_null_strings_survive_coercion() {
    let schema = json!({"type": "object", "properties": {
        "c": {"anyOf": [{"const": "null"}, {"type": "null"}]},
        "e": {"enum": ["null", null]}
    }});
    let args = json!({"c": "null", "e": "null"});
    assert_eq!(coerce_tool_args(&schema, &args), args);
}

#[test]
fn root_combinator_and_additional_properties_only_schemas_are_handled() {
    for schema in [
        json!({"allOf": [{"properties": {"a.b": {"type": "integer"}}}]}),
        json!({"anyOf": [{"properties": {"a.b": {"type": "integer"}}}, {"type": "object"}]}),
    ] {
        assert_eq!(
            coerce_tool_args(&schema, &json!({"a_b": "7"})),
            json!({"a.b": 7}),
            "{schema}"
        );
    }
    let map_only = json!({
        "type": "object",
        "additionalProperties": {"type": "object", "properties": {"a.b": {}}}
    });
    assert_eq!(
        coerce_tool_args(&map_only, &json!({"k": {"a_b": 1}})),
        json!({"k": {"a.b": 1}})
    );
}

#[test]
fn a_string_declaration_in_any_branch_keeps_the_string() {
    let schema = json!({"anyOf": [
        {"properties": {"x": {"type": "integer"}}},
        {"properties": {"x": {"type": "string"}}}
    ]});
    let args = json!({"x": "7"});
    assert_eq!(coerce_tool_args(&schema, &args), args);
}

#[test]
fn numbers_reject_lossy_out_of_range_integral_literals() {
    let schema = json!({"type": "object", "properties": {
        "a": {"type": "number"}, "b": {"type": "number"},
        "c": {"type": "number"}, "d": {"type": "number"}
    }});
    let args = json!({
        "a": "18446744073709551616",
        "b": "-9223372036854775809.0",
        "c": "123456789012345678901e0",
        "d": "1e30"
    });
    let out = coerce_tool_args(&schema, &args);
    assert_eq!(out["a"], args["a"]);
    assert_eq!(out["b"], args["b"]);
    assert_eq!(out["c"], args["c"]);
    assert_eq!(out["d"].as_f64(), Some(1e30));
}

#[test]
fn ref_siblings_guide_coercion() {
    // Nested JSON-encoded containers declared on both sides of the `$ref` are parsed.
    let schema = json!({
        "$defs": {"base": {"type": "object", "properties": {"n": {"type": "array"}}}},
        "type": "object",
        "properties": {"p": {
            "$ref": "#/$defs/base",
            "properties": {"f": {"type": "object"}}
        }}
    });
    assert_eq!(
        coerce_tool_args(&schema, &json!({"p": "{\"n\": \"[3]\", \"f\": \"{}\"}"})),
        json!({"p": {"n": [3], "f": {}}})
    );
}
