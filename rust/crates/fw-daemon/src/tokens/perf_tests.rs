//! Unit tests for PERF-11 (typed skipping deserializer & incremental dedup index)
//! and PERF-20 (bounded `VerifiedDir::strict` re-walk cadence).
use super::*;
use crate::storage::tests::temp_root;
use chrono::DateTime;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io::Write, path::Path};

const T0: f64 = 1_796_421_600.0; // 2026-12-04T22:00:00Z

fn row(id: &str, at: &str, model: &str, input: u64) -> String {
    json!({
        "type": "assistant",
        "timestamp": at,
        "requestId": "req",
        "message": {
            "id": id,
            "model": model,
            "usage": {"input_tokens": input}
        }
    })
    .to_string()
        + "\n"
}

fn append_bytes(path: &Path, data: &str) {
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(data.as_bytes()).unwrap();
    file.flush().unwrap();
}

// Reference DOM parser mirroring the pre-PERF-11 `serde_json::Value` implementation
// so tests prove bit-for-bit parity across edge cases.
fn reference_parse_line(raw: &[u8]) -> Option<Record> {
    const REF_TOKEN_FIELDS: [(&str, f64); 4] = [
        ("input_tokens", 1.0),
        ("output_tokens", 5.0),
        ("cache_creation_input_tokens", 1.25),
        ("cache_read_input_tokens", 0.1),
    ];
    #[derive(Deserialize)]
    struct RefLine {
        #[serde(rename = "type", default)]
        kind: Value,
        #[serde(default)]
        message: Option<RefMessage>,
        #[serde(default)]
        timestamp: Value,
        #[serde(rename = "requestId", default)]
        request_id: Value,
        #[serde(default)]
        uuid: Value,
    }
    #[derive(Deserialize)]
    struct RefMessage {
        #[serde(default)]
        id: Value,
        #[serde(default)]
        model: Value,
        #[serde(default)]
        usage: Value,
    }
    fn truthy(v: &Value) -> bool {
        match v {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
            Value::String(s) => !s.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Object(o) => !o.is_empty(),
        }
    }
    fn base_tokens(usage: &Value) -> Option<f64> {
        let usage = usage.as_object()?;
        let mut sum = 0.0;
        let mut seen_counter = false;
        for (field, factor) in REF_TOKEN_FIELDS {
            match usage.get(field) {
                None | Some(Value::Null) => {}
                Some(Value::Number(n)) => {
                    let n = n.as_f64().filter(|x| x.is_finite() && *x >= 0.0)?;
                    sum += factor * n;
                    seen_counter = true;
                }
                Some(_) => return None,
            }
        }
        (seen_counter && sum.is_finite()).then_some(sum)
    }
    if ASSISTANT.find(raw).is_none() || USAGE.find(raw).is_none() {
        return None;
    }
    let raw = raw.strip_prefix(BOM).unwrap_or(raw);
    if raw.trim_ascii_start().first() != Some(&b'{') {
        return None;
    }
    let line: RefLine = serde_json::from_slice(raw).ok()?;
    if line.kind.as_str() != Some("assistant") {
        return None;
    }
    let message = line.message?;
    if !truthy(&message.usage) || !truthy(&line.timestamp) {
        return None;
    }
    let id = [&message.id, &line.request_id, &line.uuid]
        .into_iter()
        .find(|v| truthy(v))
        .map(|v| match v {
            Value::String(s) => id_key(s),
            other => id_key(&other.to_string()),
        });
    let at = line
        .timestamp
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok())
        .map(|t| t.timestamp_millis() as f64 / 1000.0)
        .unwrap_or(f64::NAN);
    let weighted = base_tokens(&message.usage)
        .map(|n| n * model_weight(message.model.as_str()))
        .unwrap_or(f64::NAN);
    Some(Record { id, at, weighted })
}

