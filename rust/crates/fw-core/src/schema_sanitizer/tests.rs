use super::*;
use serde_json::json;

#[test]
fn fixes_bare_object_schemas_at_top_and_nested_levels() {
    let raw = json!({
        "type": "object",
        "properties": {
            "meta": { "type": "object" },
            "items_list": {
                "type": "array",
                "items": { "type": "object" }
            },
            "bare_str": "object",
            "primitive_str": "integer",
            "unknown_str": "not_a_type"
        },
        "additionalProperties": { "type": "object" }
    });
    let clean = sanitize_parameter_schema(&raw);
    assert_eq!(clean["type"], "object");
    assert!(clean.get("required").is_none(), "empty required must be omitted: {clean}");
    assert_eq!(
        clean["properties"]["meta"],
        json!({"type": "object", "properties": {}})
    );
    assert_eq!(
        clean["properties"]["items_list"]["items"],
        json!({"type": "object", "properties": {}})
    );
    assert_eq!(
        clean["properties"]["bare_str"],
        json!({"type": "object", "properties": {}})
    );
    assert_eq!(clean["properties"]["primitive_str"], json!({"type": "integer"}));
    assert_eq!(
        clean["properties"]["unknown_str"],
        json!({"type": "object", "properties": {}})
    );
    assert_eq!(
        clean["additionalProperties"],
        json!({"type": "object", "properties": {}})
    );

    // Bare top-level object with no properties omits empty required.
    let bare = json!({ "type": "object", "required": [] });
    assert_eq!(
        sanitize_parameter_schema(&bare),
        json!({ "type": "object", "properties": {} })
    );

    // Non-object parameters in OpenAI tool become minimal valid object schema (OpenAI keeps required: []).
    let tool = json!({
        "type": "function",
        "function": { "name": "ping", "parameters": null }
    });
    let sanitized = sanitize_openai_tool_schemas(&[tool]);
    assert_eq!(
        sanitized[0]["function"]["parameters"],
        json!({ "type": "object", "properties": {}, "required": [] })
    );

    // MCP descriptors omit empty `"required": []` arrays.
    let mcp_tool = json!({
        "name": "ping",
        "inputSchema": { "type": "object", "properties": {}, "required": [] }
    });
    assert_eq!(
        sanitize_mcp_tool_descriptor(&mcp_tool)["inputSchema"],
        json!({ "type": "object", "properties": {} })
    );
}

#[test]
fn resolves_local_json_pointer_refs_with_escapes_arrays_and_siblings() {
    let root = json!({
        "type": "object",
        "$defs": {
            "a/b~c": {
                "type": "object",
                "description": "from-ref",
                "properties": { "id": { "type": "integer" } }
            },
            "chain": { "$ref": "#/$defs/a~1b~0c" },
            "with space": { "type": "string", "minLength": 1 }
        },
        "properties": {
            "union": {
                "anyOf": [
                    { "type": "boolean" },
                    { "type": "null" }
                ]
            },
            "escaped": {
                "$ref": "#/$defs/chain",
                "description": "sibling-loses",
                "title": "sibling-kept"
            },
            "encoded": { "$ref": "#/$defs/with%20space" },
            "arr_ref": { "$ref": "#/properties/union/anyOf/0" }
        }
    });

    let resolved = resolve_local_schema_ref_checked(
        &root["properties"]["escaped"],
        &root,
        MAX_REF_DEPTH,
    )
    .expect("chained ref resolves");
    assert_eq!(resolved["type"], "object");
    assert_eq!(resolved["description"], "from-ref");
    assert_eq!(resolved["title"], "sibling-kept");
    assert!(resolved.get("$ref").is_none());

    let encoded = resolve_local_schema_ref(&root["properties"]["encoded"], &root);
    assert_eq!(encoded, json!({ "type": "string", "minLength": 1 }));

    let arr = resolve_local_schema_ref(&root["properties"]["arr_ref"], &root);
    assert_eq!(arr, json!({ "type": "boolean" }));
}

