//! Adversarial redaction suite for `redact::scrub_for_export`, the scrubber behind diagnostics
//! export. Every case checks that the credential is gone, not just that a marker appeared.
//! Fixtures are assembled at runtime so no credential or home path appears literally in source.
//! Tests tagged `[regression]` cover fail-open leaks fixed alongside this suite.
mod common;
use fw_core::{diagnostics::*, redact::scrub_for_export};
use std::{
    fs,
    time::{Duration, Instant},
};

/// Joins fixture parts so scanners never see a whole credential in source.
fn j(parts: &[&str]) -> String {
    parts.concat()
}
fn scrub(text: &str) -> String {
    scrub_for_export(text, None)
}
/// Scrubs `input` and fails if any canary survives; returns the output for further checks.
#[track_caller]
fn assert_gone(input: &str, canaries: &[&str]) -> String {
    let out = scrub(input);
    for c in canaries {
        assert!(
            !out.contains(c),
            "leaked {c:?}\n in: {input:?}\nout: {out:?}"
        );
    }
    out
}

const OPAQUE: &str = "Opaq9ue7Val5ue3X";

fn vendor_tokens() -> Vec<String> {
    vec![
        j(&["sk-", "ant-api03-", "A1b2C3d4E5f6G7h8I9j0"]),
        j(&["sk-", "proj-", "AbCdEfGhIjKlMnOpQrSt12"]),
        j(&["sk-", "or-v1-", "0123456789abcdef0123"]),
        j(&["AIza", "SyA1b2C3d4E5f6G7h8I9j0K"]),
        j(&["GOCSPX-", "A1b2C3d4E5f6G7h8I9j0"]),
        j(&["AKIA", "IOSFODNN7EXAMPLE"]),
        j(&["ASIA", "Z2Y3X4W5V6U7T8S9"]),
        j(&["ghp_", "Z9y8X7w6V5u4T3s2R1q0P9o8"]),
        j(&["gho_", "Z9y8X7w6V5u4T3s2R1q0P9o8"]),
        j(&["github_pat_", "11ABCDEFG0123456789_abcdefghij"]),
        j(&["xoxb-", "1234567890-abcdefghij"]),
        j(&["sk_", "live_", "A1b2C3d4E5f6G7h8"]),
        j(&["rk_", "test_", "A1b2C3d4E5f6G7h8"]),
        j(&["whsec_", "A1b2C3d4E5f6G7h8I9j0"]),
        j(&["hf_", "A1b2C3d4E5f6G7h8I9j0"]),
        j(&["gsk_", "A1b2C3d4E5f6G7h8I9j0"]),
        j(&["pplx-", "A1b2C3d4E5f6G7h8I9j0"]),
        j(&["xai-", "A1b2C3d4E5f6G7h8I9j0"]),
        j(&["r8_", "A1b2C3d4E5f6G7h8I9j0"]),
        j(&["csk-", "A1b2C3d4E5f6G7h8I9j0"]),
    ]
}
fn jwt() -> String {
    j(&[
        "eyJ",
        "hbGciOiJIUzI1NiJ9",
        ".eyJ",
        "zdWIiOiIxMjM0NTY3ODkwIn0",
        ".SflKxwRJSMeKKF2QT4fwpM",
    ])
}
/// The distinctive tail of a token: what must never survive redaction.
fn body(token: &str) -> &str {
    &token[token.len() - 12..]
}

// ---- API keys ----------------------------------------------------------------------------

#[test]
fn vendor_api_keys_are_redacted_in_any_surrounding() {
    for tok in vendor_tokens() {
        for input in [
            tok.clone(),
            format!("key: {tok}"),
            format!("({tok})"),
            format!("'{tok}'"),
            format!("\"{tok}\","),
            format!("<{tok}>"),
            format!("failed for {tok}; retrying"),
            format!("{tok}\r\nnext line"),
        ] {
            let out = assert_gone(&input, &[body(&tok)]);
            assert!(out.contains("<redacted>"), "{out}");
        }
    }
}

