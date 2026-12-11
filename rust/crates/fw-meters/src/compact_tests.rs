use super::*;
use serde_json::json;

const NOW: f64 = 1_800_000_000.0;

fn sub(five_hour: Option<Window>, weekly: Option<Window>) -> Meter {
    Meter {
        provider: Provider::Claude,
        observed_at: NOW,
        limits: MeterLimits::Subscription { five_hour, weekly },
    }
}

fn w(usage_percent: f64, reset_at: f64) -> Option<Window> {
    Some(Window {
        usage_percent,
        reset_at,
    })
}

#[test]
fn known_readings_round_trip_exactly() {
    let meter = sub(w(32.25, NOW + 3_000.5), w(0.0, NOW + 86_400.0));
    let value = meter.to_compact_value();
    assert_eq!(
        value,
        json!({"p":"claude","t":1_800_000_000_i64,"k":"sub","5h":[32.25,1_800_003_000.5],"wk":[0,1_800_086_400_i64]})
    );
    let five = &value["5h"];
    assert_eq!(five[0].as_f64(), Some(32.25));
    assert_eq!(five[1].as_f64(), Some(NOW + 3_000.5));
    assert_eq!(value["wk"][0].as_f64(), Some(0.0));
}

#[test]
fn compact_json_has_no_insignificant_whitespace() {
    let text = sub(w(10.0, NOW + 60.0), None).to_compact_json();
    assert!(!text.bytes().any(|b| b.is_ascii_whitespace()), "{text}");
    assert_eq!(
        text,
        r#"{"p":"claude","t":1800000000,"k":"sub","5h":[10,1800000060],"wk":null}"#
    );
}

#[test]
fn absent_window_is_null_and_invalid_window_is_unknown_never_zero() {
    for bad in [
        w(f64::NAN, NOW + 1.0),
        w(f64::INFINITY, NOW + 1.0),
        w(-0.5, NOW + 1.0),
        w(100.5, NOW + 1.0),
        w(10.0, f64::NAN),
        w(10.0, f64::NEG_INFINITY),
        w(10.0, 0.0),
    ] {
        let value = sub(bad, None).to_compact_value();
        assert_eq!(value["5h"], json!(UNKNOWN), "{bad:?}");
        assert_eq!(value["wk"], Value::Null);
    }
}

#[test]
fn invalid_observation_or_provider_mismatch_makes_the_whole_meter_unknown() {
    for observed_at in [f64::NAN, f64::INFINITY, 0.0, -1.0] {
        let mut meter = sub(w(10.0, NOW + 1.0), None);
        meter.observed_at = observed_at;
        assert_eq!(
            meter.to_compact_value(),
            json!({"p":"claude","m":"unknown","e":"invalid_data"})
        );
    }
    let meter = sub(w(10.0, NOW + 1.0), None);
    let snapshot = compact_snapshot_value(&[(Provider::Codex, Ok(meter))]);
    assert_eq!(
        snapshot["m"][0],
        json!({"p":"codex","m":"unknown","e":"invalid_data"})
    );
}

#[test]
fn failed_polls_stay_in_the_snapshot_as_unknown() {
    let readings = [
        (Provider::Codex, Err(MeterError::Stale)),
        (Provider::Gemini, Err(MeterError::Unavailable)),
        (Provider::Claude, Err(MeterError::InvalidClock)),
        (Provider::OpenAiCompatible, Err(MeterError::Timeout)),
        (Provider::AntigravityClaude, Err(MeterError::InvalidData)),
    ];
    let value = compact_snapshot_value(&readings);
    assert_eq!(value["v"], json!(COMPACT_SNAPSHOT_VERSION));
    let codes: Vec<_> = value["m"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            assert_eq!(m["m"], json!(UNKNOWN));
            assert!(m.get("5h").is_none() && m.get("t").is_none());
            m["e"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(
        codes,
        [
            "stale",
            "unavailable",
            "invalid_clock",
            "timeout",
            "invalid_data"
        ]
    );
}

#[test]
fn api_slots_follow_provider_dimensions_and_keep_stray_values() {
    let api = |provider, input_tokens| Meter {
        provider,
        observed_at: NOW,
        limits: MeterLimits::Api {
            requests: w(50.0, NOW + 30.0),
            tokens: None,
            input_tokens,
            output_tokens: None,
        },
    };
    let openai = api(Provider::OpenAiCompatible, None).to_compact_value();
    assert_eq!(
        openai,
        json!({"p":"open_ai_compatible","t":1_800_000_000_i64,"k":"api","rq":[50,1_800_000_030_i64],"tk":null})
    );
    let anthropic = api(Provider::AnthropicCompatible, None).to_compact_value();
    assert_eq!(anthropic["in"], Value::Null);
    assert_eq!(anthropic["out"], Value::Null);
    let stray = api(Provider::OpenAiCompatible, w(1.0, NOW + 5.0)).to_compact_value();
    assert_eq!(stray["in"], json!([1, 1_800_000_005_i64]));
    assert!(stray.get("out").is_none());
}

#[test]
fn unmetered_and_large_or_negative_zero_numbers_are_exact() {
    let local = Meter {
        provider: Provider::Local,
        observed_at: NOW + 0.125,
        limits: MeterLimits::Unmetered,
    };
    assert_eq!(
        local.to_compact_json(),
        r#"{"p":"local","t":1800000000.125,"k":"none"}"#
    );
    let number = |n: f64| serde_json::to_string(&Number(n)).unwrap();
    assert_eq!(number(-0.0), "0");
    assert_eq!(number(MAX_EXACT_INTEGER), "9007199254740992");
    let beyond: f64 = number(MAX_EXACT_INTEGER * 2.0).parse().unwrap();
    assert_eq!(beyond, MAX_EXACT_INTEGER * 2.0);
    assert_eq!(number(0.1), "0.1");
    assert_eq!(number(f64::NAN), format!("\"{UNKNOWN}\""));
    assert_eq!(number(f64::NEG_INFINITY), format!("\"{UNKNOWN}\""));
}

#[test]
fn default_serialization_is_unchanged() {
    let meter = sub(w(10.0, NOW + 60.0), None);
    assert_eq!(
        serde_json::to_string(&meter).unwrap(),
        concat!(
            r#"{"provider":"claude","observed_at":1800000000.0,"limits":{"kind":"subscription","#,
            r#""five_hour":{"usage_percent":10.0,"reset_at":1800000060.0}}}"#
        )
    );
}