#[test]
fn ref_resolution_fails_closed_on_cycles_depth_escapes_and_remote_refs() {
    let cyclic = json!({
        "$defs": {
            "a": { "$ref": "#/$defs/b" },
            "b": { "$ref": "#/$defs/a" },
            "self": { "$ref": "#/%24defs/self" },
            "scalar": 42
        },
        "properties": {
            "arr": [ { "type": "string" } ]
        }
    });

    assert_eq!(
        resolve_local_schema_ref_checked(&json!({"$ref": "#/$defs/a"}), &cyclic, MAX_REF_DEPTH),
        Err(SchemaRefError::CycleDetected)
    );
    // Percent-encoded alias cycle is still caught.
    assert_eq!(
        resolve_local_schema_ref_checked(&json!({"$ref": "#/$defs/self"}), &cyclic, MAX_REF_DEPTH),
        Err(SchemaRefError::CycleDetected)
    );
    // Root self-reference cycle (`#` -> `#`).
    let root_cycle = json!({ "$ref": "#" });
    assert_eq!(
        resolve_local_schema_ref_checked(&root_cycle, &root_cycle, MAX_REF_DEPTH),
        Err(SchemaRefError::CycleDetected)
    );
    // Depth limit exceeded.
    let mut chain = Map::new();
    for i in 0..10 {
        chain.insert(format!("n{i}"), json!({ "$ref": format!("#/$defs/n{}", i + 1) }));
    }
    chain.insert("n10".into(), json!({ "type": "string" }));
    let deep_root = json!({ "$defs": chain });
    assert_eq!(
        resolve_local_schema_ref_checked(&json!({"$ref": "#/$defs/n0"}), &deep_root, 5),
        Err(SchemaRefError::MaxDepthExceeded)
    );
    assert_eq!(
        resolve_local_schema_ref_checked(&json!({"$ref": "#/$defs/n0"}), &deep_root, 12)
            .expect("within depth")["type"],
        "string"
    );

    // Remote, anchor, malformed escape, leading-zero index, dangling, non-object target.
    for (bad_ref, expected_err) in [
        ("https://evil.example/schema.json", SchemaRefError::NonLocalRef),
        ("file:///etc/passwd", SchemaRefError::NonLocalRef),
        ("#PlainAnchor", SchemaRefError::MalformedPointer),
        ("#/$defs/bad%ZZ", SchemaRefError::MalformedPointer),
        ("#/$defs/bad~2escape", SchemaRefError::BadEscape),
        ("#/properties/arr/01", SchemaRefError::DanglingRef),
        ("#/$defs/missing", SchemaRefError::DanglingRef),
        ("#/$defs/scalar", SchemaRefError::NonObjectTarget),
    ] {
        let node = json!({ "$ref": bad_ref });
        assert_eq!(
            resolve_local_schema_ref_checked(&node, &cyclic, MAX_REF_DEPTH),
            Err(expected_err),
            "ref={bad_ref}"
        );
        // Fail-closed wrapper returns original node unchanged.
        assert_eq!(resolve_local_schema_ref(&node, &cyclic), node);
    }
}

