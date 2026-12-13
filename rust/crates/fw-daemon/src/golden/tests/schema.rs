use super::*;
use crate::golden::{canonical::*, limits::*, schema::ValidatedTrace};

#[test]
fn published_vector_keeps_independent_label_and_nulls() {
    let value = vector();
    assert_eq!(
        hash(&excluding(&value, "content_sha256").unwrap()),
        "c98827347bb96b9624611455891c749cb30197982130d2df94ccdcb0dee15e2a"
    );
    let row = ValidatedTrace::read(&encode(&value).unwrap()).unwrap();
    let case = row.case();
    assert_ne!(
        case.observed.as_ref().unwrap().hits,
        case.expected.as_ref().unwrap().relevant
    );
    for field in [
        "input_tokens",
        "output_tokens",
        "latency_ms",
        "cost_nanousd",
    ] {
        assert!(value["metadata"][field].is_null());
        let mut zero = value.clone();
        zero["metadata"][field] = json!(0);
        let bytes = resign(zero);
        assert!(accepted(&bytes));
        assert_ne!(bytes, encode(&value).unwrap());
        let mut absent = value.clone();
        absent["metadata"].as_object_mut().unwrap().remove(field);
        assert!(!accepted(&resign(absent)));
    }
}

#[test]
fn recursive_integer_and_strict_parser() {
    let nested = |token: &str| format!(r#"{{"x":[1,{{"y":[true,{token}]}}]}}"#);
    assert!(
        trace(
            nested(&MAX_SAFE_INTEGER.to_string()).as_bytes(),
            MAX_CASE_BYTES
        )
        .is_ok()
    );
    for bad in [
        "-1",
        "-0",
        "0.0",
        "1.0",
        "1e0",
        "0E-1",
        "9007199254740992",
        "18446744073709551616",
        "01",
    ] {
        assert!(
            trace(nested(bad).as_bytes(), MAX_CASE_BYTES).is_err(),
            "{bad}"
        );
    }
    for bytes in [
        br#"{"x":[{"k":0,"\u006b":1}]}"#.as_slice(),
        b"{}{}",
        b"\xef\xbb\xbf{}",
        b"\"\xff\"",
    ] {
        assert!(trace(bytes, MAX_CASE_BYTES).is_err());
    }
    let depth = MAX_JSON_DEPTH + 1;
    assert!(
        trace(
            format!("{}0{}", "[".repeat(depth), "]".repeat(depth)).as_bytes(),
            MAX_CASE_BYTES
        )
        .is_err()
    );
    assert!(trace(b"[]", 1).is_err());
}

#[test]
fn rejects_untrusted_content_without_echo_or_partial_bundle() {
    for raw in [
        r#""Bearer test""#,
        r#""C:\\private""#,
        r#""\u0073k-test""#,
        r#""a@example.com""#,
        r#""/tmp/data""#,
        r#""https://example.org""#,
        r#""ghp_fake""#,
    ] {
        let v: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(redact::check(&v, raw.as_bytes()), Err(INVALID));
        let mut case = vector();
        case["metadata"]["origin"] = v;
        let mut all = rows(1);
        all.extend(resign(case));
        all.push(b'\n');
        assert_eq!(
            seal_development(&all, 0.5, None, None, 1, 1).err(),
            Some(INVALID)
        );
    }
    let mut case = vector();
    case["inputs"]["docs"][0]["extra"] = json!({"nested":"annotation"});
    assert!(!accepted(&resign(case)));
    assert!(!accepted(
        serde_json::to_string_pretty(&vector()).unwrap().as_bytes()
    ));
    let mut bad = vector();
    bad["observed"] = Value::Null;
    assert!(!accepted(&encode(&bad).unwrap()));
}

#[test]
fn rejects_inconsistent_features_versions_and_aliases() {
    for (path, bad) in [
        ("/domain", json!("schedule_routing")),
        ("/version", json!(2)),
        ("/metadata/redactor", json!(2)),
        ("/metadata/adapter", json!("route_v1")),
        ("/trace_id", json!("c-1")),
        ("/captured_at_utc", json!("2026-02-30T12:00:00Z")),
        ("/inputs/df", json!([1])),
        ("/inputs/docs/1/tie_order", json!(0)),
        ("/inputs/docs/1/tie_order", json!(3)),
        ("/inputs/docs/1/ref", json!("d-000001")),
        ("/inputs/docs/1/ref", json!("email")),
        ("/inputs/docs/1/tf", json!([0])),
        ("/inputs/docs/1/tf", json!([5])),
        ("/inputs/docs/0/title_hit", json!([])),
        ("/inputs/docs/1/trigram_total", json!(2)),
        ("/inputs/docs/0/trigram_overlap", json!(2)),
        ("/inputs/doc_count", json!(1)),
        ("/inputs/total_doc_len", json!(9)),
        ("/inputs/doc_count", json!(2)),
        ("/expected/relevant", json!(["d-000002", "d-000002"])),
        ("/observed/hits", json!(["d-000003"])),
    ] {
        let mut case = vector();
        *case.pointer_mut(path).unwrap() = bad;
        assert!(!accepted(&resign(case)), "{path}");
    }
}

#[test]
fn parameters_closed_typed_and_normalized() {
    let mut value = serde_json::to_value(Params::default()).unwrap();
    for (key, bad) in [
        ("search_limit", json!(1.0)),
        ("search_limit", json!(0)),
        ("search_limit", json!(51)),
        ("title_match_boost", json!(-0.1)),
        ("trigram_bonus_weight", json!(11)),
        ("exact_phrase_bonus", Value::Null),
        ("min_multi_term_coverage_ratio", json!(1.01)),
        ("extra", json!(0)),
    ] {
        let mut v = value.clone();
        v[key] = bad;
        assert!(rank::params(&encode(&v).unwrap()).is_err(), "{key}");
    }
    value["title_match_boost"] = json!(-0.0);
    let p = rank::params(&encode(&value).unwrap()).unwrap();
    assert_eq!(
        rank::param_hash(&p),
        rank::param_hash(&Params {
            title_match_boost: 0.0,
            ..p
        })
    );
    value.as_object_mut().unwrap().remove("title_match_boost");
    assert!(rank::params(&encode(&value).unwrap()).is_err());
}