#[test]
fn typed_skipping_parser_matches_dom_reference_across_edge_cases() {
    let cases: &[&[u8]] = &[
        concat!(
            r#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","#,
            r#""message":{"id":"m1","model":"claude-opus-5-5","#,
            r#""usage":{"input_tokens":10,"output_tokens":2,"#,
            r#""cache_creation_input_tokens":4,"cache_read_input_tokens":20}}}"#,
        )
        .as_bytes(),
        b"\xef\xbb\xbf   {\"type\":\"assistant\",\"timestamp\":\"2026-12-04T22:00:01Z\",\"message\":{\"id\":\"m-bom\",\"usage\":{\"input_tokens\":7}}}\r\n",
        // Escaped strings in key and value positions.
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"m-\u0031","model":"claude-\u0068aiku-5","usage":{"input_tokens":10}}}"#,
        // Non-ASCII model falling back to Unicode lowercase (Kelvin sign lowercases to 'k').
        concat!(
            "{\"type\":\"assistant\",\"timestamp\":\"2026-12-04T22:00:01Z\",",
            "\"message\":{\"id\":\"m-uni\",\"model\":\"hai\u{212a}u\",",
            "\"usage\":{\"input_tokens\":10}}}",
        )
        .as_bytes(),
        // Unknown deeply nested fields and ignored message.content.
        concat!(
            r#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","#,
            r#""extra":{"a":[1,true,null,{"b":"\"escaped\""}]},"#,
            r#""message":{"id":"m2","content":[{"type":"text","text":"hello\nworld"}],"#,
            r#""usage":{"input_tokens":5,"service_tier":"standard","nested":{"x":[1,2]}}}}"#,
        )
        .as_bytes(),
        // Falsy ID fallback chain: message.id -> requestId -> uuid.
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","requestId":false,"uuid":0,"message":{"id":"","usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","requestId":0.0,"uuid":[],"message":{"id":{},"usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","requestId":true,"message":{"id":null,"usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","requestId":42,"message":{"usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","uuid":-9,"message":{"usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","uuid":1.5,"message":{"usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","uuid":[1,"a"],"message":{"usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","uuid":{"b":2,"a":1},"message":{"usage":{"input_tokens":1}}}"#,
        // Truthy/falsy timestamps and non-string timestamps.
        br#"{"type":"assistant","timestamp":"","message":{"id":"m","usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":null,"message":{"id":"m","usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":0,"message":{"id":"m","usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":"   ","message":{"id":"m","usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":true,"message":{"id":"m","usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":[1],"message":{"id":"m","usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":{"k":1},"message":{"id":"m","usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":"not-a-date","message":{"id":"m","usage":{"input_tokens":1}}}"#,
        // Usage edge cases: falsy, invalid truthy, duplicate keys, overflow, negative zero.
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"u1","usage":{}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"u2","usage":[]}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"u3","usage":-0.0}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"u4","usage":[1,2]}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"u5","usage":{"input_tokens":"bad","input_tokens":9}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"u6","usage":{"input_tokens":9,"input_tokens":null}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"u6b","usage":{"input_tokens":9,"input_tokens":-1}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"u6c","usage":{"\u0069nput_tokens":5}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"u7","usage":{"input_tokens":1e308,"output_tokens":1e308}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"u8","usage":{"input_tokens":-1}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"u9","usage":{"input_tokens":true}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"u10","usage":{"input_tokens":-0.0}}}"#,
        // Non-string model, non-assistant types, duplicate struct fields, malformed JSON.
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"m","model":123,"usage":{"input_tokens":4}}}"#,
        br#"{"type":"user","timestamp":"2026-12-04T22:00:01Z","message":{"text":"\"assistant\" \"usage\""}}"#,
        br#"{"type":"user","message":{"broken":},"usage":{},"note":"\"assistant\""}"#,
        concat!(
            r#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","#,
            r#""message":{"id":"m","usage":{"input_tokens":1}},"#,
            r#""message":{"id":"m","usage":{"input_tokens":2}}}"#,
        )
        .as_bytes(),
        br#"{"type":"assistant","type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"m","usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"m","content":"unterminated,"usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"m","usage":{"input_tokens":1}}} trailing"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":"not-an-object","usage":{}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"m","usage":{"input_tokens":1e400}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","requestId":1e400,"message":{"usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","uuid":1e2,"message":{"usage":{"input_tokens":1.5}}}"#,
        br#"{"type":"assistant","timestamp":1e400,"message":{"id":"ts-big","usage":{"input_tokens":1}}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"u-flt","usage":1.5}}"#,
        br#"{"type":"assistant","timestamp":"2026-12-04T22:00:01Z","message":{"id":"u-big","usage":1e400}}"#,
        br#"["assistant","usage"]"#,
        b"",
    ];

    for (idx, raw) in cases.iter().enumerate() {
        let got = parse_line(raw);
        let want = reference_parse_line(raw);
        match (got, want) {
            (None, None) => {}
            (Some(g), Some(w)) => {
                assert_eq!(g.id, w.id, "case {idx}: id mismatch");
                assert_eq!(g.at.to_bits(), w.at.to_bits(), "case {idx}: at mismatch");
                assert_eq!(
                    g.weighted.to_bits(),
                    w.weighted.to_bits(),
                    "case {idx}: weighted mismatch"
                );
            }
            (g, w) => panic!(
                "case {idx}: mismatch got={g:?} want={w:?} for {:?}",
                String::from_utf8_lossy(raw)
            ),
        }
    }
}