#[test]
fn drops_ref_adjacent_default_and_top_level_combinators_and_normalizes_unions() {
    let raw = json!({
        "type": "object",
        "anyOf": [{"required": ["a"]}, {"required": ["b"]}],
        "oneOf": [{"required": ["a"]}],
        "allOf": [{"type": "object"}],
        "not": {"required": ["z"]},
        "enum": [{"a": 1}],
        "$defs": {
            "Target": { "type": "string" }
        },
        "properties": {
            "direct_ref": {
                "$ref": "#/$defs/Target",
                "default": "forbidden",
                "description": "kept"
            },
            "nullable_ref": {
                "anyOf": [
                    { "$ref": "#/$defs/Target" },
                    { "type": "null" }
                ],
                "default": null,
                "description": "optional target"
            },
            "nullable_array_type": {
                "type": ["integer", "null"]
            },
            "multi_type": {
                "type": ["number", "string", "null"]
            },
            "legacy_req": {
                "type": "string",
                "required": true
            },
            "legacy_opt": {
                "type": "string",
                "required": false
            }
        },
        "required": ["direct_ref", "ghost_missing_prop"]
    });

    let clean = sanitize_parameter_schema(&raw);
    for forbidden in ["allOf", "anyOf", "oneOf", "enum", "not"] {
        assert!(clean.get(forbidden).is_none(), "top-level {forbidden} must be stripped");
    }
    assert!(clean["properties"]["direct_ref"].get("default").is_none());
    assert_eq!(clean["properties"]["direct_ref"]["$ref"], "#/$defs/Target");
    assert_eq!(clean["properties"]["direct_ref"]["description"], "kept");

    assert!(clean["properties"]["nullable_ref"].get("default").is_none());
    assert_eq!(clean["properties"]["nullable_ref"]["$ref"], "#/$defs/Target");
    assert_eq!(clean["properties"]["nullable_ref"]["nullable"], true);
    assert_eq!(clean["properties"]["nullable_ref"]["description"], "optional target");

    assert_eq!(
        clean["properties"]["nullable_array_type"],
        json!({ "type": "integer", "nullable": true })
    );
    assert_eq!(
        clean["properties"]["multi_type"],
        json!({
            "anyOf": [{ "type": "number" }, { "type": "string" }],
            "nullable": true
        })
    );
    assert!(clean["properties"]["legacy_req"].get("required").is_none());
    assert!(clean["properties"]["legacy_opt"].get("required").is_none());
    assert_eq!(clean["required"], json!(["direct_ref", "legacy_req"]));
}

#[test]
fn sanitizes_64_char_keys_collision_free_and_round_trips_deterministically() {
    let long_a = format!("{}alpha", "a".repeat(64));
    let long_b = format!("{}beta", "a".repeat(64));
    let long_c = format!("{}gamma", "a".repeat(64));
    let original = json!({
        "type": "object",
        "$defs": {
            "Item": {
                "type": "object",
                "properties": {
                    "item.key": { "type": "string" },
                    "item/key": { "type": "integer" }
                },
                "required": ["item.key"]
            }
        },
        "properties": {
            "foo_bar": { "type": "string" },
            "foo.bar": { "type": "string" },
            "foo/bar": { "type": "string" },
            "": { "type": "boolean" },
            "x:y z": {
                "type": "object",
                "properties": {
                    "nested.field": { "type": "integer" }
                },
                "required": ["nested.field"]
            },
            "list": {
                "type": "array",
                "items": { "$ref": "#/$defs/Item" }
            },
            long_a.clone(): { "type": "string" },
            long_b.clone(): { "type": "string" },
            long_c.clone(): { "type": "string" }
        },
        "required": ["foo.bar", "foo/bar", long_b.clone()]
    });

    let first = sanitize_parameter_schema_with_map(&original);
    let second = sanitize_parameter_schema_with_map(&original);
    assert_eq!(first, second, "sanitization and key map must be deterministic");

    let props = first.schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 9, "zero properties lost on collision");
    for key in props.keys() {
        assert!(is_valid_property_key(key), "invalid sanitized key: {key}");
        assert!(key.len() <= MAX_PROPERTY_KEY_LEN);
    }
    // Pre-existing valid key `foo_bar` keeps its name; colliding invalid keys get `_2`, `_3`.
    assert!(props.contains_key("foo_bar"));
    assert!(props.contains_key("foo_bar_2"));
    assert!(props.contains_key("foo_bar_3"));
    assert!(props.contains_key("param"));
    assert_eq!(first.key_map.original_for("foo_bar_2"), Some("foo.bar"));
    assert_eq!(first.key_map.original_for("foo_bar_3"), Some("foo/bar"));
    assert_eq!(first.key_map.original_for("param"), Some(""));

    // Long key collisions stay <= 64 chars.
    let long_a_san = "a".repeat(64);
    let long_b_san = format!("{}_2", "a".repeat(62));
    let long_c_san = format!("{}_3", "a".repeat(62));
    assert_eq!(first.key_map.original_for(&long_a_san), Some(long_a.as_str()));
    assert_eq!(first.key_map.original_for(&long_b_san), Some(long_b.as_str()));
    assert_eq!(first.key_map.original_for(&long_c_san), Some(long_c.as_str()));

    // `required` was remapped to sanitized keys.
    assert_eq!(
        first.schema["required"],
        json!(["foo_bar_2", "foo_bar_3", long_b_san])
    );

    // Model emits arguments using sanitized keys; both `KeyRenameMap` and stateless
    // `unrename_tool_args` must restore every original wire key identically.
    let model_args = json!({
        "foo_bar": "orig",
        "foo_bar_2": "dot",
        "foo_bar_3": "slash",
        "param": true,
        "x_y_z": { "nested_field": 7 },
        "list": [
            { "item_key": "hello", "item_key_2": 99 }
        ],
        long_a_san: "la",
        long_b_san: "lb",
        long_c_san: "lc",
        "unknown_passthrough": 123
    });
    let expected_wire = json!({
        "foo_bar": "orig",
        "foo.bar": "dot",
        "foo/bar": "slash",
        "": true,
        "x:y z": { "nested.field": 7 },
        "list": [
            { "item.key": "hello", "item/key": 99 }
        ],
        long_a: "la",
        long_b: "lb",
        long_c: "lc",
        "unknown_passthrough": 123
    });
    assert_eq!(first.key_map.unrename_value(&model_args), expected_wire);
    assert_eq!(unrename_tool_args(&original, &model_args), expected_wire);
}

