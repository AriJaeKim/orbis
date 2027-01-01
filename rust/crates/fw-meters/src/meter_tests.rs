use super::*;
use serde_json::{Value, json};

const NOW: f64 = 1_800_000_000.0;
const AGE: Duration = Duration::from_secs(1_800);

fn windows(meter: Meter) -> (Option<Window>, Option<Window>) {
    let MeterLimits::Subscription { five_hour, weekly } = meter.limits else {
        panic!("expected subscription windows");
    };
    (five_hour, weekly)
}

fn claude_fixture(five_hour: Option<Value>) -> Value {
    let mut fixture = json!({
        "observed_at": NOW - 30.0,
        "rate_limits": { "seven_day": { "used_percentage": 32, "resets_at": NOW + 3_000.0 } }
    });
    if let Some(five_hour) = five_hour {
        fixture["rate_limits"]["five_hour"] = five_hour;
    }
    fixture
}

fn claude_windows(fixture: Value) -> (Option<Window>, Option<Window>) {
    windows(claude(fixture.to_string().as_bytes(), NOW, AGE).unwrap())
}

#[test]
fn claude_null_five_hour_is_omitted_and_weekly_survives() {
    let fixture = claude_fixture(Some(Value::Null));
    let result = claude(fixture.to_string().as_bytes(), NOW, AGE).unwrap();
    assert_eq!(
        serde_json::to_value(&result).unwrap()["limits"].get("five_hour"),
        None
    );
    let (five_hour, weekly) = windows(result);
    assert_eq!(five_hour, None);
    assert_eq!(weekly.unwrap().usage_percent, 32.0);
}

#[test]
fn claude_omitted_and_inactive_five_hour_have_the_same_meaning() {
    let omitted = claude_windows(claude_fixture(None));
    let inactive = claude_windows(claude_fixture(Some(json!({"active":false}))));
    let zero_without_reset = claude_fixture(Some(json!({"used_percentage":0,"resets_at":null})));
    let meter = claude(zero_without_reset.to_string().as_bytes(), NOW, AGE).unwrap();
    assert_eq!(omitted, inactive);
    assert_eq!(
        serde_json::to_value(&meter).unwrap()["limits"].get("five_hour"),
        None
    );
    assert_eq!(omitted, windows(meter));
    assert!(omitted.0.is_none());
}

#[test]
fn claude_reset_passed_true_discards_the_persisted_hold() {
    let marked = json!({"reset_passed":true,"used_percentage":100,"resets_at":NOW + 4_000.0});
    let (five_hour, weekly) = claude_windows(claude_fixture(Some(marked)));
    assert_eq!(five_hour, None);
    assert_eq!(weekly.unwrap().usage_percent, 32.0);
}

#[test]
fn claude_reset_at_clock_boundary_expires_without_a_saved_flag() {
    for reset in [NOW - 1.0, NOW] {
        let (five_hour, _) = claude_windows(claude_fixture(Some(
            json!({"used_percentage":99,"resets_at":reset}),
        )));
        assert_eq!(five_hour, None);
    }
}

#[test]
fn claude_current_zero_percent_is_a_known_value() {
    let (five_hour, _) = claude_windows(claude_fixture(Some(json!({
        "used_percentage":0,"resets_at":(NOW + 15.0) * 1000.0
    }))));
    assert_eq!(
        five_hour,
        Some(Window {
            usage_percent: 0.0,
            reset_at: NOW + 15.0
        })
    );
}

#[test]
fn claude_stale_future_and_invalid_clocks_fail_closed() {
    let mut fixture = claude_fixture(None);
    fixture["observed_at"] = json!(NOW - AGE.as_secs_f64() - 1.0);
    assert_eq!(
        claude(fixture.to_string().as_bytes(), NOW, AGE),
        Err(MeterError::Stale)
    );
    fixture["observed_at"] = json!(NOW + 1.0);
    assert_eq!(
        claude(fixture.to_string().as_bytes(), NOW, AGE),
        Err(MeterError::InvalidData)
    );
    assert_eq!(
        poll(MeterSource::Local, f64::NAN, AGE),
        Err(MeterError::InvalidClock)
    );
}

