use super::*;
use fw_core::turn_meter::prompt_cache::LARGE_PROMPT_TOKENS as LARGE;
use serde_json::{Value, json};

fn transcript(rows: &[Value]) -> Result<Ledger, LedgerError> {
    let text = rows
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    read_ledger(text.as_bytes(), LedgerFormat::Codex)
}

fn usage(tokens: u64) -> Value {
    json!({
        "input_tokens":tokens,"cached_input_tokens":0,"cache_write_input_tokens":0,
        "output_tokens":0,"reasoning_output_tokens":0,"total_tokens":tokens
    })
}

fn modern(id: &str, model: Option<&str>, tokens: u64, total: u64) -> Value {
    json!({
        "timestamp":"2026-12-05T00:00:01Z","type":"token_usage_record",
        "payload":{"thread_id":"thread-1","turn_id":"turn-1","session_id":"session-1",
            "root_turn_id":"turn-1","response_id":id,"model":model,"usage":usage(tokens),
            "turn_token_usage":usage(total),"thread_token_usage":usage(total)}
    })
}

fn legacy(last: u64, total: u64) -> Value {
    json!({
        "timestamp":"2026-12-05T00:00:02Z","type":"event_msg",
        "payload":{"type":"token_count", "info":{
            "last_token_usage":usage(last),"total_token_usage":usage(total)
        }}
    })
}

fn context(model: &str) -> Value {
    json!({"type":"turn_context","payload":{"model":model}})
}

fn claude_reply(id: &str, cached: u64) -> Value {
    json!({"type":"assistant","sessionId":"s","requestId":id,
        "message":{"id":id,"model":"m","usage":{"input_tokens":0,"output_tokens":1,
            "cache_read_input_tokens":cached,"cache_creation_input_tokens":LARGE-cached}}})
}

fn cache_summary(rows: &[Value], format: LedgerFormat) -> Option<PromptCacheSummary> {
    let body = rows
        .iter()
        .map(|row| format!("{row}\n"))
        .collect::<String>();
    let ledger = read_ledger(body.as_bytes(), format).unwrap();
    assert_eq!(
        serde_json::to_value(&ledger).unwrap(),
        json!({"entries":ledger.entries(),"tokens":ledger.tokens()})
    );
    ledger.prompt_cache()
}

#[test]
fn cache_evidence_counts_consecutive_distinct_responses_across_providers() {
    let mut responses = Vec::new();
    let mut snapshots = vec![context("m")];
    let mut claude = Vec::new();
    let mut cached_total = 0;
    for (i, cached) in [LARGE, 0, 0, LARGE, 1, 0].into_iter().enumerate() {
        let total = (i as u64 + 1) * LARGE;
        let id = i.to_string();
        let mut response = modern(&id, Some("m"), LARGE, total);
        response["payload"]["usage"]["cached_input_tokens"] = json!(cached);
        let mut snapshot = legacy(LARGE, total);
        let info = &mut snapshot["payload"]["info"];
        cached_total += cached;
        info["last_token_usage"]["cached_input_tokens"] = json!(cached);
        info["total_token_usage"]["cached_input_tokens"] = json!(cached_total);
        responses.extend([response.clone(), response, snapshot.clone()]);
        snapshots.extend([snapshot.clone(), snapshot]);
        claude.extend([claude_reply(&id, cached), claude_reply(&id, cached)]);
    }
    for (rows, format) in [
        (responses, LedgerFormat::Codex),
        (snapshots, LedgerFormat::Codex),
        (claude, LedgerFormat::Claude),
    ] {
        assert_eq!(
            cache_summary(&rows, format),
            Some(PromptCacheSummary {
                repeated_misses: 1,
                possible_invalidations: 1,
            })
        );
    }
}