#[test]
fn reactive_strips_remove_only_schema_keywords_and_slash_enums() {
    let mut tools = vec![json!({
        "type": "function",
        "function": {
            "name": "search",
            "parameters": {
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "pattern": "^[a-z]+$", "format": "regex" },
                    "model": { "type": "string", "enum": ["NousResearch/Hermes", "other/id"] },
                    "mode": { "type": "string", "enum": ["fast", "deep"] }
                }
            }
        }
    })];
    assert_eq!(strip_pattern_and_format(&mut tools), 2);
    // The property literally named "pattern" survives; only its regex keyword is stripped.
    assert!(tools[0]["function"]["parameters"]["properties"]["pattern"].is_object());
    assert!(tools[0]["function"]["parameters"]["properties"]["pattern"].get("pattern").is_none());
    assert!(tools[0]["function"]["parameters"]["properties"]["pattern"].get("format").is_none());

    assert_eq!(strip_slash_enum(&mut tools), 1);
    assert!(tools[0]["function"]["parameters"]["properties"]["model"].get("enum").is_none());
    assert_eq!(
        tools[0]["function"]["parameters"]["properties"]["mode"]["enum"],
        json!(["fast", "deep"])
    );
}

#[test]
fn adversarial_deep_nesting_does_not_stack_overflow() {
    let mut schema = json!({ "type": "string" });
    let mut deep_args = json!("leaf");
    for _ in 0..120 {
        schema = json!({
            "type": "object",
            "properties": { "a.b": schema }
        });
        deep_args = json!({ "a_b": deep_args });
    }
    let out = sanitize_parameter_schema_with_map(&schema);
    assert_eq!(out.schema["type"], "object");
    assert!(out.schema["properties"].get("a_b").is_some());

    // Sanitization stops fail-closed at MAX_SCHEMA_DEPTH (64), leaving deeper raw keys unwalked.
    let mut cursor = &out.schema;
    let mut renamed_levels = 0usize;
    while let Some(next) = cursor.get("properties").and_then(|p| p.get("a_b")) {
        renamed_levels += 1;
        cursor = next;
    }
    assert!(
        renamed_levels > 0 && renamed_levels <= MAX_SCHEMA_DEPTH,
        "renamed_levels={renamed_levels} must be bounded by MAX_SCHEMA_DEPTH={MAX_SCHEMA_DEPTH}"
    );
    assert!(
        cursor.get("properties").and_then(|p| p.get("a.b")).is_some(),
        "past MAX_SCHEMA_DEPTH, raw key must be preserved fail-closed"
    );

    // Unrenaming 120-level nested args via both KeyRenameMap and stateless unrename_tool_args
    // must succeed without stack overflow and restore keys up to the bounded depth.
    let unrenamed_via_map = out.key_map.unrename_value(&deep_args);
    assert!(unrenamed_via_map.get("a.b").is_some());
    let unrenamed_stateless = unrename_tool_args(&schema, &deep_args);
    assert!(unrenamed_stateless.get("a.b").is_some());
}

