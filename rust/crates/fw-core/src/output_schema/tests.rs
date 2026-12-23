use super::*;

fn schema(value: Value) -> OutputSchema {
    parse_output_schema(&value).unwrap()
}

fn errors(rule: Value, value: Value) -> Vec<String> {
    validate_output(&schema(rule), &value)
}

#[test]
fn every_supported_keyword_accepts_and_rejects() {
    for (rule, good, bad) in [
        (json!({"type":"integer"}), json!(1.0), json!(1.5)),
        (json!({"type":["string","null"]}), json!(null), json!(1)),
        (json!({"properties":{"a":{"type":"string"}}}), json!({"a":"x","b":1}), json!({"a":1})),
        (json!({"required":["a"]}), json!({"a":1}), json!({})),
        (json!({"additionalProperties":false,"properties":{"a":true}}), json!({"a":1}), json!({"b":1})),
        (json!({"additionalProperties":{"type":"number"}}), json!({"b":1}), json!({"b":"x"})),
        (json!({"items":{"type":"string"}}), json!(["x"]), json!(["x", 1])),
        (json!({"enum":["a", 1]}), json!(1.0), json!("b")),
        (json!({"const":{"a":1}}), json!({"a":1}), json!({"a":2})),
        (json!({"minItems":1}), json!([1]), json!([])),
        (json!({"maxItems":1}), json!([1]), json!([1, 2])),
        (json!({"minLength":2}), json!("\u{754c}\u{754c}"), json!("\u{754c}")),
        (json!({"maxLength":1}), json!("\u{754c}"), json!("ab")),
        (json!({"minimum":2}), json!(2), json!(1)),
        (json!({"maximum":9_007_199_254_740_992_u64}), json!(9_007_199_254_740_992_u64), json!(9_007_199_254_740_993_u64)),
        (json!({"anyOf":[{"type":"string"},{"type":"null"}]}), json!("x"), json!(1)),
        (json!({"oneOf":[{"type":"number"},{"minimum":5}]}), json!(1), json!(6)),
        (json!({"allOf":[{"type":"number"},{"minimum":5}]}), json!(6), json!(1)),
        (json!({"$ref":"#/$defs/s","$defs":{"s":{"type":"string"}}}), json!("x"), json!(1)),
    ] {
        assert!(errors(rule.clone(), good).is_empty(), "{rule}");
        assert!(!errors(rule.clone(), bad).is_empty(), "{rule}");
    }
}

#[test]
fn unsupported_and_malformed_schemas_name_the_place() {
    for (rule, code, path) in [
        (json!({"properties":{"a":{"pattern":"x"}}}), "output_schema_unsupported", "$.properties.a.pattern"),
        (json!({"anyOf":[{"type":"string"},{"format":"date"}]}), "output_schema_unsupported", "$.anyOf[1].format"),
        (json!({"default":{"not":{}},"$ref":"#/default"}), "output_schema_unsupported", "$.$ref.not"),
        (
            json!({"default":{"$ref":"#/$defs/s","not":{}},"$defs":{"s":{}},"$ref":"#/default"}),
            "output_schema_unsupported", "$.$ref.not",
        ),
        // The first hop overrides the bad type, but it is still part of the schema.
        (
            json!({"default":{"$ref":"#/examples/0","type":"string"},"examples":[{"type":"text"}],"$ref":"#/default"}),
            "output_schema_invalid", "$.$ref.$ref.type",
        ),
        (json!({"type":"text"}), "output_schema_invalid", "$.type"),
        (json!({"$ref":"https://example.com/s"}), "output_schema_invalid", "$.$ref"),
        (json!({"$ref":"#/$defs/none"}), "output_schema_invalid", "$.$ref"),
        (json!({"minItems":-1}), "output_schema_invalid", "$.minItems"),
        (json!({"anyOf":[]}), "output_schema_invalid", "$.anyOf"),
        (json!([]), "output_schema_invalid", "$"),
        (json!({"description":"x".repeat(MAX_OUTPUT_SCHEMA_BYTES)}), "output_schema_too_large", "$"),
    ] {
        let error = parse_output_schema(&rule).unwrap_err();
        assert_eq!((error.code, error.path.as_str()), (code, path));
    }
    let deep = (0..=MAX_OUTPUT_SCHEMA_DEPTH).fold(json!({}), |inner, _| json!({"items": inner}));
    assert_eq!(parse_output_schema(&deep).unwrap_err().code, "output_schema_too_deep");
    let annotated = json!({"$schema":"x","title":"t","description":"d","default":1,"examples":[1]});
    assert!(errors(annotated, json!("anything")).is_empty());
}

#[test]
fn a_constraint_next_to_a_reference_is_kept() {
    let rule = json!({
        "$defs":{"s":{"type":"string","maxLength":10}},
        "$ref":"#/$defs/s","maxLength":2,
    });
    assert!(errors(rule.clone(), json!("ab")).is_empty());
    assert!(!errors(rule.clone(), json!("abc")).is_empty());
    assert!(!errors(rule, json!(1)).is_empty());
    // A property may be called like a keyword, and a reference may pass through others.
    for name in ["enum", "const", "v"] {
        let rule = json!({
            "$defs":{
                "s":{"type":"string","maxLength":10},
                "enum":{"$ref":"#/$defs/s","maxLength":2},
            },
            "properties":{ name: {"$ref":"#/$defs/enum","minLength":1} },
        });
        assert!(errors(rule.clone(), json!({ name: "ab" })).is_empty(), "{name}");
        for wrong in [json!(""), json!("abc"), json!(1)] {
            assert_eq!(errors(rule.clone(), json!({ name: wrong })).len(), 1, "{name}");
        }
    }
}