#[test]
fn api_key_assignments_redact_opaque_values() {
    for input in [
        format!("api_key={OPAQUE}"),
        format!("API-KEY: {OPAQUE}"),
        format!("x_api_key = '{OPAQUE}'"),
        format!("openai_api_key: \"{OPAQUE}\""),
        format!("private_key={OPAQUE}"),
        format!("secret_access_key: {OPAQUE}"),
        format!("client_secret={OPAQUE}"),
        format!("x-api-key: {OPAQUE}"),
    ] {
        assert_gone(&input, &[OPAQUE]);
    }
}

// ---- Bearer / Basic / JWT ---------------------------------------------------------------

#[test]
fn bearer_and_basic_credentials_are_redacted() {
    let basic = j(&["dXNlcjpw", "YXNzd29yZA=="]);
    for input in [
        format!("Authorization: Bearer {OPAQUE}"),
        format!("authorization: basic {basic}"),
        format!("AUTHORIZATION:Bearer {OPAQUE}"),
        format!("Proxy-Authorization: Basic {basic}"),
        format!("curl -H \"Authorization: Bearer {OPAQUE}\" https://api.example.com"),
        format!("sent bEaReR {OPAQUE} upstream"),
        format!("sent Bearer\t\t{OPAQUE} upstream"),
        format!("{{\"headers\":{{\"Authorization\":\"Bearer {OPAQUE}\"}}}}"),
    ] {
        assert_gone(&input, &[OPAQUE, &basic]);
    }
}

#[test]
fn jwts_are_redacted_bare_in_json_and_in_urls() {
    let t = jwt();
    for input in [
        t.clone(),
        format!("id_token={t}"),
        format!("{{\"jwt\":\"{t}\"}}"),
        format!("https://app.example.com/cb#id={t}&state=s"),
        // Two-segment (unsigned) JWT.
        t.rsplit_once('.').unwrap().0.to_owned(),
    ] {
        assert_gone(&input, &["zdWIiOiIxMjM0", "SflKxwRJSMeKKF2QT4fwpM"]);
    }
}

// ---- URL secrets -------------------------------------------------------------------------

#[test]
fn url_query_secrets_are_redacted_and_other_params_kept() {
    for name in [
        "access_token",
        "refresh_token",
        "id_token",
        "token",
        "api_key",
        "apiKey",
        "client_secret",
        "password",
    ] {
        let input = format!("GET https://api.example.com/v1?page=2&{name}={OPAQUE}&state=ok");
        let out = assert_gone(&input, &[OPAQUE]);
        assert_eq!(
            out,
            format!("GET https://api.example.com/v1?page=2&{name}=<redacted>&state=ok")
        );
    }
    let frag = format!("https://app.example.com/cb#access_token={OPAQUE}&expires_in=3600");
    assert!(assert_gone(&frag, &[OPAQUE]).ends_with("&expires_in=3600"));
}

/// [regression] Userinfo on hosts without a dotted TLD (localhost, single-label, IP, Tailnet
/// MagicDNS short names) used to pass straight through, and passwords holding `$` lost only
/// the part after the `$`.
#[test]
fn url_userinfo_is_redacted_for_every_host_shape() {
    let pw = j(&["hun", "ter2-", OPAQUE]);
    for (prefix, host) in [
        ("https://user:", "localhost:8080/x"),
        ("redis://:", "10.0.0.5:6379/0"),
        ("postgres://admin:", "devbox/db"),
        ("ssh://root:", "100.64.0.10:22"),
        ("https://u:", "node.tail1234.ts.net/api"),
        ("amqp://svc:", "[::1]:5672"),
        ("mongodb+srv://app:", "cluster0.internal/"),
    ] {
        let input = format!("connect {prefix}{pw}@{host} now");
        let out = assert_gone(&input, &[&pw, OPAQUE]);
        let scheme = &prefix[..prefix.find("://").unwrap() + 3];
        assert_eq!(out, format!("connect {scheme}<redacted>@{host} now"));
    }
    for pw in [j(&["pa$$", "w0rd"]), j(&["p%40", "ss!word"])] {
        let out = assert_gone(
            &format!("https://u:{pw}@host.example/"),
            &["w0rd", "ss!word"],
        );
        assert_eq!(out, "https://<redacted>@host.example/");
    }
}

