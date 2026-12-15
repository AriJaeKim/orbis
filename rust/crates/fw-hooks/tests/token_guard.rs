use fw_core::compact_log::TAIL_BYTES;
use fw_core::turn_meter::prompt_cache::LARGE_PROMPT_TOKENS;
use fw_hooks::guards::{run_with_reader, GuardCli};
use fw_hooks::surgical_read_guard::SURGICAL_READ_BYTE_THRESHOLD;
use serde_json::{json, Value};
use std::{fs, path::PathBuf};

struct Session(PathBuf);

impl Session {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("fw-token-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let path = path.canonicalize().unwrap();
        fs::write(
            path.join("config.json"),
            json!({"enabled":true, "modules":{
                "prompt_cache_guard":{"enabled":true,"strict":true},
                "surgical_read_guard":{"enabled":true}
            }})
            .to_string(),
        )
        .unwrap();
        Self(path)
    }

    fn invoke(&self, rows: &[Value], event: Value) -> Value {
        let body = rows
            .iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>();
        self.invoke_jsonl(&body, event)
    }

    fn invoke_jsonl(&self, body: &str, mut event: Value) -> Value {
        let transcript = self.0.join("session.jsonl");
        fs::write(&transcript, body).unwrap();
        event["transcript_path"] = json!(transcript);
        event["session_id"] = json!("current");
        event["cwd"] = json!(self.0);
        let module = if event["hook_event_name"] == "UserPromptSubmit" {
            "prompt_cache_guard"
        } else {
            "surgical_read_guard"
        };
        let cli = GuardCli {
            config: self.0.join("config.json"),
            module: module.into(),
        };
        let output = run_with_reader(&cli, event.to_string().as_bytes());
        assert!(!output.contains("private-test-data"));
        let result: Value = serde_json::from_str(&output).unwrap();
        assert!(result["hookSpecificOutput"]
            .get("permissionDecision")
            .is_none());
        assert!(result["hookSpecificOutput"].get("updatedInput").is_none());
        result
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn reply(id: &str, read: u64) -> Value {
    json!({"type":"assistant","sessionId":"current","message":{
        "id":id,"model":"model","content":"private-test-data","usage":{
            "input_tokens":0, "cache_creation_input_tokens":LARGE_PROMPT_TOKENS-read,
            "cache_read_input_tokens":read
        }
    }})
}

fn codex_reply(id: &str, read: u64) -> Value {
    json!({"type":"token_usage_record","payload":{
        "thread_id":"current","response_id":id,"model":"model",
        "usage":{"input_tokens":LARGE_PROMPT_TOKENS,"cached_input_tokens":read},
        "thread_token_usage":{"input_tokens":LARGE_PROMPT_TOKENS,"cached_input_tokens":0}
    }})
}

#[test]
fn codex_and_claude_warn_on_the_same_distinct_replies_and_clear_on_recovery() {
    let session = Session::new("providers");
    let check =
        |rows: &[Value]| session.invoke(rows, json!({"hook_event_name":"UserPromptSubmit"}));
    for cached in [0, LARGE_PROMPT_TOKENS] {
        let prior = codex_reply("a", cached);
        let last = codex_reply("b", 0);
        let expected = check(&[reply("a", cached), reply("b", 0)]);
        assert_ne!(expected, json!({}));
        assert_eq!(
            check(&[prior.clone(), last.clone(), prior, last.clone()]),
            expected
        );
        assert_eq!(check(&[last.clone(), last.clone()]), json!({}));
        let mut recovery = codex_reply("c", LARGE_PROMPT_TOKENS);
        recovery["payload"]["session_id"] = json!("current");
        assert_eq!(
            check(&[codex_reply("a", cached), last, recovery]),
            json!({})
        );
    }
}

#[test]
fn codex_legacy_echoes_neither_create_nor_revive_advisories() {
    let session = Session::new("codex-echo");
    let check =
        |rows: &[Value]| session.invoke(rows, json!({"hook_event_name":"UserPromptSubmit"}));
    let snapshot = |cached| {
        json!({"type":"event_msg","payload":{"type":"token_count",
        "info":{"last_token_usage":{"input_tokens":LARGE_PROMPT_TOKENS,"cached_input_tokens":cached}}}})
    };
    let mut rows = vec![codex_reply("a", 0), snapshot(0), snapshot(0)];
    assert_eq!(check(&rows), json!({}));
    rows.extend([codex_reply("b", 0), snapshot(0)]);
    assert_ne!(check(&rows), json!({}));
    rows.push(snapshot(LARGE_PROMPT_TOKENS));
    assert_eq!(check(&rows), json!({}));
}

#[test]
fn codex_requires_verified_session_model_counts_and_uncompacted_bounded_history() {
    let session = Session::new("codex-history");
    let check =
        |rows: &[Value]| session.invoke(rows, json!({"hook_event_name":"UserPromptSubmit"}));
    let first = codex_reply("a", 0);
    let last = codex_reply("b", 0);
    for field in ["response_id", "thread_id", "model", "usage"] {
        let mut invalid = last.clone();
        invalid["payload"][field] = Value::Null;
        assert_eq!(check(&[first.clone(), invalid]), json!({}));
    }
    for field in ["session_id", "thread_id", "model"] {
        let mut different = last.clone();
        different["payload"][field] = json!("other");
        assert_eq!(check(&[first.clone(), different]), json!({}));
    }
    let mut unknown = codex_reply("unknown", 0);
    unknown["payload"]["usage"]
        .as_object_mut()
        .unwrap()
        .remove("cached_input_tokens");
    for boundary in [
        unknown,
        json!({"type":"compacted","payload":{}}),
        json!({"type":"event_msg","payload":{"type":"context_compacted"}}),
        json!({"type":"session_meta","payload":{"id":"current"}}),
        json!({"type":"response_item","padding":"x".repeat(TAIL_BYTES as usize)}),
    ] {
        assert_eq!(check(&[first.clone(), boundary, last.clone()]), json!({}));
    }
    assert_eq!(check(&[reply("a", 0), last.clone()]), json!({}));
    let mut rows = vec![first.clone()];
    const HISTORY_ROWS: usize = 128;
    rows.extend(vec![json!({"type":"response_item"}); HISTORY_ROWS - 1]);
    rows.push(last.clone());
    assert_eq!(check(&rows), json!({}));
    let body = format!("{first}\n{last}\n");
    let event = json!({"hook_event_name":"UserPromptSubmit"});
    assert_ne!(
        session.invoke_jsonl(&format!("{body}{{"), event.clone()),
        json!({})
    );
    assert_eq!(
        session.invoke_jsonl(&format!("{body}{{\n"), event),
        json!({})
    );
}

#[test]
fn measured_misses_and_possible_invalidation_are_advisory_even_when_strict() {
    let session = Session::new("misses");
    let event = json!({"hook_event_name":"UserPromptSubmit"});
    let cold = reply("last", 0);
    let check = |rows: &[Value]| session.invoke(rows, event.clone());
    assert_eq!(check(std::slice::from_ref(&cold)), json!({}));
    assert_eq!(check(&[cold.clone(), cold.clone()]), json!({}));
    let misses = check(&[reply("prior", 0), cold.clone(), cold.clone()]);
    assert!(misses["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains("consecutive"));
    let drop = check(&[reply("prior", LARGE_PROMPT_TOKENS), cold.clone()]);
    assert!(drop["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains("invalidated"));
    assert_eq!(
        check(&[
            reply("prior", 0),
            cold,
            reply("recovery", LARGE_PROMPT_TOKENS)
        ]),
        json!({})
    );
}

#[test]
fn repeated_misses_and_idle_compaction_are_both_reported() {
    let session = Session::new("idle-misses");
    let output = session.invoke(
        &[reply("first", 0), reply("last", 0)],
        json!({"hook_event_name":"UserPromptSubmit","active_context_tokens":100_001,"idle_secs":301}),
    );
    let hint = output["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(hint.contains("consecutive") && hint.contains("Compact"));
}

#[test]
fn unrelated_compactions_and_a_partial_tail_preserve_session_evidence() {
    let session = Session::new("partial");
    let event = json!({"hook_event_name":"UserPromptSubmit"});
    let first = reply("first", 0);
    let last = reply("last", 0);
    let rows = format!("{first}\n{last}\n");
    let expected = session.invoke_jsonl(&rows, event.clone());
    assert_ne!(expected, json!({}));
    for boundary in [
        json!({"type":"system","subtype":"compact_boundary","sessionId":"other"}),
        json!({"type":"system","subtype":"compact_boundary","sessionId":"current","isSidechain":true}),
    ] {
        assert_eq!(
            session.invoke(&[first.clone(), boundary, last.clone()], event.clone()),
            expected
        );
    }
    assert_eq!(
        session.invoke_jsonl(&format!("{rows}{{\"type\":"), event.clone()),
        expected
    );
    assert_eq!(
        session.invoke_jsonl(&format!("{rows}{{\"type\":\n"), event),
        json!({})
    );
}

#[test]
fn evidence_does_not_cross_models_sessions_compaction_missing_counts_or_the_tail_budget() {
    let session = Session::new("boundaries");
    let check =
        |rows: &[Value]| session.invoke(rows, json!({"hook_event_name":"UserPromptSubmit"}));
    let cold = reply("last", 0);
    for (field, value) in [("sessionId", json!("other")), ("isSidechain", json!(true))] {
        let mut other = reply("other", 0);
        other[field] = value;
        assert_eq!(check(&[other, cold.clone()]), json!({}));
    }
    for separator in [
        json!({"type":"system","subtype":"compact_boundary","sessionId":"current"}),
        json!({"padding":"x".repeat(TAIL_BYTES as usize)}),
    ] {
        assert_eq!(
            check(&[reply("first", 0), separator, cold.clone()]),
            json!({})
        );
    }
    let mut switched = reply("prior", 0);
    switched["message"]["model"] = json!("other");
    assert_eq!(check(&[switched, cold]), json!({}));
    for invalid in [
        json!(null),
        json!(-1),
        json!(false),
        json!("0"),
        json!(u64::MAX),
    ] {
        let mut bad = reply("latest", 0);
        bad["message"]["usage"]["cache_read_input_tokens"] = invalid;
        assert_eq!(
            check(&[reply("first", 0), reply("second", 0), bad]),
            json!({})
        );
    }
}

#[test]
fn redundant_reads_require_a_successful_unbounded_read_without_a_later_edit() {
    let session = Session::new("reread");
    let path = session.0.join("large.rs");
    fs::write(&path, vec![b'x'; SURGICAL_READ_BYTE_THRESHOLD + 1]).unwrap();
    let event = json!({"hook_event_name":"PreToolUse","tool_name":"Read","tool_input":{"file_path":"large.rs"}});
    let prior = json!({"type":"assistant","sessionId":"current","message":{"content":[
        {"type":"tool_use","name":"Read","id":"tool","input":{"file_path":path}}
    ]}});
    let result = json!({"type":"user","sessionId":"current","message":{"content":[
        {"type":"tool_result","tool_use_id":"tool","content":"private-test-data"}
    ]}});
    let check = |rows: &[Value]| session.invoke(rows, event.clone());
    let first = check(&[]);
    assert!(first["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains("outline"));
    assert_eq!(check(std::slice::from_ref(&prior)), first);
    let rows = [prior.clone(), result.clone()];
    let repeated = check(&rows);
    let hint = repeated["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(hint.contains("already read") && !hint.contains("in full"));
    for field in ["name", "id"] {
        let mut malformed = prior.clone();
        malformed["message"]["content"][0][field] = Value::Null;
        assert_eq!(check(&[prior.clone(), result.clone(), malformed]), repeated);
    }
    let mut range = event.clone();
    range["tool_input"]["limit"] = json!(10);
    assert_eq!(session.invoke(&rows, range), json!({}));
    let mut failed = result.clone();
    failed["message"]["content"][0]["is_error"] = json!(true);
    assert_eq!(check(&[prior.clone(), failed]), first);
    let mut edit = prior.clone();
    edit["message"]["content"][0]["name"] = json!("Edit");
    assert_eq!(check(&[prior.clone(), result.clone(), edit]), first);
    for (field, value) in [("limit", json!(10)), ("file_path", json!("other.rs"))] {
        let mut different = prior.clone();
        different["message"]["content"][0]["input"][field] = value;
        assert_eq!(check(&[different, result.clone()]), first);
    }
}

#[test]
fn codex_null_session_id_untyped_rows_and_streamed_chunks_do_not_suppress_warnings() {
    let session = Session::new("codex-review-fixes");
    let event = json!({"hook_event_name":"UserPromptSubmit"});
    let check = |rows: &[Value]| session.invoke(rows, event.clone());

    let mut null_a = codex_reply("r1", 0);
    let mut null_b = codex_reply("r2", 0);
    null_a["payload"]["session_id"] = Value::Null;
    null_b["payload"]["session_id"] = Value::Null;
    let warn = check(&[null_a, null_b]);
    assert!(warn["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .is_some_and(|s| s.contains("zero cache reads")));

    let untyped = json!({"note": "metadata-without-type"});
    assert_eq!(
        check(&[untyped, codex_reply("u1", 0), codex_reply("u2", 0)]),
        warn
    );

    let mut partial = reply("stream-1", 0);
    partial["message"]["usage"]["input_tokens"] = json!(10);
    let final_chunk = reply("stream-1", 0);
    let second = reply("stream-2", 0);
    let claude_warn = check(&[partial, final_chunk, second]);
    assert!(claude_warn["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .is_some_and(|s| s.contains("zero cache reads")));
}