#[test]
fn exponential_ref_dag_and_structural_cycles_complete_within_budget() {
    // 40-level branching DAG (`2^40` paths) that would hang without a visit budget.
    let mut defs = Map::new();
    for i in 0..40 {
        let next = format!("#/$defs/n{}", i + 1);
        defs.insert(
            format!("n{i}"),
            json!({
                "type": "object",
                "properties": {
                    "left.branch": { "$ref": next },
                    "right.branch": { "$ref": next }
                }
            }),
        );
    }
    defs.insert(
        "n40".into(),
        json!({ "type": "object", "properties": { "leaf.val": { "type": "string" } } }),
    );
    // Structural self-cycle (`Node -> properties.next -> Node`).
    defs.insert(
        "Node".into(),
        json!({
            "type": "object",
            "properties": {
                "node.id": { "type": "integer" },
                "next": { "$ref": "#/$defs/Node" },
                "alt": { "$ref": "#/$defs/Node" }
            }
        }),
    );

    let dag_schema = json!({
        "type": "object",
        "$defs": defs,
        "properties": {
            "dag": { "$ref": "#/$defs/n0" },
            "tree": { "$ref": "#/$defs/Node" }
        }
    });

    let start = std::time::Instant::now();
    let sanitized = sanitize_parameter_schema_with_map(&dag_schema);
    let unrenamed = unrename_tool_args(
        &dag_schema,
        &json!({
            "tree": {
                "node_id": 1,
                "next": { "node_id": 2 }
            }
        }),
    );
    let elapsed = start.elapsed();
    assert!(
        elapsed.as_millis() < 250,
        "exponential DAG + structural cycle must finish quickly, took {elapsed:?}"
    );
    assert!(sanitized.schema["properties"].get("dag").is_some());
    assert_eq!(unrenamed["tree"]["node.id"], json!(1));
    assert_eq!(unrenamed["tree"]["next"]["node.id"], json!(2));
}

#[test]
fn unrenaming_never_clobbers_explicit_literal_original_keys() {
    let schema = json!({
        "type": "object",
        "properties": {
            "a.b": { "type": "string" },
            "a~b": { "type": "string" }
        }
    });
    let sanitized = sanitize_parameter_schema_with_map(&schema);
    // `a.b` sorts before `a~b`, so `a.b -> a_b` and `a~b -> a_b_2`.
    assert_eq!(sanitized.key_map.original_for("a_b"), Some("a.b"));
    assert_eq!(sanitized.key_map.original_for("a_b_2"), Some("a~b"));

    // Both original and sanitized alias present (`'.' < '_'` and `'~' > '_'`).
    let args = json!({
        "a.b": "literal-dot",
        "a_b": "alias-dot",
        "a~b": "literal-tilde",
        "a_b_2": "alias-tilde"
    });
    let via_map = sanitized.key_map.unrename_value(&args);
    assert_eq!(via_map["a.b"], json!("literal-dot"));
    assert_eq!(via_map["a~b"], json!("literal-tilde"));
    assert!(via_map.get("a_b").is_none());
    assert!(via_map.get("a_b_2").is_none());

    let stateless = unrename_tool_args(&schema, &args);
    assert_eq!(stateless["a.b"], json!("literal-dot"));
    assert_eq!(stateless["a~b"], json!("literal-tilde"));
    assert!(stateless.get("a_b").is_none());
    assert!(stateless.get("a_b_2").is_none());
}