/// [regression] A raw `@` in the password ended the userinfo match at the first `@`, so the
/// rest of the password (and the real host prefix) leaked.
#[test]
fn url_userinfo_with_at_sign_in_password_is_redacted_whole() {
    for (prefix, host) in [
        ("https://u:", "host.example/x"),
        ("redis://:", "devbox:6379/0"),
        ("ssh://root:", "192.0.2.10:22"),
    ] {
        for pw in [
            j(&["p@", OPAQUE]),
            j(&["a@b@", OPAQUE, "@c"]),
            j(&["@", OPAQUE]),
        ] {
            let input = format!("connect {prefix}{pw}@{host} now");
            let out = assert_gone(&input, &[OPAQUE]);
            let scheme = &prefix[..prefix.find("://").unwrap() + 3];
            assert_eq!(out, format!("connect {scheme}<redacted>@{host} now"));
        }
    }
    // An `@` after the path starts is not userinfo and is left alone.
    assert_eq!(
        scrub("https://host.example/u/@name?q=a@b"),
        "https://host.example/u/@name?q=a@b"
    );
}

// ---- Private keys ------------------------------------------------------------------------

fn pem(label: &str, newline: &str) -> String {
    let m = format!("{label}PRIVATE{}", j(&[" ", "KEY"]));
    format!(
        "-----BEGIN {m}-----{newline}MIIBVgIBADANBgkqhkiG9w0BAQEFAASC{newline}AUAwggE8AgEAAkEAq7{newline}-----END {m}-----"
    )
}

#[test]
fn pem_private_keys_are_redacted_whole() {
    for label in ["", "RSA ", "EC ", "OPENSSH ", "ENCRYPTED ", "DSA "] {
        for nl in ["\n", "\r\n"] {
            let input = format!("before\n{}\nafter", pem(label, nl));
            let out = assert_gone(&input, &["MIIBVgIBADAN", "AUAwggE8AgEA", "PRIVATE"]);
            assert_eq!(out, "before\n<redacted>\nafter");
        }
    }
    // A truncated key (no END marker) redacts to the end of the text.
    let cut = pem("RSA ", "\n");
    let cut = &cut[..cut.find("-----END").unwrap()];
    assert_eq!(scrub(&format!("x {cut}")), "x <redacted>");
}

/// [regression] OpenPGP armored private keys end in `KEY BLOCK-----`, which the PEM rule missed.
#[test]
fn pgp_private_key_blocks_are_redacted() {
    let m = j(&["PGP PRIVATE ", "KEY BLOCK"]);
    let input = format!(
        "gpg export:\n-----BEGIN {m}-----\n\nlQOYBGXyz0123ABCDEFGH\n=AbCd\n-----END {m}-----\ndone"
    );
    let out = assert_gone(&input, &["lQOYBGXyz0123", "=AbCd"]);
    assert_eq!(out, "gpg export:\n<redacted>\ndone");
}

// ---- Environment assignments -------------------------------------------------------------

#[test]
fn env_assignments_are_redacted_across_shells() {
    for input in [
        format!("export OPENAI_API_KEY={OPAQUE}"),
        format!("set ANTHROPIC_API_KEY={OPAQUE}"),
        format!("$env:ANTHROPIC_API_KEY = \"{OPAQUE}\""),
        format!("AWS_SECRET_ACCESS_KEY={OPAQUE}"),
        format!("GITHUB_TOKEN='{OPAQUE}'"),
        format!("DB_PASSWORD=\"{OPAQUE} with spaces\""),
        format!("NPM_TOKEN = {OPAQUE}"),
        format!("SECRET_KEY:\t{OPAQUE}"),
        format!("HF_TOKEN={OPAQUE}\nRUST_LOG=debug"),
    ] {
        assert_gone(&input, &[OPAQUE, "with spaces"]);
    }
    // Non-credential assignments stay readable for support.
    assert_eq!(
        scrub("RUST_LOG=debug PATH_SEP=; max_tokens: 4096"),
        "RUST_LOG=debug PATH_SEP=; max_tokens: 4096"
    );
}

