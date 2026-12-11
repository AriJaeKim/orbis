//! Boundary hardening through the public API: hostile or malformed meter,
//! header and ledger inputs fail closed, and unknown is never reported as zero.
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use fw_meters::{
    ApiHeaders, LedgerError, LedgerFormat, MAX_QUOTA_RESPONSE_BYTES, Meter, MeterError,
    MeterLimits, MeterSource, Provider, UNKNOWN, Window, compact_snapshot_json, poll, read_ledger,
    read_ledger_file,
};
use serde_json::{Value, json};

const NOW: f64 = 1_800_000_000.0;
const AGE: Duration = Duration::from_secs(1_800);
const MAX_RECORD_BYTES: usize = 4_000_000;

/// A file in the OS temp directory, removed on drop.
struct TempFile(PathBuf);

impl TempFile {
    fn new(bytes: &[u8]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "fw-meters-hostile-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, bytes).unwrap();
        Self(path)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn missing_path() -> PathBuf {
    let file = TempFile::new(b"");
    file.0.clone()
}

fn claude_doc(pct: &str, reset: &str) -> String {
    format!(
        r#"{{"observed_at":{},"rate_limits":{{"five_hour":{{"used_percentage":{pct},"resets_at":{reset}}}}}}}"#,
        NOW - 1.0
    )
}

fn claude_poll(bytes: &[u8]) -> Result<Meter, MeterError> {
    let file = TempFile::new(bytes);
    poll(MeterSource::ClaudeStatusline(&file.0), NOW, AGE)
}

#[test]
fn hostile_percent_and_epoch_values_fail_closed() {
    let reset = format!("{}", NOW + 60.0);
    for (pct, reset) in [
        ("NaN", reset.as_str()),
        ("Infinity", reset.as_str()),
        ("-Infinity", reset.as_str()),
        ("1e400", reset.as_str()),
        ("-1e400", reset.as_str()),
        ("-0.0001", reset.as_str()),
        ("100.0001", reset.as_str()),
        ("\"50\"", reset.as_str()),
        ("null", reset.as_str()),
        ("50", "\"NaN\""),
        ("50", "\"inf\""),
        ("50", "\"-inf\""),
        ("50", "1e400"),
        ("50", "-1"),
        ("50", "0"),
        // Values above 1e11 are read as milliseconds; both are out of range.
        ("50", "1e300"),
        ("50", "253402300800000000"),
        ("50", "\"\""),
    ] {
        assert_eq!(
            claude_poll(claude_doc(pct, reset).as_bytes()),
            Err(MeterError::InvalidData),
            "pct={pct} reset={reset}"
        );
    }
}

#[test]
fn hostile_observation_clocks_fail_closed() {
    for observed in ["\"NaN\"", "\"inf\"", "1e400", "-5", "0", "\"\""] {
        let doc = format!(
            r#"{{"observed_at":{observed},"rate_limits":{{"seven_day":{{"used_percentage":1,"resets_at":{}}}}}}}"#,
            NOW + 60.0
        );
        assert_eq!(
            claude_poll(doc.as_bytes()),
            Err(MeterError::InvalidData),
            "{observed}"
        );
    }
    for now in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0, 1e300] {
        assert_eq!(
            poll(MeterSource::Local, now, AGE),
            Err(MeterError::InvalidClock)
        );
    }
}

#[test]
fn boundary_percentages_are_known_values_not_unknown() {
    for (pct, expected) in [("0", 0.0), ("-0.0", 0.0), ("100", 100.0), ("99.5", 99.5)] {
        let meter = claude_poll(claude_doc(pct, &(NOW + 60.0).to_string()).as_bytes()).unwrap();
        let MeterLimits::Subscription { five_hour, .. } = meter.limits else {
            panic!("expected subscription");
        };
        let window = five_hour.unwrap();
        assert_eq!(window.usage_percent, expected);
        assert!(window.usage_percent.is_sign_positive());
    }
}

#[test]
fn truncated_nul_bearing_and_oversized_meter_documents_fail_closed() {
    let valid = claude_doc("10", &(NOW + 60.0).to_string());
    assert!(claude_poll(valid.as_bytes()).is_ok());
    let truncated = &valid.as_bytes()[..valid.len() / 2];
    let mut nul = valid.clone().into_bytes();
    nul.insert(1, 0);
    let mut nul_in_string = valid.clone().into_bytes();
    nul_in_string.splice(3..3, [0]);
    let mut trailing_nul = valid.clone().into_bytes();
    trailing_nul.push(0);
    let mut oversized = valid.clone().into_bytes();
    oversized.resize(MAX_QUOTA_RESPONSE_BYTES + 1, b' ');
    for bytes in [
        truncated.to_vec(),
        nul,
        nul_in_string,
        trailing_nul,
        oversized,
        Vec::new(),
        b"\xef\xbb\xbf".to_vec(),
        b"\xff\xfe{}".to_vec(),
    ] {
        assert_eq!(claude_poll(&bytes), Err(MeterError::InvalidData));
    }
    for bytes in [
        b"\0".as_slice(),
        b"{\"observed_at\":1,\0}",
        &valid.as_bytes()[..1],
    ] {
        let saved = poll(MeterSource::SavedCodex(bytes), NOW, AGE);
        assert_eq!(saved, Err(MeterError::InvalidData));
    }
}

#[test]
fn missing_or_unreadable_meter_files_are_unavailable() {
    let missing = missing_path();
    assert_eq!(
        poll(MeterSource::ClaudeStatusline(&missing), NOW, AGE),
        Err(MeterError::Unavailable)
    );
    let directory = std::env::temp_dir();
    assert_eq!(
        poll(MeterSource::ClaudeStatusline(&directory), NOW, AGE),
        Err(MeterError::Unavailable)
    );
}

#[test]
fn hostile_saved_codex_and_antigravity_values_fail_closed() {
    for pct in ["-1", "101", "1e400", "\"10\"", "NaN"] {
        let doc = format!(
            r#"{{"ok":true,"stale":false,"as_of":{},"primary":{{"window_minutes":300,"used_percent":{pct},"resets_at":{}}}}}"#,
            NOW - 1.0,
            NOW + 60.0
        );
        assert_eq!(
            poll(MeterSource::SavedCodex(doc.as_bytes()), NOW, AGE),
            Err(MeterError::InvalidData),
            "{pct}"
        );
    }
    for fraction in ["-0.01", "1.01", "1e400", "NaN", "\"0.5\""] {
        let doc = format!(
            r#"{{"response":{{"groups":[{{"name":"Gemini","buckets":[{{"id":"gemini-x","window":"5h","remainingFraction":{fraction},"resetTime":"2027-01-15T08:00:00Z"}}]}}]}}}}"#
        );
        let source = MeterSource::AntigravityBuckets {
            json: doc.as_bytes(),
            observed_at: NOW - 1.0,
            claude: false,
        };
        assert_eq!(
            poll(source, NOW, AGE),
            Err(MeterError::InvalidData),
            "{fraction}"
        );
    }
    for observed_at in [f64::NAN, f64::INFINITY, -1.0] {
        let source = MeterSource::AntigravityBuckets {
            json: b"{}",
            observed_at,
            claude: false,
        };
        assert_eq!(poll(source, NOW, AGE), Err(MeterError::InvalidData));
    }
}

fn openai(headers: &[(&str, &str)], observed_at: f64) -> Result<Meter, MeterError> {
    poll(
        MeterSource::Api(ApiHeaders::OpenAi {
            headers,
            observed_at,
        }),
        NOW,
        AGE,
    )
}

#[test]
fn hostile_rate_limit_headers_fail_closed() {
    let huge_relative = format!("{}d", "9".repeat(60));
    let too_long = format!("{}s", "1".repeat(64));
    let overflow = format!("{}0", u64::MAX);
    for (limit, remaining, reset) in [
        ("NaN", "1", "1s"),
        ("inf", "1", "1s"),
        ("-10", "1", "1s"),
        ("10.5", "1", "1s"),
        ("1e3", "1", "1s"),
        (overflow.as_str(), "1", "1s"),
        ("0", "0", "1s"),
        ("10", "-1", "1s"),
        ("10", "11", "1s"),
        ("10", "1\0", "1s"),
        ("10", "1", "NaNs"),
        ("10", "1", "infs"),
        ("10", "1", "-1s"),
        ("10", "1", "1e9s"),
        ("10", "1", "1s1m"),
        ("10", "1", ""),
        ("10", "1", "1"),
        ("10", "1", huge_relative.as_str()),
        ("10", "1", too_long.as_str()),
    ] {
        let headers = [
            ("x-ratelimit-limit-requests", limit),
            ("x-ratelimit-remaining-requests", remaining),
            ("x-ratelimit-reset-requests", reset),
        ];
        assert_eq!(
            openai(&headers, NOW - 1.0),
            Err(MeterError::InvalidData),
            "{limit} {remaining} {reset}"
        );
    }
    let valid = [
        ("x-ratelimit-limit-requests", "10"),
        ("x-ratelimit-remaining-requests", "10"),
        ("x-ratelimit-reset-requests", "30s"),
    ];
    for observed_at in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, NOW + 1.0] {
        assert_eq!(openai(&valid, observed_at), Err(MeterError::InvalidData));
    }
    for reset in ["NaN", "inf", "not-a-time", "9999-12-31T23:59:60Z"] {
        let headers = [
            ("anthropic-ratelimit-requests-limit", "10"),
            ("anthropic-ratelimit-requests-remaining", "5"),
            ("anthropic-ratelimit-requests-reset", reset),
        ];
        let source = MeterSource::Api(ApiHeaders::Anthropic {
            headers: &headers,
            observed_at: NOW - 1.0,
        });
        assert_eq!(
            poll(source, NOW, AGE),
            Err(MeterError::InvalidData),
            "{reset}"
        );
    }
}