#[test]
fn missing_counts_boundaries_and_replays_are_not_zero_read_evidence() {
    let first = modern("a", Some("m"), LARGE, LARGE);
    let last = modern("b", Some("m"), LARGE, LARGE * 2);
    let check = |rows: &[Value]| cache_summary(rows, LedgerFormat::Codex);
    assert_eq!(
        check(&[first.clone(), first.clone(), legacy(LARGE, LARGE)]),
        None
    );
    for (field, value) in [
        ("model", json!("other")),
        ("model", Value::Null),
        ("thread_id", json!("other")),
        ("session_id", json!("other")),
    ] {
        let mut changed = last.clone();
        changed["payload"][field] = value;
        assert_eq!(check(&[first.clone(), changed]), None);
    }
    let mut unknown = modern("unknown", Some("m"), LARGE, LARGE);
    unknown["payload"]["usage"]
        .as_object_mut()
        .unwrap()
        .remove("cached_input_tokens");
    for boundary in [
        unknown,
        json!({"type":"compacted"}),
        json!({"type":"event_msg","payload":{"type":"context_compacted"}}),
        json!({"type":"session_meta","payload":{"id":"next"}}),
    ] {
        assert_eq!(check(&[first.clone(), boundary, last.clone()]), None);
    }
    let mut missing = legacy(LARGE, LARGE);
    missing["payload"]["info"]["last_token_usage"]
        .as_object_mut()
        .unwrap()
        .remove("cached_input_tokens");
    assert_eq!(
        check(&[context("m"), missing, legacy(LARGE, LARGE * 2)]),
        None
    );
    assert_eq!(
        check(&[context("m"), legacy(LARGE, LARGE * 2), legacy(LARGE, LARGE)]),
        None
    );
    assert_eq!(
        check(&[context("m"), legacy(LARGE, LARGE), legacy(LARGE, LARGE * 3)]),
        None
    );
}

#[test]
fn claude_unknowns_break_pairs_and_late_stream_updates_correct_both_neighbors() {
    let check = |rows: &[Value]| cache_summary(rows, LedgerFormat::Claude);
    let first = claude_reply("first", 0);
    let last = claude_reply("last", 0);
    for field in ["cache_creation_input_tokens", "cache_read_input_tokens"] {
        let mut incomplete = claude_reply("middle", 0);
        incomplete["message"]["usage"]
            .as_object_mut()
            .unwrap()
            .remove(field);
        assert_eq!(check(&[first.clone(), incomplete, last.clone()]), None);
    }
    let mut other = claude_reply("other", 0);
    other["sessionId"] = json!("other");
    for boundary in [
        other,
        json!({"type":"system","sessionId":"s","subtype":"compact_boundary"}),
        json!({"type":"assistant","sessionId":"s","message":{"id":"unknown"}}),
    ] {
        assert_eq!(check(&[first.clone(), boundary, last.clone()]), None);
    }
    assert_eq!(
        check(&[
            first,
            claude_reply("middle", 0),
            last,
            claude_reply("middle", LARGE)
        ]),
        Some(PromptCacheSummary {
            repeated_misses: 0,
            possible_invalidations: 1
        })
    );
}

#[test]
fn mixed_model_codex_100_40_counts_140_and_prices_the_persisted_models() {
    let response_a = modern("response-1", Some("model-a"), 100, 100);
    let rows = [
        context("requested-model"),
        response_a.clone(),
        legacy(100, 100),
        legacy(100, 100),
        modern("response-2", Some("model-b"), 40, 140),
        legacy(40, 140),
        response_a,
    ];
    let ledger = transcript(&rows).unwrap();
    assert_eq!(ledger.tokens().total(), Some(140));
    assert_eq!(ledger.entries().len(), 2);
    for (entry, model, tokens) in ledger
        .entries()
        .iter()
        .zip(["model-a", "model-b"])
        .zip([100, 40])
        .map(|((entry, model), tokens)| (entry, model, tokens))
    {
        assert_eq!(entry.model.as_deref(), Some(model));
        assert_eq!(entry.source, UsageSource::CodexResponse);
        assert_eq!(entry.tokens.total(), Some(tokens));
    }
    let usd = ledger
        .estimated_usd(|model| match model {
            "model-a" => Some([2.0, 0.0, 0.0, 0.0, 0.0]),
            "model-b" => Some([5.0, 0.0, 0.0, 0.0, 0.0]),
            _ => None,
        })
        .unwrap();
    assert!((usd - 0.0004).abs() < 1e-12);
}