#[test]
fn malformed_or_corrupt_meter_never_returns_a_partial_observation() {
    for window in [
        json!({"used_percentage":101,"resets_at":NOW + 1.0}),
        json!({"used_percentage":101,"resets_at":NOW}),
        json!({"used_percentage":-1,"resets_at":NOW - 1.0}),
        json!({"used_percentage":10,"resets_at":null}),
        json!({"used_percentage":0,"resets_at":null,"active":true}),
        json!({"used_percentage":true,"resets_at":NOW + 1.0}),
        json!({"used_percentage":10,"resets_at":"bad"}),
        json!({"used_percentage":10,"reset_passed":"true","resets_at":NOW + 1.0}),
        json!({"used_percentage":10}),
        json!([]),
    ] {
        let fixture = claude_fixture(Some(window));
        assert_eq!(
            claude(fixture.to_string().as_bytes(), NOW, AGE),
            Err(MeterError::InvalidData)
        );
    }
    for bytes in [
        b"{broken".as_slice(),
        b"[]",
        b"null",
        b"\xff",
        b"{} trailing",
    ] {
        assert_eq!(claude(bytes, NOW, AGE), Err(MeterError::InvalidData));
    }
    assert_eq!(
        claude(&vec![b' '; MAX_QUOTA_RESPONSE_BYTES + 1], NOW, AGE),
        Err(MeterError::InvalidData)
    );
}

#[test]
fn duplicate_recognized_fields_fail_closed() {
    let fixture =
        format!(r#"{{"observed_at":{NOW},"rate_limits":{{"five_hour":null,"five_hour":null}}}}"#);
    assert_eq!(
        claude(fixture.as_bytes(), NOW, AGE),
        Err(MeterError::InvalidData)
    );
    let codex_fixture = format!(
        r#"{{"rateLimits":{{"primary":{{"windowDurationMins":300,"usedPercent":25,"usedPercent":40,"resetsAt":{NOW}}}}}}}"#
    );
    assert_eq!(
        codex(codex_fixture.as_bytes(), NOW),
        Err(MeterError::InvalidData)
    );
}

#[test]
fn codex_uses_named_bucket_and_window_duration_instead_of_slot_order() {
    let fixture = json!({
        "rateLimits": { "primary": { "windowDurationMins": 300, "usedPercent": 99, "resetsAt": NOW + 60.0 }},
        "rateLimitsByLimitId": { "codex": {
            "primary": { "windowDurationMins": 10080, "usedPercent": 40, "resetsAt": NOW + 600.0 },
            "secondary": { "windowDurationMins": 300, "usedPercent": 30, "resetsAt": NOW + 60.0 }
        }}
    });
    let (five_hour, weekly) = windows(codex(fixture.to_string().as_bytes(), NOW).unwrap());
    assert_eq!(five_hour.unwrap().usage_percent, 30.0);
    assert_eq!(weekly.unwrap().usage_percent, 40.0);
}

#[test]
fn codex_saved_null_and_reset_passed_clear_only_the_five_hour_window() {
    let mut fixture = json!({
        "ok":true, "stale":false, "as_of":NOW - 3.0, "checked_at":NOW - 1.0,
        "primary":null, "secondary":{"window_min":10080,"pct":55,"resets_at_epoch":NOW + 3_000.0}
    });
    let first = windows(saved_codex(fixture.to_string().as_bytes(), NOW, AGE).unwrap());
    fixture["primary"] = json!({"window_min":300,"pct":100,"reset_passed":true});
    let second = windows(saved_codex(fixture.to_string().as_bytes(), NOW, AGE).unwrap());
    assert_eq!(first, second);
    assert_eq!(first.0, None);
    assert_eq!(first.1.unwrap().usage_percent, 55.0);
    fixture["primary"] = json!({"window_min":300,"pct":101,"resets_at_epoch":NOW});
    assert_eq!(
        saved_codex(fixture.to_string().as_bytes(), NOW, AGE),
        Err(MeterError::InvalidData)
    );
}

#[test]
fn numeric_windows_deserialize_with_arbitrary_precision() {
    let integer = "18446744073709551617";
    let number: serde_json::Number = serde_json::from_str(integer).unwrap();
    assert_eq!(number.to_string(), integer);

    let bytes = br#"{
        "ok":true, "stale":false, "as_of":1799999997.25, "checked_at":"1799999999.5",
        "primary":{"window_min":300,"pct":12.75,"resets_at_epoch":1.800000060125e12}
    }"#;
    let meter = saved_codex(bytes, NOW, AGE).unwrap();
    assert_eq!(meter.observed_at, NOW - 2.75);
    assert_eq!(
        windows(meter).0,
        Some(Window {
            usage_percent: 12.75,
            reset_at: NOW + 60.125,
        })
    );
}

#[test]
fn codex_duplicate_or_unsupported_durations_fail_closed() {
    let mut fixture = json!({"rateLimits": {
        "primary":{"windowDurationMins":300,"usedPercent":10,"resetsAt":NOW + 600.0},
        "secondary":{"windowDurationMins":300,"usedPercent":25,"resetsAt":NOW + 600.0}
    }});
    assert_eq!(
        codex(fixture.to_string().as_bytes(), NOW),
        Err(MeterError::InvalidData)
    );
    fixture["rateLimits"]["secondary"]["windowDurationMins"] = json!(60);
    assert_eq!(
        codex(fixture.to_string().as_bytes(), NOW),
        Err(MeterError::InvalidData)
    );
}

