use crate::common;
use fw_core::{
    json::{JsonError, Limits, parse_strict},
    providers::{Source, inspect, validate},
    redact::scrub_for_export,
};
use serde_json::{Value, json};
use std::fs;

#[test]
fn strict_json_structure_and_order() {
    let parse = |s: &[u8]| parse_strict(s, Limits::default());
    for sample in [
        br#"{"x":[{"k":1,"\u006b":2}]}"#.as_slice(),
        br#"{"k":1,"k":2}"#,
    ] {
        assert_eq!(parse(sample), Err(JsonError::DuplicateKey))
    }
    for bad in [
        b"1 2".as_slice(),
        b"[0,]",
        b"01",
        b"NaN",
        b"Infinity",
        b" [",
        b"{1:0}",
        b"\"\xff\"",
        b"1e999",
        b"\"\\uD800\"",
    ] {
        assert!(parse(bad).is_err(), "{bad:?}")
    }
    let val = parse(br#"{"z":0,"$serde_json::private::Number":"safe","a":1}"#).unwrap();
    assert_eq!(
        val.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["z", "$serde_json::private::Number", "a"]
    );
    assert_eq!(val["$serde_json::private::Number"], "safe");
}
#[test]
fn depth_and_byte_limit_are_inclusive() {
    for n in [127, 128, 129] {
        for (a, b) in [("[", "]"), ("{\"a\":", "}")] {
            let s = format!("{}0{}", a.repeat(n), b.repeat(n));
            let v = parse_strict(
                s.as_bytes(),
                Limits {
                    max_bytes: s.len(),
                    max_depth: usize::MAX,
                },
            );
            assert_eq!(v.is_ok(), n <= 128);
            assert_eq!(
                parse_strict(
                    s.as_bytes(),
                    Limits {
                        max_bytes: s.len() - 1,
                        max_depth: 128
                    }
                ),
                Err(JsonError::Size)
            );
        }
    }
}
#[test]
fn redaction_canaries() {
    let txt = concat!(
        r#"C:\\Users\\example\\x /home/example-user/log /srv/CanaryHome/test
{"password":"short \"CanaryQuoted\" tail"} token=abc
AWS_SECRET_ACCESS_KEY=CanaryEnvKey
SAMPLE_TOKEN="CanaryUnfinished rest
Authorization: Custom CanaryHeader material
proxy-Authorization: Basic CanaryProxy
Cookie: session=CanaryCookie
x-api-key: CanaryApiHeader
session_id=CanarySession user+tag@example.org
"#,
        "ghp_",
        "012345678901234567890123 ",
        "sk-",
        "ant-abcdefghijklm"
    );
    let out = scrub_for_export(txt, Some("/srv/CanaryHome"));
    for canary in ["Canary", "example.org", "0123456789", "abcdefghijk", "=abc"] {
        assert!(!out.contains(canary), "{out}")
    }
    for mark in ["<redacted>", "<session>", "<email>", "%USERPROFILE%"] {
        assert!(out.contains(mark))
    }
    assert!(out.contains(r"%USERPROFILE%\\x ~/log %USERPROFILE%/test"));
    for (text, expected) in [
        (
            "https://example.com/home/page",
            "https://example.com/home/page",
        ),
        ("file:///home/example/log", "file:///~/log"),
        ("/mnt/c/Users/example-user/log", "~/log"),
        ("eyJabcdefgh.eyJabcdefgh.signature", "<redacted>"),
        (
            concat!("-----BEGIN ", "PRIVATE KEY-----\ncanary\n-----END ", "PRIVATE KEY----- ok"),
            "<redacted> ok",
        ),
        ("private_key=canary", "private_key=<redacted>"),
        ("private-key: canary", "private-key: <redacted>"),
    ] {
        assert_eq!(scrub_for_export(text, None), expected);
    }
}
#[test]
fn registry_schema_empty_and_normalization() {
    for v in [
        json!({}),
        json!({"providers":null}),
        json!({"providers":{}}),
    ] {
        assert_eq!(
            serde_json::to_value(validate(&v, |_| false)).unwrap(),
            json!({"schema_version":1,"ok":true,"providers":{},"errors":[]})
        );
    }
    let config = json!({"burn_mode":{"a":true,"b":true},"providers":{
        "a":{"auth_mode":"api_key","protocol":"custom","api_key_env":"METER_KEY","models":["M2","M1"],"base_url":"HTTPS://EXAMPLE.org:00443/v1/","caps":{"weekly_pct":99,"monthly_usd":-0.0}},
        "b":{"auth_mode":"local","protocol":"openai","display_name":"  Local  ","base_url":"http://[::1]:8000/","burn_mode":false,"burn_model_policy":"higher_effort"}
    }});
    let reg = validate(&config, |s| s == "METER_KEY");
    assert!(reg.ok, "{:?}", reg.errors);
    let a = &reg.providers["a"];
    assert!(a.api_key_present && a.burn_mode);
    assert_eq!(a.models, ["M2", "M1"]);
    assert_eq!(a.caps.monthly_usd.unwrap().to_bits(), 0.0_f64.to_bits());
    assert_eq!(a.base_url.as_deref(), Some("https://example.org:443/v1"));
    let b = &reg.providers["b"];
    assert!(!b.burn_mode && b.unmetered);
    assert_eq!(b.display_name.as_deref(), Some("Local"));
    assert_eq!(b.base_url.as_deref(), Some("http://[::1]:8000"));
}
#[test]
fn registry_rejects_invalid_fields_and_redacts_errors() {
    let canary = concat!("sk-", "ant-not-a-real-canary-123456789");
    let good = json!({"protocol":"openai","auth_mode":"subscription"});
    let cases = [
        ("apiKey", json!(canary), "forbidden_secret_field"),
        ("display_name", json!(canary), "embedded_secret"),
        (
            "display_name",
            json!("Example refresh_token=canary"),
            "embedded_secret",
        ),
        (
            "display_name",
            json!("client_secret = canary"),
            "embedded_secret",
        ),
        (
            "display_name",
            json!("my_api_key\t=\tcanary"),
            "embedded_secret",
        ),
        ("display_name", json!("key=canary"), "embedded_secret"),
        (
            "display_name",
            json!("authorization=canary"),
            "embedded_secret",
        ),
        ("caps", json!({"weekly_pct":0.000001}), "invalid_cap_value"),
        ("enabled", json!(1), "invalid_enabled"),
        ("models", json!([true]), "invalid_model"),
        ("caps", json!({"five_hour_pct":true}), "invalid_cap_value"),
        ("caps", json!({"monthly_usd":1000001}), "invalid_cap_value"),
        (
            "burn_model_policy",
            json!("unsupported"),
            "invalid_burn_model_policy",
        ),
        ("schema_version", json!(1.0), "unsupported_schema_version"),
        (canary, Value::Null, "unknown_field"),
    ];
    for (key, val, code) in cases {
        let mut bad = good.clone();
        bad[key] = val;
        let reg = validate(&json!({"providers":{"good":good,"other":bad}}), |_| false);
        assert!(!reg.ok && reg.providers.is_empty());
        assert!(reg.errors.iter().any(|e| e.code == code));
        assert!(!serde_json::to_string(&reg).unwrap().contains(canary));
    }
}
#[test]
fn registry_collection_bounds_and_strict_versions() {
    let mut row = json!({"auth_mode":"subscription","protocol":"cli","models":vec!["same";65]});
    let oversized = validate(&json!({"providers":{"p":row}}), |_| false);
    assert!(!oversized.ok && oversized.providers.is_empty());
    assert_eq!(oversized.errors.len(), 1);
    assert_eq!(oversized.errors[0].code, "too_many_models");
    row["models"] = json!(["M2", "m2"]);
    let duplicate = validate(&json!({"providers":{"p":row}}), |_| false);
    assert!(!duplicate.ok && duplicate.providers.is_empty());
    assert_eq!(duplicate.errors[0].code, "duplicate_model");
    assert_eq!(duplicate.errors[0].path, "providers.p.models[1]");
    row["models"] = json!((0..64).map(|n| format!("m{n}")).collect::<Vec<_>>());
    assert_eq!(
        validate(&json!({"providers":{"p":row}}), |_| false).providers["p"]
            .models
            .len(),
        64
    );
    let providers: serde_json::Map<_, _> =
        (0..65).map(|i| (format!("p{i}"), row.clone())).collect();
    assert_eq!(
        validate(&json!({"providers":providers}), |_| false).errors[0].code,
        "too_many_providers"
    );
    for invalid in [Value::Null, json!(true), json!("1"), json!(1.0)] {
        assert_eq!(
            validate(&json!({"providers_schema_version":invalid}), |_| false).errors[0].code,
            "unsupported_schema_version"
        );
    }
}
#[cfg(windows)]
#[test]
fn inspection_rejects_raw_windows_device_paths() {
    let temp = common::Temp::new();
    let canonical = temp.0.canonicalize().unwrap();
    let config = canonical.join("config.json");
    fs::write(&config, b"{}").unwrap();
    assert!(inspect(config.as_path(), |_| false).ok);
    assert!(fw_core::storage::open_verified_dir(&canonical).is_ok());
    let paths = [
        temp.0.join("NUL"),
        temp.0.join("config.json:alt"),
        temp.0.join("config.json."),
        std::path::PathBuf::from(r"C:config.json"),
        std::path::PathBuf::from(r"\\.\NUL"),
    ];
    for path in paths {
        assert_eq!(
            inspect(path.as_path(), |_| false).errors[0].code,
            "config_unreadable:unsafe_path",
            "{path:?}"
        );
    }
}

#[test]
fn registry_endpoint_boundaries() {
    for (auth, url, ok) in [
        ("local", "http://localhost", true),
        ("local", "https://127.0.0.1", true),
        ("local", "http://127.0.0.2", false),
        ("local", "http://[::]", false),
        ("local", "http://localhost.evil", false),
        ("local", "http://localhost:0", false),
        ("local", "http://[::1]trailing", false),
        ("subscription", "http://localhost", false),
        ("subscription", "https://user:pass@example.org", false),
        ("subscription", "https://example.org/path?", false),
        ("subscription", "https://example.org/#", false),
        ("subscription", "https://example.org\\path", false),
    ] {
        let config =
            json!({"providers":{"test":{"auth_mode":auth,"protocol":"custom","base_url":url}}});
        assert_eq!(validate(&config, |_| false).ok, ok, "{url}");
    }
}
#[test]
fn inspect_bounded_files_and_missing_defaults() {
    let dir = common::Temp::new();
    let path = dir.0.join("config.json");
    assert!(inspect(Source::SkillDir(&dir.0), |_| false).ok);
    let missing = inspect(path.as_path(), |_| false);
    assert_eq!(missing.source, Some("missing"));
    assert!(!missing.ok);
    fs::write(&path, b"{\"providers\":{},\"providers\":{}}").unwrap();
    assert_eq!(inspect(path.as_path(), |_| false).source, Some("error"));
    fs::write(&path, b"{}").unwrap();
    assert_eq!(inspect(path.as_path(), |_| false).source, Some("present"));
    fs::File::create(&path)
        .unwrap()
        .set_len((4 << 20) + 1)
        .unwrap();
    assert_eq!(
        inspect(path.as_path(), |_| false).errors[0].code,
        "config_unreadable:too_large"
    );
}