#[test]
fn legacy_only_codex_keeps_native_counts_and_ignores_cumulative_replays() {
    let rows = [
        context("legacy-model"),
        legacy(100, 100),
        legacy(100, 100),
        legacy(40, 140),
    ];
    let ledger = transcript(&rows).unwrap();
    assert_eq!(ledger.tokens().total(), Some(140));
    assert_eq!(ledger.entries().len(), 2);
    assert!(ledger.entries().iter().all(
        |e| e.source == UsageSource::CodexLegacy && e.model.as_deref() == Some("legacy-model")
    ));
}

#[test]
fn legacy_replays_are_deduplicated_by_categories_across_raw_total_changes() {
    let original = legacy(100, 100);
    let mut changed_total = original.clone();
    changed_total["payload"]["info"]["total_token_usage"]["total_tokens"] = json!(4_000);
    let mut missing_total = original.clone();
    missing_total["payload"]["info"]["total_token_usage"]
        .as_object_mut()
        .unwrap()
        .remove("total_tokens");
    let mut changed_categories = legacy(10, 100);
    changed_categories["payload"]["info"]["total_token_usage"]["cached_input_tokens"] = json!(10);
    let ledger = transcript(&[original, changed_total, missing_total, changed_categories]).unwrap();
    assert_eq!(ledger.tokens().total(), Some(110));
    assert_eq!(ledger.entries().len(), 2);
}

#[test]
fn legacy_replay_still_validates_last_token_categories() {
    let original = legacy(100, 100);
    let mut corrupt_replay = original.clone();
    corrupt_replay["payload"]["info"]["last_token_usage"]["cached_input_tokens"] = json!(101);
    assert_eq!(
        transcript(&[original, corrupt_replay]),
        Err(LedgerError::InvalidRecord)
    );
}

#[test]
fn hybrid_ledger_keeps_legacy_only_turns_before_and_after_attributed_responses() {
    let rows = [
        context("old-model"),
        legacy(100, 100),
        context("default-model"),
        modern("response-1", Some("actual-model"), 100, 100),
        legacy(100, 200),
        context("old-model"),
        legacy(100, 300),
    ];
    let ledger = transcript(&rows).unwrap();
    assert_eq!(ledger.tokens().total(), Some(300));
    assert_eq!(
        ledger
            .entries()
            .iter()
            .map(|e| e.source)
            .collect::<Vec<_>>(),
        [
            UsageSource::CodexLegacy,
            UsageSource::CodexResponse,
            UsageSource::CodexLegacy
        ]
    );
}

#[test]
fn legacy_aggregate_snapshot_does_not_add_counts_already_in_several_responses() {
    let rows = [
        legacy(12, 12),
        modern("response-1", Some("model-a"), 100, 100),
        modern("response-2", Some("model-b"), 40, 140),
        legacy(140, 152),
    ];
    let ledger = transcript(&rows).unwrap();
    assert_eq!(ledger.tokens().total(), Some(152));
    assert_eq!(ledger.entries().len(), 3);
}

#[test]
fn per_response_usage_keeps_spending_that_did_not_update_legacy_counters() {
    let rows = [
        modern("response-1", Some("model-a"), 100, 100),
        legacy(100, 100),
        modern("response-2", Some("model-b"), 40, 140),
        legacy(100, 100),
    ];
    assert_eq!(transcript(&rows).unwrap().tokens().total(), Some(140));
}

#[test]
fn different_response_ids_with_equal_usage_are_both_charged() {
    let rows = [
        modern("response-1", Some("model-a"), 40, 40),
        modern("response-2", Some("model-a"), 40, 80),
    ];
    assert_eq!(transcript(&rows).unwrap().tokens().total(), Some(80));
}

#[test]
fn duplicate_can_supply_missing_model_and_conflicting_counts_fail_closed() {
    let first = modern("response-1", None, 40, 40);
    let second = modern("response-1", Some("model-a"), 40, 40);
    let ledger = transcript(&[first.clone(), second, first.clone()]).unwrap();
    assert_eq!(ledger.entries()[0].model.as_deref(), Some("model-a"));
    assert_eq!(
        transcript(&[first, modern("response-1", Some("model-a"), 41, 41)]),
        Err(LedgerError::ConflictingResponse)
    );
}