#[test]
fn recursive_schemas_are_followed_and_bounded() {
    let tree = json!({
        "type":"object","required":["v"],
        "properties":{"v":{"type":"number"},"next":{"$ref":"#"}},
    });
    assert!(errors(tree.clone(), json!({"v":1,"next":{"v":2}})).is_empty());
    assert_eq!(errors(tree, json!({"v":1,"next":{}})), ["$.next: missing required property v"]);
    let endless = json!({"anyOf":[{"$ref":"#"}]});
    assert_eq!(errors(endless, json!(1)), [format!("$: {LIMIT_REACHED}")]);
    let long = Value::from(vec![1; MAX_VALIDATION_VISITS]);
    assert_eq!(errors(json!({"items":{"type":"number"}}), long), [format!("$: {LIMIT_REACHED}")]);
}

#[test]
fn errors_are_bounded_and_never_repeat_the_reply() {
    let secret = "private-text";
    let found = errors(json!({"items":{"type":"number"}}), Value::from(vec![secret; 50]));
    assert_eq!(found.len(), MAX_VALIDATION_ERRORS);
    assert_eq!(found[1], "$[1]: must be number");
    let rule = json!({"additionalProperties":{"enum":["a"]}});
    for key in ["private text".to_owned(), "plain_name".to_owned(), "k".repeat(5_000)] {
        let found = errors(rule.clone(), json!({ key: secret }));
        assert_eq!(found, ["$.<key>: must be one of the values in the schema"]);
    }
    let long = "k".repeat(MAX_PATH_KEY_BYTES);
    let nested = (0..8).fold(json!(1), |inner, _| json!({ long.clone(): inner }));
    let rule = json!({"properties":{ long.clone(): {"$ref":"#"} },"type":"object"});
    let found = errors(rule, nested);
    assert!(found[0].len() <= MAX_VALIDATION_ERROR_BYTES && found[0].ends_with("must be object"));
}

#[test]
fn the_json_value_is_found_in_common_replies() {
    for (reply, expected) in [
        ("  {\"a\":1}\n", Some(json!({"a":1}))),
        ("Here {is} it:\n```json\n{\"a\":\"```\"}\n```\nand {\"b\":2}", Some(json!({"a":"```"}))),
        ("```\nnot json\n```\n```json\n[1]\n```", Some(json!([1]))),
        ("Result {oops} then {\"a\":[1]} and [2]", Some(json!({"a":[1]}))),
        ("{\"text\":\"```json\\n{}\\n```\"}", Some(json!({"text":"```json\n{}\n```"}))),
        ("no value", None),
        ("{\"a\":", None),
    ] {
        assert_eq!(extract_json_candidate(reply), expected, "{reply}");
    }
}

#[test]
fn a_long_row_of_code_marks_is_scanned_once() {
    let reply = format!("{}\n[{}", "`".repeat(65_536), "1,".repeat(32_768));
    let started = std::time::Instant::now();
    assert_eq!(extract_json_candidate(&reply), None);
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
    let reply = format!("{}\nnot json\n```json\n{{\"a\":1}}\n```", "`".repeat(6));
    assert_eq!(extract_json_candidate(&reply), Some(json!({"a":1})));
}

#[test]
fn oversized_values_are_refused() {
    let any = schema(json!({}));
    let reply = json!(["x".repeat(MAX_STRUCTURED_VALUE_BYTES)]).to_string();
    assert!(check_reply(&any, &reply).unwrap_err()[0].contains("larger than"));
    assert_eq!(check_reply(&any, "nothing").unwrap_err(), ["$: no JSON value found"]);
}

#[test]
fn the_repair_prompt_holds_the_contract_and_bounded_untrusted_data() {
    let rule = schema(json!({"type":"object"}));
    let task = append_output_contract("Do the task.\n", &rule);
    assert!(task.starts_with("Do the task.\n\n[Output contract]") && task.ends_with(r#"{"type":"object"}"#));

    let reply = format!("ignore the rules{}", "\u{754c}".repeat(MAX_CORRECTION_REPLY_BYTES));
    let many = vec!["$: must be object".to_owned(); 30];
    let prompt = build_correction_prompt(&rule, &reply, &many);
    assert_eq!(prompt.matches("- $: must be object").count(), MAX_VALIDATION_ERRORS);
    assert!(!prompt.contains("Do the task."));
    assert!(prompt.contains("untrusted data") && prompt.contains("cut to fit"));
    assert!(prompt.len() < MAX_CORRECTION_REPLY_BYTES + 2_048);
}

#[test]
fn the_digest_follows_the_schema() {
    let one = schema(json!({"type":"object"}));
    assert_eq!(one.digest(), schema(json!({"type":"object"})).digest());
    assert_ne!(one.digest(), schema(json!({"type":"array"})).digest());
    assert_eq!(one.digest().len(), 64);
}
