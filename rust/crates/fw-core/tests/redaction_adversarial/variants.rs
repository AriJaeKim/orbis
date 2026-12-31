// ---- Adversarial bypass attempts ---------------------------------------------------------

#[test]
fn mixed_case_keys_and_schemes_do_not_bypass() {
    for key in [
        "PASSWORD",
        "PaSsWoRd",
        "Api_Key",
        "API-KEY",
        "ToKeN",
        "Secret_Key",
        "PASSWD",
    ] {
        assert_gone(&format!("{key}={OPAQUE}"), &[OPAQUE]);
    }
    assert_gone(&format!("HTTPS://u:{OPAQUE}@HOST"), &[OPAQUE]);
}

#[test]
fn whitespace_around_separators_does_not_bypass() {
    for sep in [
        "=",
        " = ",
        "\t=\t",
        "  =  ",
        ":",
        " : ",
        "\t:  ",
        "\u{00A0}=\u{00A0}",
        "\u{3000}:\u{3000}",
    ] {
        assert_gone(&format!("password{sep}{OPAQUE}"), &[OPAQUE]);
        assert_gone(&format!("\"api_key\"{sep}\"{OPAQUE}\""), &[OPAQUE]);
    }
}

/// [regression] Format characters (zero-width space/joiner, word joiner, BOM, bidi marks, soft
/// hyphen) around a separator or after `Bearer` hid the value from the rules.
#[test]
fn invisible_format_characters_do_not_bypass() {
    let tok = &vendor_tokens()[0];
    for cf in [
        "\u{200B}", "\u{200D}", "\u{2060}", "\u{FEFF}", "\u{200E}", "\u{202E}", "\u{00AD}",
    ] {
        assert_gone(&format!("password{cf}={cf}{OPAQUE}"), &[OPAQUE]);
        assert_gone(&format!("PASSWORD{cf}: {OPAQUE}"), &[OPAQUE]);
        assert_gone(&format!("Bearer{cf}{OPAQUE}"), &[OPAQUE]);
        assert_gone(&format!("{cf}OPENAI_API_KEY={OPAQUE}"), &[OPAQUE]);
        assert_gone(&format!("{cf}{tok}{cf}"), &[body(tok)]);
    }
}

/// [regression] Format characters around `:`/`=` hid Cookie and Authorization header values,
/// including schemes the Bearer/Basic rule does not know.
#[test]
fn format_characters_around_header_separators_do_not_bypass() {
    for cf in ["\u{200B}", "\u{2060}", "\u{FEFF}", "\u{200E}", "\u{00AD}"] {
        for header in [
            "Cookie",
            "Set-Cookie",
            "Authorization",
            "Proxy-Authorization",
        ] {
            for (before, after) in [(cf, " "), (" ", cf), (cf, cf)] {
                let input = format!("{header}{before}:{after}Custom sid={OPAQUE}");
                let out = assert_gone(&input, &[OPAQUE]);
                assert!(out.contains("<redacted>"), "{out}");
            }
            assert_gone(&format!("{header}{cf}={cf}{OPAQUE}"), &[OPAQUE]);
        }
    }
}

/// [regression] Unicode `\b` sees no boundary between a letter like 是 or é and a token glued
/// to it, so CJK prose (no spaces) or accented text leaked tokens and key assignments.
#[test]
fn multibyte_text_adjacent_to_secrets_does_not_bypass() {
    let toks = vendor_tokens();
    for glue in ["是", "密钥", "é", "Ж", "ß", "🔑", "→", "ｶ"] {
        for tok in &toks {
            let out = assert_gone(&format!("{glue}{tok}{glue}"), &[body(tok)]);
            assert!(
                out.starts_with(glue) && out.ends_with(glue),
                "UTF-8 context lost: {out}"
            );
        }
        assert_gone(&format!("{glue}{}", jwt()), &["zdWIiOiIxMjM0"]);
        assert_gone(&format!("{glue}password={OPAQUE}"), &[OPAQUE]);
        assert_gone(&format!("{glue}API_KEY={OPAQUE}"), &[OPAQUE]);
        assert_gone(&format!("{glue}Bearer {OPAQUE}"), &[OPAQUE]);
        assert_gone(&format!("{glue}https://u:{OPAQUE}@host"), &[OPAQUE]);
        assert_gone(&format!("token={OPAQUE}{glue}"), &[OPAQUE]);
    }
}

#[test]
fn nested_json_text_is_redacted_at_every_depth() {
    let tok = &vendor_tokens()[7];
    let doc = serde_json::json!({
        "providers": {
            "anthropic": {"api_key": OPAQUE, "headers": [{"Authorization": format!("Bearer {OPAQUE}")}]},
            "list": [[{"deep": {"clientSecret": OPAQUE, "note": format!("leaked {tok}")}}]],
        },
        "events": [{"msg": format!("password={OPAQUE}")}],
    });
    for text in [
        serde_json::to_string(&doc).unwrap(),
        serde_json::to_string_pretty(&doc).unwrap(),
    ] {
        assert_gone(&text, &[OPAQUE, body(tok)]);
    }
}

/// [regression] JSON serialized inside a JSON string (`{\"password\":\"x\"}`), at any depth of
/// escaping, put a backslash between the key and its quote and leaked the value.
#[test]
fn escaped_json_inside_strings_is_redacted() {
    let inner =
        serde_json::json!({"password": OPAQUE, "accessToken": OPAQUE, "Authorization": OPAQUE});
    let once = serde_json::to_string(&inner).unwrap();
    let twice = serde_json::to_string(&once).unwrap();
    let thrice = serde_json::to_string(&twice).unwrap();
    for text in [&once, &twice, &thrice, &format!("{{\"body\":{twice}}}")] {
        assert_gone(text, &[OPAQUE]);
    }
}