#[test]
fn full_remaining_headers_are_a_known_zero_not_unknown() {
    let headers = [
        ("x-ratelimit-limit-requests", "10"),
        ("x-ratelimit-remaining-requests", "10"),
        ("x-ratelimit-reset-requests", "30s"),
    ];
    let meter = openai(&headers, NOW - 1.0).unwrap();
    let MeterLimits::Api { requests, .. } = meter.limits else {
        panic!("expected api limits");
    };
    assert_eq!(requests.unwrap().usage_percent, 0.0);
}

fn codex_row(input: &str) -> String {
    format!(
        r#"{{"type":"token_usage_record","payload":{{"thread_id":"t","response_id":"r","usage":{{"input_tokens":{input},"output_tokens":1}}}}}}"#
    )
}

#[test]
fn hostile_ledger_numbers_fail_closed() {
    assert_eq!(
        read_ledger(codex_row("5").as_bytes(), LedgerFormat::Codex)
            .unwrap()
            .tokens()
            .total(),
        Some(6)
    );
    let overflow = format!("{}0", u64::MAX);
    for input in [
        "-1",
        "1.5",
        "1e3",
        "NaN",
        "Infinity",
        "1e400",
        "\"5\"",
        "null",
        overflow.as_str(),
    ] {
        assert_eq!(
            read_ledger(codex_row(input).as_bytes(), LedgerFormat::Codex),
            Err(LedgerError::InvalidRecord),
            "{input}"
        );
    }
}