#[test]
fn typed_skipping_parser_handles_large_ignored_content_and_rejects_malformed_tail() {
    let payload = "a".repeat(8 * 1024 * 1024);
    let valid = format!(
        concat!(
            "{{\"type\":\"assistant\",\"timestamp\":\"2026-12-04T22:00:05Z\",",
            "\"extra\":{{\"blob\":\"{p}\"}},",
            "\"message\":{{\"id\":\"big-1\",\"model\":\"claude-sonnet-5-5\",",
            "\"content\":[{{\"type\":\"text\",\"text\":\"{p}\"}}],",
            "\"usage\":{{\"input_tokens\":100,\"output_tokens\":20}}}}}}\n",
        ),
        p = payload,
    );
    let rec = parse_line(valid.as_bytes()).expect("valid large row");
    assert_eq!(rec.id, Some(id_key("big-1")));
    assert_eq!(rec.at_opt(), Some(T0 + 5.0));
    assert!((rec.weighted_opt().unwrap() - 120.0).abs() < 1e-9);

    let malformed = format!("{}{{\"broken\":", valid.trim_end());
    assert!(parse_line(malformed.as_bytes()).is_none());
}

#[test]
fn incremental_index_matches_cold_rescan_across_lifecycle() {
    let root = temp_root("fw-tokens-inc-index");
    let proj_a = root.join("proj-a");
    let proj_b = root.join("proj-b");
    fs::create_dir_all(&proj_a).unwrap();
    fs::create_dir_all(&proj_b).unwrap();
    let s1 = proj_a.join("s1.jsonl");
    let s2 = proj_b.join("s2.jsonl");

    fs::write(&s1, row("a1", "2026-12-04T22:00:01Z", "claude-opus-5-5", 10)).unwrap();
    fs::write(&s2, row("b1", "2026-12-04T22:00:02Z", "claude-opus-5-5", 20)).unwrap();

    let mut scan = Scanner::new(root.clone());
    let assert_parity = |scan: &mut Scanner, cutoff: f64, label: &str| {
        let got = scan.load(cutoff).unwrap();
        let cold = Scanner::new(root.clone()).load(cutoff).unwrap();
        assert_eq!(got, cold, "{label}: incremental != cold");
    };

    assert_parity(&mut scan, T0, "initial");
    assert_eq!(scan.index_rebuilds, 1);
    assert_eq!(scan.incremental_appends, 0);

    // 1. Single-file monotonic append to last file uses incremental path (no rebuild).
    append_bytes(
        &s2,
        &row("b2", "2026-12-04T22:00:03Z", "claude-opus-5-5", 30),
    );
    assert_parity(&mut scan, T0, "append-last-monotonic");
    assert_eq!(scan.index_rebuilds, 1);
    assert_eq!(scan.incremental_appends, 1);

    // 2. Duplicate ID appended to last file is ignored incrementally (first file wins).
    append_bytes(
        &s2,
        &row("a1", "2026-12-04T22:00:04Z", "claude-opus-5-5", 999),
    );
    assert_parity(&mut scan, T0, "append-dup-last-ignored");
    assert_eq!(scan.index_rebuilds, 1);
    assert_eq!(scan.incremental_appends, 2);

    // 3. Non-assistant and malformed lines appended to last file keep incremental path.
    append_bytes(
        &s2,
        "{\"type\":\"user\",\"text\":\"\\\"assistant\\\" \\\"usage\\\"\"}\nnot-json \"assistant\" \"usage\"\n",
    );
    assert_parity(&mut scan, T0, "append-ignored-and-malformed");
    assert_eq!(scan.index_rebuilds, 1);
    assert_eq!(scan.incremental_appends, 3);

    // 4. Out-of-order append on earlier file with a unique ID + advancing cutoff works incrementally.
    append_bytes(
        &s1,
        &row("a2", "2026-12-04T22:00:02.500Z", "claude-opus-5-5", 15),
    );
    assert_parity(&mut scan, T0 + 1.5, "append-earlier-out-of-order-and-cutoff");
    assert_eq!(scan.index_rebuilds, 1);
    assert_eq!(scan.incremental_appends, 4);

    // 5. Duplicate ID appended to earlier file falls back to rebuild so earlier file wins.
    append_bytes(
        &s1,
        &row("b2", "2026-12-04T22:00:05Z", "claude-opus-5-5", 77),
    );
    assert_parity(&mut scan, T0 + 1.5, "append-earlier-steals-id");
    assert_eq!(scan.index_rebuilds, 2);

    // 6. Exact timestamp tie appended to earlier file falls back to rebuild for exact order.
    append_bytes(
        &s1,
        &row("a-tie", "2026-12-04T22:00:02Z", "claude-opus-5-5", 5),
    );
    assert_parity(&mut scan, T0 + 1.5, "append-earlier-ts-tie");
    assert_eq!(scan.index_rebuilds, 3);

    // 7. Partial line (no trailing newline) followed by completion stays exact.
    let partial = row("b3", "2026-12-04T22:00:06Z", "claude-opus-5-5", 40);
    append_bytes(&s2, partial.trim_end_matches('\n'));
    assert_parity(&mut scan, T0 + 1.5, "append-partial");
    append_bytes(&s2, "\n");
    assert_parity(&mut scan, T0 + 1.5, "complete-partial");
    let after_partial_rebuilds = scan.index_rebuilds;

    // 8. Truncation invalidates incremental index cleanly.
    fs::write(&s2, row("b-trunc", "2026-12-04T22:00:07Z", "claude-opus-5-5", 60)).unwrap();
    assert_parity(&mut scan, T0 + 1.5, "truncate-rewrite");
    assert!(scan.index_rebuilds > after_partial_rebuilds);

    // 9. Rotation (atomic rename replacement) invalidates incremental index cleanly.
    let tmp = proj_b.join("s2.tmp");
    fs::write(&tmp, row("b-rot", "2026-12-04T22:00:08Z", "claude-opus-5-5", 80)).unwrap();
    fs::rename(&tmp, &s2).unwrap();
    let before_rot = scan.index_rebuilds;
    let before_rot_inc = scan.incremental_appends;
    let got_rot = scan.load(T0 + 1.5).unwrap();
    let cold_rot = Scanner::new(root.clone()).load(T0 + 1.5).unwrap();
    assert_eq!(got_rot, cold_rot);
    assert_eq!(scan.index_rebuilds, before_rot + 1);
    assert_eq!(scan.incremental_appends, before_rot_inc);

    // 10. File deletion invalidates incremental index cleanly.
    fs::remove_file(&s2).unwrap();
    assert_parity(&mut scan, T0 + 1.5, "delete");

    drop(scan);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn incremental_index_handles_invalid_rows_and_caps_memory() {
    let root = temp_root("fw-tokens-inc-errors-cap");
    let proj_a = root.join("proj-a");
    let proj_b = root.join("proj-b");
    fs::create_dir_all(&proj_a).unwrap();
    fs::create_dir_all(&proj_b).unwrap();
    let s1 = proj_a.join("s1.jsonl");
    let s2 = proj_b.join("s2.jsonl");

    fs::write(&s1, row("dup-ok", "2026-12-04T22:00:01Z", "claude-opus-5-5", 10)).unwrap();
    fs::write(&s2, row("b1", "2026-12-04T22:00:02Z", "claude-opus-5-5", 20)).unwrap();

    let mut scan = Scanner::new(root.clone());
    assert_eq!(scan.load(T0).unwrap().len(), 2);
    assert_eq!(scan.index_rebuilds, 1);

    // Duplicate of an earlier file's ID with bad usage in the later file is ignored.
    let bad_dup = json!({
        "type": "assistant",
        "timestamp": "2026-12-04T22:00:03Z",
        "message": {"id": "dup-ok", "model": "claude-opus-5-5", "usage": {"input_tokens": -1}}
    })
    .to_string()
        + "\n";
    append_bytes(&s2, &bad_dup);
    assert_eq!(scan.load(T0).unwrap().len(), 2);
    assert_eq!(scan.incremental_appends, 1);

    // New invalid usage appended to last file fails closed identically and clears cache.
    let bad_usage = json!({
        "type": "assistant",
        "timestamp": "2026-12-04T22:00:04Z",
        "message": {"id": "bad-u", "model": "claude-opus-5-5", "usage": {"input_tokens": -5}}
    })
    .to_string()
        + "\n";
    append_bytes(&s2, &bad_usage);
    let err = scan.load(T0).unwrap_err();
    assert_eq!(err, index::INVALID_USAGE_ERR);
    assert!(scan.index.is_none() && scan.events.is_none());

    // Recover and test invalid timestamp incremental fail-closed.
    fs::write(&s2, row("b1", "2026-12-04T22:00:02Z", "claude-opus-5-5", 20)).unwrap();
    assert_eq!(scan.load(T0).unwrap().len(), 2);
    append_bytes(&s2, &row("bad-ts", "not-a-timestamp", "claude-opus-5-5", 1));
    assert_eq!(scan.load(T0).unwrap_err(), index::INVALID_TIMESTAMP_ERR);
    assert!(scan.index.is_none() && scan.events.is_none());

    // Bounded cap: index declines to retain more than MAX_DEDUP_INDEX_IDS entries.
    let mut full = HashSet::with_capacity(index::MAX_DEDUP_INDEX_IDS + 1);
    for i in 1..=(index::MAX_DEDUP_INDEX_IDS + 1) as u128 {
        full.insert(NonZeroU128::new(i));
    }
    assert!(index::DedupIndex::from_rebuild(T0, 1, None, full).is_none());
    let mut exact = HashSet::with_capacity(index::MAX_DEDUP_INDEX_IDS);
    for i in 1..=index::MAX_DEDUP_INDEX_IDS as u128 {
        exact.insert(NonZeroU128::new(i));
    }
    let idx = index::DedupIndex::from_rebuild(T0, 1, None, exact).expect("at exact cap");
    assert_eq!(idx.seen_len(), index::MAX_DEDUP_INDEX_IDS);

    drop(scan);
    let _ = fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn verified_dir_rewalk_is_bounded_on_clean_polls_and_rechecks_on_change_error_or_expiry() {
    use crate::storage::tests::RedirectGuard;

    let base = temp_root("fw-tokens-vdir-cadence");
    let ancestor = base.join("claude");
    let root = ancestor.join("projects");
    let moved_ancestor = base.join("claude-moved");
    fs::create_dir_all(root.join("proj-a")).unwrap();
    let file = root.join("proj-a").join("s1.jsonl");
    fs::write(&file, row("m1", "2026-12-04T22:00:01Z", "claude-opus-5-5", 10)).unwrap();

    let mut scan = Scanner::new(root);
    assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 10.0)]);
    // Allow at most one trailing NTFS flush notification right after initial create.
    assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 10.0)]);
    let walks_steady = scan.verified_dir_walks;
    let scans_steady = scan.full_scans;

    // 1. Clean polls inside the TTL skip redundant VerifiedDir::strict re-walks.
    for _ in 0..5 {
        assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 10.0)]);
    }
    assert_eq!(scan.verified_dir_walks, walks_steady);
    assert_eq!(scan.full_scans, scans_steady);

    // 2. TTL expiry triggers exactly one VerifiedDir::strict re-walk without a full scan.
    scan.watch.as_mut().unwrap().verified_at =
        Instant::now() - Duration::from_secs(VERIFIED_DIR_RECHECK_INTERVAL_SECS);
    assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 10.0)]);
    assert_eq!(scan.verified_dir_walks, walks_steady + 1);
    assert_eq!(scan.full_scans, scans_steady);

    // 3. A DirChangeWatch notification triggers immediate re-walk even while TTL is fresh.
    append_bytes(
        &file,
        &row("m2", "2026-12-04T22:00:02Z", "claude-opus-5-5", 20),
    );
    assert_eq!(
        scan.load(T0).unwrap().as_ref(),
        [(T0 + 1.0, 10.0), (T0 + 2.0, 20.0)]
    );
    assert!(scan.verified_dir_walks > walks_steady + 1);
    let walks_after_change = scan.verified_dir_walks;

    // 4. Watch error/overflow triggers immediate re-walk and recovery.
    scan.fail_next_watch_poll = true;
    assert_eq!(
        scan.load(T0).unwrap().as_ref(),
        [(T0 + 1.0, 10.0), (T0 + 2.0, 20.0)]
    );
    assert!(scan.verified_dir_walks > walks_after_change);
    let walks_after_err = scan.verified_dir_walks;

    // 5. Path change triggers immediate re-walk even while TTL is fresh.
    scan.watch.as_mut().unwrap().verified_path = base.join("other-projects");
    assert_eq!(
        scan.load(T0).unwrap().as_ref(),
        [(T0 + 1.0, 10.0), (T0 + 2.0, 20.0)]
    );
    assert!(scan.verified_dir_walks > walks_after_err);

    // 6. TTL expiry fails closed when an ancestor is replaced with a junction/reparse point.
    if fs::rename(&ancestor, &moved_ancestor).is_err() {
        scan.watch = None;
        fs::rename(&ancestor, &moved_ancestor).unwrap();
    } else {
        scan.watch.as_mut().unwrap().verified_at =
            Instant::now() - Duration::from_secs(VERIFIED_DIR_RECHECK_INTERVAL_SECS);
    }
    let _redirect = RedirectGuard::new(ancestor.clone(), &moved_ancestor);
    assert!(scan.load(T0).is_err(), "redirected ancestor must fail closed");
    assert!(scan.watch.is_none() && scan.events.is_none() && scan.index.is_none());
    drop(_redirect);

    // 7. Redirected path on fresh change/path-switch fails closed immediately.
    fs::rename(&moved_ancestor, &ancestor).unwrap();
    assert_eq!(scan.load(T0).unwrap().len(), 2);
    let junction_root = base.join("junction-root");
    let _redirect2 = RedirectGuard::new(junction_root.clone(), &ancestor);
    scan.root = junction_root.join("projects");
    assert!(scan.load(T0).is_err(), "path switch to redirect must fail closed");
    assert!(scan.watch.is_none() && scan.events.is_none() && scan.index.is_none());
    drop(_redirect2);

    drop(scan);
    let _ = fs::remove_dir_all(&base);
}