#[test]
fn model_attribution_absent_from_response_is_unknown() {
    let rows = [
        context("default-model"),
        modern("response-1", None, 40, 40),
        legacy(40, 40),
    ];
    let ledger = transcript(&rows).unwrap();
    assert_eq!(ledger.entries()[0].model, None);
    assert_eq!(ledger.estimated_usd(|_| Some([1.0; 5])), None);
}

#[test]
fn model_ids_follow_provider_grammar() {
    let max_length = format!("qwen3:{}", "x".repeat(122));
    let too_long = format!("{max_length}x");
    for (index, model, accepted) in [
        (1, "openai/gpt-5.4", true),
        (2, "qwen3:32b", true),
        (3, "provider/model..v2@20260101", true),
        (4, max_length.as_str(), true),
        (5, too_long.as_str(), false),
        (6, "/model", false),
        (7, "model with spaces", false),
        (8, "model/β", false),
        (9, "", false),
    ] {
        let row = modern(&format!("response-{index}"), Some(model), 1, 1);
        let ledger = transcript(&[row]).unwrap();
        assert_eq!(
            ledger.entries()[0].model.as_deref(),
            accepted.then_some(model)
        );
    }
}

#[test]
fn partitions_cache_write_and_reasoning_once() {
    let mut response = modern("response-1", Some("model-a"), 100, 100);
    response["payload"]["usage"] = json!({
        "input_tokens":100,"cached_input_tokens":20,"cache_write_input_tokens":30,
        "output_tokens":40,"reasoning_output_tokens":10,"total_tokens":140
    });
    let ledger = transcript(&[response]).unwrap();
    assert_eq!(ledger.tokens().components(), [50, 20, 30, 30, 10]);
    assert_eq!(ledger.tokens().total(), Some(140));
    let usd = ledger
        .estimated_usd(|_| Some([2.0, 1.0, 3.0, 4.0, 5.0]))
        .unwrap();
    assert!((usd - 0.00038).abs() < 1e-12);
    assert_eq!(ledger.estimated_usd(|_| Some([f64::NAN; 5])), None);
    assert_eq!(ledger.estimated_usd(|_| None), None);
}

#[test]
fn impossible_categories_corrupt_lines_and_overflow_never_return_partial_totals() {
    let mut response = modern("response-1", Some("model-a"), 100, 100);
    response["payload"]["usage"]["cached_input_tokens"] = json!(101);
    assert_eq!(transcript(&[response]), Err(LedgerError::InvalidRecord));
    assert_eq!(
        read_ledger(b"{broken".as_slice(), LedgerFormat::Codex),
        Err(LedgerError::InvalidRecord)
    );
    let oversized = vec![b' '; MAX_RECORD_BYTES + 1];
    assert_eq!(
        read_ledger(oversized.as_slice(), LedgerFormat::Codex),
        Err(LedgerError::InvalidRecord)
    );
    assert_eq!(
        transcript(&[
            modern("response-1", Some("model-a"), u64::MAX, u64::MAX),
            modern("response-2", Some("model-a"), 1, 1),
        ]),
        Err(LedgerError::Overflow)
    );
}

#[test]
fn claude_streamed_copies_consolidate_component_counts_without_exposing_content() {
    let fixture = br#"
{"type":"assistant","requestId":"request-1","timestamp":"2026-12-05T00:00:01Z","message":{"id":"msg-1","model":"model-a","content":"private sample","usage":{"input_tokens":10,"cache_read_input_tokens":2,"cache_creation_input_tokens":3,"output_tokens":1}}}
{"type":"assistant","requestId":"request-1","timestamp":"2026-12-05T00:00:02Z","message":{"id":"msg-1","model":"model-a","usage":{"input_tokens":10,"cache_read_input_tokens":2,"cache_creation_input_tokens":3,"output_tokens":5}}}
"#;
    let ledger = read_ledger(fixture.as_slice(), LedgerFormat::Claude).unwrap();
    assert_eq!(ledger.entries().len(), 1);
    assert_eq!(ledger.tokens().components(), [10, 2, 3, 5, 0]);
    assert_eq!(
        ledger.entries()[0].observed_at,
        iso_time("2026-12-05T00:00:02Z")
    );
    let serialized = serde_json::to_string(&ledger).unwrap();
    for value in ["private sample", "request-1", "msg-1"] {
        assert!(!serialized.contains(value));
    }
}