#[test]
fn truncated_nul_bearing_and_oversized_ledger_lines_never_return_partial_totals() {
    let good = codex_row("5");
    let mut nul_line = good.clone().into_bytes();
    nul_line.insert(10, 0);
    let mut lines = Vec::new();
    lines.push(format!("{good}\n{}", &good[..good.len() - 3]).into_bytes());
    lines.push([good.as_bytes(), b"\n", &nul_line].concat());
    lines.push([good.as_bytes(), b"\n\0\n"].concat());
    lines.push([good.as_bytes(), b"\n\xff\xfe\n"].concat());
    let mut oversized = good.clone().into_bytes();
    oversized.resize(MAX_RECORD_BYTES + 1, b' ');
    lines.push([good.as_bytes(), b"\n", &oversized].concat());
    for bytes in lines {
        for format in [LedgerFormat::Codex, LedgerFormat::Claude] {
            assert_eq!(
                read_ledger(bytes.as_slice(), format),
                Err(LedgerError::InvalidRecord)
            );
        }
    }
    let mut exact = good.clone().into_bytes();
    exact.resize(MAX_RECORD_BYTES - 1, b' ');
    exact.push(b'\n');
    let ledger = read_ledger(exact.as_slice(), LedgerFormat::Codex).unwrap();
    assert_eq!(ledger.tokens().total(), Some(6));
}