/// [regression] Keys whose credential word is glued on without `_`/`-` (camelCase, `PGPASSWORD`,
/// leading underscore) used to pass through, so JSON configs exported `accessToken` values.
#[test]
fn camel_case_and_unseparated_credential_keys_are_redacted() {
    for key in [
        "accessToken",
        "refreshToken",
        "clientSecret",
        "githubToken",
        "dbPassword",
        "PGPASSWORD",
        "xApiKey",
        "_token",
        "__password",
        "sshPrivateKey",
    ] {
        for input in [
            format!("{key}={OPAQUE}"),
            format!("{key}: {OPAQUE}"),
            format!("{{\"{key}\": \"{OPAQUE}\"}}"),
        ] {
            assert_gone(&input, &[OPAQUE]);
        }
    }
}

// ---- Paths, emails, hosts ----------------------------------------------------------------

#[test]
fn windows_and_posix_user_paths_are_masked() {
    let name = "Fixture Person";
    for (input, expected) in [
        (
            j(&["C:\\", "Users\\", name, "\\AppData\\x.log"]),
            "%USERPROFILE%\\AppData\\x.log",
        ),
        (j(&["c:/", "users/", name, "/x"]), "%USERPROFILE%/x"),
        (
            j(&["D:\\\\", "Users\\\\", name, "\\\\x"]),
            "%USERPROFILE%\\\\x",
        ),
        (
            j(&["\\\\?\\C:\\", "Users\\", name, "\\x"]),
            "\\\\?\\%USERPROFILE%\\x",
        ),
        (
            j(&["路径C:\\", "Users\\", name, "\\x"]),
            "路径%USERPROFILE%\\x",
        ),
        (j(&["/", "home/", "fixture/.claude"]), "~/.claude"),
        (j(&["/", "Users/", "fixture/Library"]), "~/Library"),
        (j(&["/mnt/c/", "Users/", "fixture/x"]), "~/x"),
        (j(&["file:///", "home/", "fixture/log"]), "file:///~/log"),
        (j(&["see \"/", "home/", "fixture/a\""]), "see \"~/a\""),
    ] {
        assert_eq!(scrub(&input), expected, "{input:?}");
    }
    // Explicit home outside the standard roots, any slash style and case.
    let home = j(&["/srv/", "CanaryHome"]);
    let out = scrub_for_export(
        &j(&["/srv/", "canaryhome/a ", "\\srv\\", "CanaryHome\\b"]),
        Some(&home),
    );
    assert!(!out.to_lowercase().contains("canaryhome"), "{out}");
    // URLs whose path merely contains /home/ are untouched.
    assert_eq!(
        scrub("https://example.com/home/page"),
        "https://example.com/home/page"
    );
}

#[test]
fn emails_are_masked_including_internal_domains() {
    for input in [
        j(&["first.last+tag", "@example.com"]),
        j(&["OPS", "@Corp.Example.CO.UK"]),
        j(&["ops", "@node1.tail1234.ts.net"]),
        j(&["svc", "@db.corp.internal"]),
        j(&["联系", "alice", "@example.com", "谢谢"]),
    ] {
        let out = assert_gone(&input, &["@"]);
        assert!(out.contains("<email>"), "{out}");
    }
}

#[test]
fn credentials_on_internal_and_tailnet_hosts_are_redacted() {
    for input in [
        format!("{}?token={OPAQUE}", j(&["https://", "node.tail1234", ".ts.net/api"])),
        format!("{}?access_token={OPAQUE}", j(&["http://", "100.64.0.10", ":8080/x"])),
        format!("ssh://root:{OPAQUE}@192.0.2.10"),
        format!(
            "{} Authorization: Bearer {OPAQUE}",
            j(&["http://", "db.corp", ".internal/admin"])
        ),
        format!("{{\"url\":\"redis://:{OPAQUE}@cache.lan:6379\"}}"),
    ] {
        assert_gone(&input, &[OPAQUE]);
    }
}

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