fn claude_chunk(total: u64, thinking: u64) -> Value {
    let mut row = claude_reply("stream", 0);
    let usage = &mut row["message"]["usage"];
    usage["cache_creation_input_tokens"] = json!(0);
    usage["output_tokens"] = json!(total);
    usage["output_tokens_details"] = json!({"thinking_tokens": thinking});
    row
}

fn merged_claude_tokens(first: &Value, second: &Value) -> TokenCounts {
    let rows = format!("{first}\n{second}");
    let ledger = read_ledger(rows.as_bytes(), LedgerFormat::Claude).unwrap();
    assert_eq!(ledger.entries().len(), 1);
    assert_eq!(ledger.entries()[0].tokens, ledger.tokens());
    ledger.tokens()
}

#[test]
fn claude_thinking_reclassifies_output_in_either_arrival_order() {
    let early = claude_chunk(100, 0);
    let detailed = claude_chunk(100, 40);
    for (first, second) in [(&early, &detailed), (&detailed, &early)] {
        let tokens = merged_claude_tokens(first, second);
        assert_eq!(tokens.components(), [0, 0, 0, 60, 40]);
        assert_eq!(tokens.total(), Some(100));
    }
}

#[test]
fn claude_stream_merges_billed_output_and_thinking_independently() {
    let growing = merged_claude_tokens(&claude_chunk(100, 20), &claude_chunk(150, 40));
    assert_eq!(growing.components(), [0, 0, 0, 110, 40]);
    assert_eq!(growing.total(), Some(150));

    let split = merged_claude_tokens(&claude_chunk(100, 40), &claude_chunk(150, 20));
    assert_eq!(split, growing);
}

#[test]
fn claude_stream_preserves_independent_input_and_cache_maxima() {
    let mut first = claude_chunk(100, 0);
    let mut second = claude_chunk(100, 40);
    first["message"]["usage"]["input_tokens"] = json!(12);
    first["message"]["usage"]["cache_creation_input_tokens"] = json!(7);
    second["message"]["usage"]["cache_read_input_tokens"] = json!(9);
    let tokens = merged_claude_tokens(&first, &second);
    assert_eq!(tokens.components(), [12, 9, 7, 60, 40]);
}

#[test]
fn claude_stream_can_reclassify_the_entire_maximum_output() {
    let tokens = merged_claude_tokens(
        &claude_chunk(u64::MAX, 0),
        &claude_chunk(u64::MAX, u64::MAX),
    );
    assert_eq!(tokens.components(), [0, 0, 0, 0, u64::MAX]);
    assert_eq!(tokens.total(), Some(u64::MAX));
}

fn read_ledger_unfiltered(input: &[u8], format: LedgerFormat) -> Result<Ledger, LedgerError> {
    let mut reader = input;
    let mut first = true;
    let mut line = Vec::new();
    let mut state = LedgerReader::default();
    loop {
        let n = read_line(&mut reader, &mut line, MAX_RECORD_BYTES).map_err(line_error)?;
        if n == 0 {
            break;
        }
        let bytes = if first { strip_bom(&line) } else { &line };
        first = false;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        state.feed_json(bytes, format)?;
    }
    state.into_ledger()
}