#[test]
fn collision_suffix_assignment_is_lexicographically_deterministic() {
    let mut props_a = Map::new();
    props_a.insert("x/y".into(), json!({ "type": "string" }));
    props_a.insert("x.y".into(), json!({ "type": "string" }));
    props_a.insert("x:y".into(), json!({ "type": "string" }));

    let mut props_b = Map::new();
    props_b.insert("x:y".into(), json!({ "type": "string" }));
    props_b.insert("x.y".into(), json!({ "type": "string" }));
    props_b.insert("x/y".into(), json!({ "type": "string" }));

    let map_a = rename_property_keys(&props_a);
    let map_b = rename_property_keys(&props_b);
    assert_eq!(map_a, map_b);
    // ASCII order: '.' (46) < '/' (47) < ':' (58)
    assert_eq!(map_a.get("x.y").map(String::as_str), Some("x_y"));
    assert_eq!(map_a.get("x/y").map(String::as_str), Some("x_y_2"));
    assert_eq!(map_a.get("x:y").map(String::as_str), Some("x_y_3"));
}

#[test]
fn unrenaming_recurses_into_combinators_and_additional_properties() {
    let schema = json!({
        "type": "object",
        "properties": {
            "union_obj": {
                "anyOf": [
                    {
                        "type": "object",
                        "properties": {
                            "branch.one": { "type": "string" }
                        }
                    },
                    { "type": "null" }
                ]
            },
            "all_obj": {
                "allOf": [
                    {
                        "type": "object",
                        "properties": {
                            "base.key": { "type": "integer" }
                        }
                    },
                    {
                        "type": "object",
                        "properties": {
                            "extra.key": { "type": "boolean" }
                        }
                    }
                ]
            },
            "dyn_map": {
                "type": "object",
                "additionalProperties": {
                    "type": "object",
                    "properties": {
                        "entry.score": { "type": "number" }
                    }
                }
            }
        }
    });
    let sanitized = sanitize_parameter_schema_with_map(&schema);
    let args = json!({
        "union_obj": { "branch_one": "ok" },
        "all_obj": { "base_key": 7, "extra_key": true },
        "dyn_map": {
            "k1": { "entry_score": 0.9 }
        }
    });
    let expected = json!({
        "union_obj": { "branch.one": "ok" },
        "all_obj": { "base.key": 7, "extra.key": true },
        "dyn_map": {
            "k1": { "entry.score": 0.9 }
        }
    });
    assert_eq!(sanitized.key_map.unrename_value(&args), expected);
    assert_eq!(unrename_tool_args(&schema, &args), expected);
}

#[test]
fn sanitization_does_not_mutate_literal_enum_examples_default_or_const_values() {
    let literal_union = json!({ "anyOf": [{ "type": "string" }, { "type": "null" }] });
    let literal_ref = json!({ "$ref": "#/literal", "default": "keep-me" });
    let raw = json!({
        "type": "object",
        "properties": {
            "sample": {
                "type": "object",
                "default": literal_ref,
                "examples": [literal_union, literal_ref],
                "const": literal_ref,
                "enum": [literal_union, literal_ref]
            }
        }
    });
    let clean = sanitize_parameter_schema(&raw);
    let sample = &clean["properties"]["sample"];
    assert_eq!(sample["default"], literal_ref);
    assert_eq!(sample["examples"], json!([literal_union, literal_ref]));
    assert_eq!(sample["const"], literal_ref);
    assert_eq!(sample["enum"], json!([literal_union, literal_ref]));
}