fn gemini_fixture() -> Value {
    json!({"response":{"groups":[
        {"displayName":"Gemini", "buckets":[
            {"bucketId":"gemini-pro","window":"5h","remainingFraction":0.75,"resetTime":"2027-01-15T09:00:01Z"},
            {"bucketId":"gemini-pro","window":"weekly","remainingFraction":0.25,"resetTime":"2027-01-16T08:00:01Z"}]},
        {"displayName":"Claude", "buckets":[
            {"bucketId":"claude-sonnet","window":"weekly","remainingFraction":0.5,"resetTime":"2027-01-16T08:00:01Z"}]}
    ]}})
}

#[test]
fn antigravity_keeps_gemini_and_claude_buckets_separate() {
    let fixture = gemini_fixture().to_string();
    for (claude, provider, percent) in [
        (false, Provider::Gemini, 75.0),
        (true, Provider::AntigravityClaude, 50.0),
    ] {
        let meter = poll(
            MeterSource::AntigravityBuckets {
                json: fixture.as_bytes(),
                observed_at: NOW,
                claude,
            },
            NOW,
            AGE,
        )
        .unwrap();
        assert_eq!(meter.provider, provider);
        let (short, weekly) = windows(meter);
        assert_eq!(
            short.map(|w| w.usage_percent),
            if claude { None } else { Some(25.0) }
        );
        assert_eq!(weekly.unwrap().usage_percent, percent);
    }
}

#[test]
fn antigravity_skips_a_bucket_without_a_window() {
    let mut fixture = gemini_fixture();
    fixture["response"]["groups"][0]["buckets"][0]
        .as_object_mut()
        .unwrap()
        .remove("window");
    let quota = document(fixture.to_string().as_bytes()).unwrap();
    let (short, weekly) = windows(antigravity(quota, NOW, NOW, false).unwrap());
    assert!(short.is_none());
    assert_eq!(weekly.unwrap().usage_percent, 75.0);
}