#[test]
fn prefilter_matches_unfiltered_parse_byte_for_byte_on_mixed_streams() {
    let large_blob = "payload-text-without-usage-markers ".repeat(200);
    let codex_noise_1 = json!({
        "timestamp": "2026-12-05T00:00:00Z",
        "type": "session_meta",
        "payload": {"id": "sess-1", "cwd": "/repo"}
    });
    let codex_noise_2 = json!({
        "timestamp": "2026-12-05T00:00:01Z",
        "type": "response_item",
        "payload": {"type": "function_call_output", "call_id": "c1", "output": &large_blob}
    });
    let codex_noise_3 = json!({
        "timestamp": "2026-12-05T00:00:02Z",
        "type": "event_msg",
        "payload": {"type": "agent_reasoning", "text": &large_blob}
    });
    let codex_turn_complete = json!({
        "timestamp": "2026-12-05T00:00:03Z",
        "type": "event_msg",
        "payload": {"type": "turn_complete"}
    });
    let codex_escaped_usage = r#"{"timestamp":"2026-12-05T00:00:04Z","type":"token_usage_record","payload":{"thread_id":"thread-1","response_id":"response-escaped","model":"model-c","\u0075sage":{"input_tokens":15,"output_tokens":5}}}"#;

    let codex_lines = [
        codex_noise_1.to_string(),
        context("requested-model").to_string(),
        codex_noise_2.to_string(),
        modern("response-1", Some("model-a"), 100, 100).to_string(),
        codex_noise_3.to_string(),
        legacy(100, 100).to_string(),
        codex_turn_complete.to_string(),
        legacy(25, 125).to_string(),
        codex_escaped_usage.to_owned(),
        String::new(),
    ];
    assert!(!can_skip_line(
        codex_noise_1.to_string().as_bytes(),
        LedgerFormat::Codex
    ));
    assert!(can_skip_line(
        codex_noise_2.to_string().as_bytes(),
        LedgerFormat::Codex
    ));
    assert!(can_skip_line(
        codex_noise_3.to_string().as_bytes(),
        LedgerFormat::Codex
    ));
    assert!(!can_skip_line(
        codex_turn_complete.to_string().as_bytes(),
        LedgerFormat::Codex
    ));
    assert!(!can_skip_line(
        codex_escaped_usage.as_bytes(),
        LedgerFormat::Codex
    ));

    let codex_stream = codex_lines.join("\n");
    let codex_filtered = read_ledger(codex_stream.as_bytes(), LedgerFormat::Codex).unwrap();
    let codex_unfiltered =
        read_ledger_unfiltered(codex_stream.as_bytes(), LedgerFormat::Codex).unwrap();
    assert_eq!(codex_filtered, codex_unfiltered);
    assert_eq!(
        serde_json::to_vec(&codex_filtered).unwrap(),
        serde_json::to_vec(&codex_unfiltered).unwrap()
    );
    assert_eq!(codex_filtered.tokens().total(), Some(145));

    let claude_noise_user = json!({
        "type": "user",
        "timestamp": "2026-12-05T00:00:00Z",
        "message": {"role": "user", "content": format!("inspect \"usage\" field: {large_blob}")}
    });
    let claude_noise_progress = json!({
        "type": "progress",
        "timestamp": "2026-12-05T00:00:01Z",
        "data": {"output": &large_blob}
    });
    let claude_noise_assistant_no_usage = json!({
        "type": "assistant",
        "timestamp": "2026-12-05T00:00:02Z",
        "message": {"id": "msg-no-usage", "model": "model-a", "content": "thinking"}
    });
    let claude_usage_1 = json!({
        "type": "assistant",
        "requestId": "req-1",
        "timestamp": "2026-12-05T00:00:03Z",
        "message": {
            "id": "msg-1",
            "model": "model-a",
            "usage": {"input_tokens": 20, "cache_read_input_tokens": 4, "cache_creation_input_tokens": 6, "output_tokens": 3}
        }
    });
    let claude_escaped_usage = r#"{"type":"assistant","requestId":"req-2","timestamp":"2026-12-05T00:00:04Z","message":{"id":"msg-2","model":"model-b","\u0075sage":{"input_tokens":8,"output_tokens":2}}}"#;

    assert!(can_skip_line(
        claude_noise_user.to_string().as_bytes(),
        LedgerFormat::Claude
    ));
    assert!(can_skip_line(
        claude_noise_progress.to_string().as_bytes(),
        LedgerFormat::Claude
    ));
    assert!(!can_skip_line(
        claude_noise_assistant_no_usage.to_string().as_bytes(),
        LedgerFormat::Claude
    ));
    assert!(!can_skip_line(
        claude_usage_1.to_string().as_bytes(),
        LedgerFormat::Claude
    ));
    assert!(!can_skip_line(
        claude_escaped_usage.as_bytes(),
        LedgerFormat::Claude
    ));

    let claude_stream = [
        claude_noise_user.to_string(),
        claude_noise_progress.to_string(),
        claude_noise_assistant_no_usage.to_string(),
        claude_usage_1.to_string(),
        claude_escaped_usage.to_owned(),
    ]
    .join("\n");
    let claude_filtered = read_ledger(claude_stream.as_bytes(), LedgerFormat::Claude).unwrap();
    let claude_unfiltered =
        read_ledger_unfiltered(claude_stream.as_bytes(), LedgerFormat::Claude).unwrap();
    assert_eq!(claude_filtered, claude_unfiltered);
    assert_eq!(
        serde_json::to_vec(&claude_filtered).unwrap(),
        serde_json::to_vec(&claude_unfiltered).unwrap()
    );
    assert_eq!(claude_filtered.tokens().total(), Some(43));
}