#[test]
fn escaped_nul_model_label_is_unknown_and_tokens_are_kept() {
    let row = r#"{"type":"token_usage_record","payload":{"thread_id":"t","response_id":"r","model":"m\u0000x","usage":{"input_tokens":5,"output_tokens":1}}}"#;
    let ledger = read_ledger(row.as_bytes(), LedgerFormat::Codex).unwrap();
    assert_eq!(ledger.entries()[0].model, None);
    assert_eq!(ledger.tokens().total(), Some(6));
    assert_eq!(ledger.estimated_usd(|_| Some([1.0; 5])), None);
}

#[test]
fn hostile_prices_never_produce_an_estimate() {
    let row = r#"{"type":"token_usage_record","payload":{"thread_id":"t","response_id":"r","model":"m","usage":{"input_tokens":5,"output_tokens":1}}}"#;
    let ledger = read_ledger(row.as_bytes(), LedgerFormat::Codex).unwrap();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01] {
        let price = [1.0, 1.0, 1.0, bad, 1.0];
        assert_eq!(ledger.estimated_usd(|_| Some(price)), None, "{bad}");
    }
    // Finite prices whose sum overflows are rejected rather than reported as infinite.
    let big = row.replace(":5,", ":2000000,").replace(":1}", ":2000000}");
    let big = read_ledger(big.as_bytes(), LedgerFormat::Codex).unwrap();
    assert_eq!(big.tokens().total(), Some(4_000_000));
    assert_eq!(big.estimated_usd(|_| Some([f64::MAX; 5])), None);
    assert!(ledger.estimated_usd(|_| Some([0.0; 5])) == Some(0.0));
}

#[test]
fn missing_or_unreadable_ledger_files_are_unavailable() {
    let missing = missing_path();
    assert_eq!(
        read_ledger_file(&missing, LedgerFormat::Codex),
        Err(LedgerError::Unavailable)
    );
    assert_eq!(
        read_ledger_file(&std::env::temp_dir(), LedgerFormat::Claude),
        Err(LedgerError::Unavailable)
    );
    let file = TempFile::new(codex_row("5").as_bytes());
    let ledger = read_ledger_file(&file.0, LedgerFormat::Codex).unwrap();
    assert_eq!(ledger.tokens().total(), Some(6));
}