/// [regression] Inside escaped JSON an escaped quote in the value (`\"a\\\"b\"`) ended the
/// match early, so everything after the embedded quote leaked.
#[test]
fn escaped_quotes_inside_escaped_json_values_do_not_leak() {
    for pw in [
        j(&["a\"", OPAQUE]),
        j(&["\"", OPAQUE, "\""]),
        j(&["x\"y\"", OPAQUE]),
    ] {
        let inner = serde_json::json!({"password": pw, "user": "kept"});
        let once = serde_json::to_string(&inner).unwrap();
        let twice = serde_json::to_string(&once).unwrap();
        let thrice = serde_json::to_string(&twice).unwrap();
        for text in [&once, &twice, &thrice] {
            let out = assert_gone(text, &[OPAQUE]);
            assert!(out.contains("kept"), "over-redacted the next field: {out}");
        }
    }
}

#[test]
fn scrubbing_is_idempotent() {
    let tok = &vendor_tokens()[0];
    let input = format!(
        "{tok} password={OPAQUE} Bearer {OPAQUE} {} https://u:p@h/x {}",
        j(&["a", "@example.com"]),
        j(&["C:\\", "Users\\", "Fixture\\x"])
    );
    let once = scrub(&input);
    assert_eq!(scrub(&once), once);
}

// ---- Linear time on hostile inputs -------------------------------------------------------

/// Pathological shapes for backtracking engines; 1 MiB each must finish fast even in a debug
/// build. A quadratic scan of 1 MiB would take minutes, so the budget catches it with no flake.
#[test]
fn hostile_long_inputs_scrub_in_linear_time() {
    const SIZE: usize = 1 << 20;
    const BUDGET: Duration = Duration::from_secs(10);
    let fill = |unit: &str| unit.repeat(SIZE / unit.len());
    let begin = j(&["-----BEGIN RSA PRIVATE ", "KEY-----\n"]);
    let cases = [
        fill("a"),
        fill("a."),
        fill("a@"),
        fill("a-"),
        fill("_"),
        fill("password"),
        fill("password="),
        fill("token:\""),
        fill("\\\""),
        fill("sk-"),
        fill("eyJ."),
        fill("Bearer "),
        fill("https://"),
        fill("x://a@"),
        fill("/home/"),
        fill("C:\\Users\\"),
        fill("是"),
        fill("\u{200B}"),
        format!("{begin}{}", fill("A")),
        format!("{}{OPAQUE}", fill("x_")),
    ];
    for input in &cases {
        let start = Instant::now();
        let out = scrub(input);
        let took = start.elapsed();
        assert!(
            took < BUDGET,
            "{:?}... took {took:?} for {} bytes",
            &input[..16.min(input.len())],
            input.len()
        );
        // Markers may be longer than what they replace (`a` -> `<redacted>`), but only by a
        // bounded factor.
        assert!(
            out.len() <= 3 * input.len(),
            "output blew up: {}",
            out.len()
        );
    }
    // A secret at the very end of a huge benign prefix is still found.
    let tail = format!("{}password={OPAQUE}", fill("lorem ipsum "));
    assert!(!scrub(&tail).contains(OPAQUE));
}

// ---- End to end through the diagnostics exporter -----------------------------------------

#[test]
fn diagnostics_bundle_has_no_adversarial_canaries() {
    let t = common::Temp::new();
    let skill = t.0.join("skill");
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    let tok = &vendor_tokens()[0];
    let pgp = j(&["PGP PRIVATE ", "KEY BLOCK"]);
    let escaped = serde_json::to_string(&serde_json::json!({"password": OPAQUE})).unwrap();
    let config = serde_json::json!({
        "providers": [{"accessToken": OPAQUE, "nested": {"clientSecret": OPAQUE}}],
        "db": format!("postgres://admin:{OPAQUE}@devbox/db"),
        "raw_body": escaped,
        "note": format!("密钥是{tok}"),
    });
    fs::write(
        skill.join("config.json"),
        serde_json::to_vec_pretty(&config).unwrap(),
    )
    .unwrap();
    let events = format!(
        "{{\"seq\":1,\"msg\":\"Bearer\\u200b{OPAQUE}\"}}\n\
         plain 令牌{tok}\n\
         -----BEGIN {pgp}-----\n\
         lQOYBGXyz0123ABCDEFGH\n\
         -----END {pgp}-----\n\
         PGPASSWORD={OPAQUE}\n"
    );
    fs::write(daemon.join("events.jsonl"), events).unwrap();
    // Not valid JSON: exercises the raw-text fallback.
    fs::write(
        daemon.join("status.json"),
        format!("{{broken ssh://root:{OPAQUE}@192.0.2.10"),
    )
    .unwrap();
    let out = t.0.join("out").join("bundle.zip");
    let opts = ExportOptions {
        exported_at: Some("2026-01-02T03:04:05+00:00".to_owned()),
        home: Some(j(&["C:\\", "Users\\", "Fixture"])),
        ..ExportOptions::default()
    };
    export_diagnostics(&skill, &out, &opts).unwrap();
    // The bundle is a stored (uncompressed) zip, so a byte search covers every entry.
    let bytes = fs::read(&out).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    for canary in [OPAQUE, body(tok), "lQOYBGXyz0123"] {
        assert!(!text.contains(canary), "bundle leaked {canary:?}");
    }
    assert!(text.contains("<redacted>"));
}