#[test]
fn read_ledger_file_handles_multi_buffer_transcript() {
    const TARGET_FILE_BYTES: usize = LEDGER_READ_BUFFER_BYTES * 2 + 4096;
    const NOISE_PADDING_LEN: usize = 4096;

    let noise = json!({
        "type": "progress",
        "data": {"output": "x".repeat(NOISE_PADDING_LEN)}
    })
    .to_string();
    let mut body = String::with_capacity(TARGET_FILE_BYTES + NOISE_PADDING_LEN);
    let mut expected_entries: u64 = 0;
    while body.len() < TARGET_FILE_BYTES {
        body.push_str(&noise);
        body.push('\n');
        expected_entries += 1;
        body.push_str(
            &json!({
                "type": "assistant",
                "requestId": format!("req-{expected_entries}"),
                "timestamp": "2026-12-05T00:00:01Z",
                "message": {
                    "id": format!("msg-{expected_entries}"),
                    "model": "model-a",
                    "usage": {"input_tokens": 10, "output_tokens": 5}
                }
            })
            .to_string(),
        );
        body.push('\n');
    }

    let path =
        std::env::temp_dir().join(format!("fw-meters-multi-buf-{}.jsonl", std::process::id()));
    std::fs::write(&path, &body).unwrap();
    let result = read_ledger_file(&path, LedgerFormat::Claude);
    let _ = std::fs::remove_file(&path);

    let ledger = result.unwrap();
    assert_eq!(ledger.entries().len() as u64, expected_entries);
    assert_eq!(ledger.tokens().total(), Some(expected_entries * 15));
}

#[test]
fn prefilter_skips_large_non_usage_stream_within_budget() {
    use std::time::{Duration, Instant};

    const NOISE_LINES: usize = 1_200;
    const USAGE_LINES: usize = 20;
    const NOISE_PAYLOAD_BYTES: usize = 4_096;
    const MAX_WALL_BUDGET: Duration = Duration::from_secs(5);

    let claude_noise = json!({
        "type": "progress",
        "timestamp": "2026-12-05T00:00:00Z",
        "data": {"output": "a".repeat(NOISE_PAYLOAD_BYTES)}
    })
    .to_string();
    assert!(can_skip_line(claude_noise.as_bytes(), LedgerFormat::Claude));

    let mut claude_buf =
        Vec::with_capacity((NOISE_LINES + USAGE_LINES) * (NOISE_PAYLOAD_BYTES + 128));
    for i in 0..NOISE_LINES {
        claude_buf.extend_from_slice(claude_noise.as_bytes());
        claude_buf.push(b'\n');
        if i % (NOISE_LINES / USAGE_LINES) == 0 {
            let usage_row = json!({
                "type": "assistant",
                "requestId": format!("req-{i}"),
                "timestamp": "2026-12-05T00:00:01Z",
                "message": {
                    "id": format!("msg-{i}"),
                    "model": "model-a",
                    "usage": {"input_tokens": 7, "output_tokens": 3}
                }
            })
            .to_string();
            assert!(!can_skip_line(usage_row.as_bytes(), LedgerFormat::Claude));
            claude_buf.extend_from_slice(usage_row.as_bytes());
            claude_buf.push(b'\n');
        }
    }

    let start = Instant::now();
    let ledger = read_ledger(claude_buf.as_slice(), LedgerFormat::Claude).unwrap();
    let elapsed = start.elapsed();

    assert_eq!(ledger.entries().len(), USAGE_LINES);
    assert_eq!(ledger.tokens().total(), Some(USAGE_LINES as u64 * 10));
    assert!(
        elapsed < MAX_WALL_BUDGET,
        "pre-filtered scan of {} bytes took {elapsed:?} (budget {MAX_WALL_BUDGET:?})",
        claude_buf.len()
    );
}