#[test]
fn antigravity_rejects_implausible_resets_duplicate_windows_and_invalid_fractions() {
    for (key, value) in [
        ("resetTime", json!("2027-01-16T08:00:01Z")),
        ("remainingFraction", json!(-0.1)),
        ("remainingFraction", json!(true)),
    ] {
        let mut fixture = gemini_fixture();
        fixture["response"]["groups"][0]["buckets"][0][key] = value;
        assert_eq!(
            poll(
                MeterSource::AntigravityBuckets {
                    json: fixture.to_string().as_bytes(),
                    observed_at: NOW,
                    claude: false
                },
                NOW,
                AGE
            ),
            Err(MeterError::InvalidData)
        );
    }
    let mut fixture = gemini_fixture();
    let duplicate = fixture["response"]["groups"][0]["buckets"][0].clone();
    fixture["response"]["groups"][0]["buckets"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    assert_eq!(
        antigravity(
            document(fixture.to_string().as_bytes()).unwrap(),
            NOW,
            NOW,
            false
        ),
        Err(MeterError::InvalidData)
    );
}

#[test]
fn antigravity_rejects_corrupt_expired_bucket_with_valid_weekly_bucket() {
    let mut fixture = gemini_fixture();
    let bucket = &mut fixture["response"]["groups"][0]["buckets"][0];
    bucket["resetTime"] = json!("2027-01-15T08:00:00Z");
    let read = |fixture: &Value| {
        antigravity(
            document(fixture.to_string().as_bytes()).unwrap(),
            NOW,
            NOW,
            false,
        )
    };
    assert_eq!(windows(read(&fixture).unwrap()).0, None);
    fixture["response"]["groups"][0]["buckets"][0]["remainingFraction"] = json!(1.01);
    assert_eq!(read(&fixture), Err(MeterError::InvalidData));
}

#[test]
fn antigravity_cli_requires_proof_of_a_zero_token_usage_command() {
    let mut fixture = json!({
        "status":"SUCCESS", "num_turns":0, "conversation_id":"",
        "usage":{"total_tokens":0,"thinking_tokens":0},
        "command":{"name":"usage","data":gemini_fixture()["response"]},
        "response":"quota table"
    });
    let parse = |input: &Value| antigravity_usage(input.to_string().as_bytes(), NOW, false);
    assert_eq!(
        windows(parse(&fixture).unwrap()).0.unwrap().usage_percent,
        25.0
    );
    fixture["usage"]["thinking_tokens"] = json!(1);
    assert_eq!(parse(&fixture), Err(MeterError::NotSlashCommand));
    fixture["usage"]["thinking_tokens"] = json!(0);
    fixture.as_object_mut().unwrap().remove("command");
    assert_eq!(parse(&fixture), Err(MeterError::NotSlashCommand));
}

#[test]
fn antigravity_cli_transient_failures_are_not_missing_command_proof() {
    for input in [
        b"{malformed".as_slice(),
        br#"{"status":"ERROR"}"#,
        br#"{"status":"ERROR","num_turns":0,"usage":{"total_tokens":0},"command":{"name":"usage"}}"#,
    ] {
        assert_eq!(antigravity_usage(input, NOW, false), Err(MeterError::InvalidData));
    }
    let mut oversized = br#"{"status":"SUCCESS"}"#.to_vec();
    oversized.resize(MAX_QUOTA_RESPONSE_BYTES + 1, b' ');
    assert_eq!(
        antigravity_usage(&oversized, NOW, false),
        Err(MeterError::InvalidData)
    );
    assert_eq!(
        antigravity_usage(br#"{"finished_reason":"print_timeout"}"#, NOW, false),
        Err(MeterError::Timeout)
    );
    assert_eq!(
        antigravity_usage(br#"{"status":"SUCCESS"}"#, f64::NAN, false),
        Err(MeterError::InvalidClock)
    );
    let mut fixture = json!({
        "status":"SUCCESS", "num_turns":0, "usage":{"total_tokens":0},
        "command":{"name":"usage"}, "response":gemini_fixture()["response"],
    });
    // One second past the parser's minute of reset-clock tolerance.
    fixture["response"]["groups"][0]["buckets"][0]["resetTime"] = json!("2027-01-15T13:01:01Z");
    assert_eq!(
        antigravity_usage(fixture.to_string().as_bytes(), NOW, false),
        Err(MeterError::InvalidData)
    );
}

#[test]
fn openai_compatible_relative_reset_uses_header_observation_time() {
    let headers = [
        ("X-RateLimit-Limit-Requests", "100"),
        ("x-ratelimit-remaining-requests", "15"),
        ("x-ratelimit-reset-requests", "1m3s50ms"),
    ];
    let meter = poll(
        MeterSource::Api(ApiHeaders::OpenAi {
            headers: &headers,
            observed_at: NOW - 5.0,
        }),
        NOW,
        AGE,
    )
    .unwrap();
    assert_eq!(meter.provider, Provider::OpenAiCompatible);
    assert_eq!(
        meter.limits,
        MeterLimits::Api {
            requests: Some(Window {
                usage_percent: 85.0,
                reset_at: NOW + 58.05
            }),
            tokens: None,
            input_tokens: None,
            output_tokens: None,
        }
    );
}

#[test]
fn anthropic_compatible_rate_token_dimensions_are_independent() {
    let headers = [
        ("anthropic-ratelimit-input-tokens-limit", "1000"),
        ("anthropic-ratelimit-input-tokens-remaining", "500"),
        (
            "anthropic-ratelimit-input-tokens-reset",
            "2027-01-15T09:00:01+00:00",
        ),
        ("anthropic-ratelimit-output-tokens-limit", "1000"),
        ("anthropic-ratelimit-output-tokens-remaining", "250"),
        (
            "anthropic-ratelimit-output-tokens-reset",
            "2027-01-15T09:00:02Z",
        ),
    ];
    let meter = poll(
        MeterSource::Api(ApiHeaders::Anthropic {
            headers: &headers,
            observed_at: NOW,
        }),
        NOW,
        AGE,
    )
    .unwrap();
    assert_eq!(meter.provider, Provider::AnthropicCompatible);
    let MeterLimits::Api {
        input_tokens,
        output_tokens,
        ..
    } = meter.limits
    else {
        panic!("expected rate limits");
    };
    assert_eq!(input_tokens.unwrap().usage_percent, 50.0);
    assert_eq!(output_tokens.unwrap().usage_percent, 75.0);
}

#[test]
fn byok_missing_expired_and_malformed_headers_do_not_make_fake_quota() {
    let poll_headers = |headers| {
        poll(
            MeterSource::Api(ApiHeaders::OpenAi {
                headers,
                observed_at: NOW - 5.0,
            }),
            NOW,
            AGE,
        )
    };
    assert_eq!(poll_headers(&[]), Err(MeterError::Unavailable));
    let headers = [
        ("x-ratelimit-limit-requests", "100"),
        ("x-ratelimit-remaining-requests", "15"),
        ("x-ratelimit-reset-requests", "2s"),
    ];
    assert_eq!(poll_headers(&headers), Err(MeterError::Unavailable));
    assert_eq!(poll_headers(&headers[..2]), Err(MeterError::InvalidData));
    let malformed = [headers[0], headers[1], (headers[2].0, "3s1m")];
    assert_eq!(poll_headers(&malformed), Err(MeterError::InvalidData));
}

#[test]
fn explicitly_local_models_are_unmetered() {
    let meter = poll(MeterSource::Local, NOW, AGE).unwrap();
    assert_eq!(meter.provider, Provider::Local);
    assert_eq!(meter.limits, MeterLimits::Unmetered);
}