fn representative_meters() -> Vec<Meter> {
    let window = |usage_percent, reset_at| {
        Some(Window {
            usage_percent,
            reset_at,
        })
    };
    vec![
        Meter {
            provider: Provider::Claude,
            observed_at: NOW - 30.0,
            limits: MeterLimits::Subscription {
                five_hour: window(24.0, NOW + 12_000.0),
                weekly: window(42.0, NOW + 450_000.0),
            },
        },
        Meter {
            provider: Provider::Codex,
            observed_at: NOW - 12.0,
            limits: MeterLimits::Subscription {
                five_hour: None,
                weekly: window(61.5, NOW + 300_000.0),
            },
        },
        Meter {
            provider: Provider::Gemini,
            observed_at: NOW - 5.0,
            limits: MeterLimits::Subscription {
                five_hour: window(3.25, NOW + 9_000.0),
                weekly: window(10.0, NOW + 500_000.0),
            },
        },
        Meter {
            provider: Provider::AnthropicCompatible,
            observed_at: NOW - 2.0,
            limits: MeterLimits::Api {
                requests: window(20.0, NOW + 40.0),
                tokens: window(12.5, NOW + 40.0),
                input_tokens: window(8.0, NOW + 40.0),
                output_tokens: window(30.0, NOW + 40.0),
            },
        },
        Meter {
            provider: Provider::Local,
            observed_at: NOW,
            limits: MeterLimits::Unmetered,
        },
    ]
}

#[test]
fn compact_snapshot_is_smaller_than_default_and_lossless() {
    let meters = representative_meters();
    let default_json = serde_json::to_string(&meters).unwrap();
    let pretty_json = serde_json::to_string_pretty(&meters).unwrap();
    let readings: Vec<_> = meters.iter().map(|m| (m.provider, Ok(m.clone()))).collect();
    let compact_json = compact_snapshot_json(&readings);
    let (default_len, pretty_len, compact_len) =
        (default_json.len(), pretty_json.len(), compact_json.len());
    println!(
        "snapshot bytes: default={default_len} pretty={pretty_len} compact={compact_len} \
         saved_vs_default={:.1}% saved_vs_pretty={:.1}%",
        100.0 * (default_len - compact_len) as f64 / default_len as f64,
        100.0 * (pretty_len - compact_len) as f64 / pretty_len as f64,
    );
    assert!(compact_len * 2 < default_len, "{compact_json}");
    assert!(!compact_json.bytes().any(|b| b.is_ascii_whitespace()));

    // Every known reading survives with the identical f64 value.
    let compact: Value = serde_json::from_str(&compact_json).unwrap();
    let default: Value = serde_json::from_str(&default_json).unwrap();
    let slots = [
        ("five_hour", "5h"),
        ("weekly", "wk"),
        ("requests", "rq"),
        ("tokens", "tk"),
        ("input_tokens", "in"),
        ("output_tokens", "out"),
    ];
    for (full, short) in default
        .as_array()
        .unwrap()
        .iter()
        .zip(compact["m"].as_array().unwrap())
    {
        assert_eq!(full["provider"], short["p"]);
        assert_eq!(full["observed_at"].as_f64(), short["t"].as_f64());
        for (long_key, short_key) in slots {
            if let Some(window) = full["limits"].get(long_key) {
                assert_eq!(
                    window["usage_percent"].as_f64(),
                    short[short_key][0].as_f64()
                );
                assert_eq!(window["reset_at"].as_f64(), short[short_key][1].as_f64());
            }
        }
    }
}

#[test]
fn compact_snapshot_reports_failures_as_unknown_never_zero() {
    let readings = [
        (Provider::Claude, Err(MeterError::Stale)),
        (Provider::Codex, Err(MeterError::InvalidData)),
    ];
    let text = compact_snapshot_json(&readings);
    assert_eq!(
        text,
        r#"{"v":1,"m":[{"p":"claude","m":"unknown","e":"stale"},{"p":"codex","m":"unknown","e":"invalid_data"}]}"#
    );
    let value: Value = serde_json::from_str(&text).unwrap();
    for meter in value["m"].as_array().unwrap() {
        assert_eq!(meter["m"], json!(UNKNOWN));
        assert!(!meter.to_string().contains(":0"));
    }
}
