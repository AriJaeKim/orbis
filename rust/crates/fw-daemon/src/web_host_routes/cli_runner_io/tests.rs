use super::*;
use std::sync::atomic::AtomicU64;

#[test]
fn noisy_codex_stream_keeps_bounded_images_with_or_without_text() {
    let limit = MAX_CLI_PROMPT_OUTPUT_BYTES;
    let status = format!("{{\"type\":\"init\",\"detail\":\"{}\"}}\n", "a".repeat(8192));
    let noise = status.repeat(limit / status.len() + 1);
    let image = r#"{"type":"item.completed","item":{"type":"image_generation","savedPath":"one.png"}}"#;
    let message = r#"{"type":"item.completed","item":{"type":"agent_message","text":"done"}}"#;
    for tail in ["", message] {
        let input = format!("{image}\n{noise}{image}\n{tail}");
        assert!(input.len() > limit);
        let (bytes, images, cut) = read_and_stream_stdout(
            input.as_bytes(), limit, true, None, || {}, Instant::now(), &AtomicU64::new(0),
        ).unwrap();
        assert!(cut);
        assert_eq!(bytes, tail.as_bytes());
        assert_eq!(images, [PathBuf::from("one.png")]);
    }
}

#[test]
fn normal_chunks_and_repeated_status_frames_are_quiet() {
    let status = "{\"type\":\"status\",\"message\":\"still working\"}\n".repeat(10);
    let text = "Checking the first file.\nPreparing a summary.\nThe final check passed.\n";
    let stream = format!(
        "{status}{{\"type\":\"delta\",\"text\":\"{0}\"}}\n{status}",
        text.trim().replace('\n', " ")
    );
    for (input, json) in [(text, false), (&stream, true)] {
        let (a, b) = input.as_bytes().split_at(input.len() / 2);
        let (out, _, cut) = read_and_stream_stdout(
            a.chain(b),
            input.len(),
            json,
            None,
            || panic!("unexpected repetition advisory"),
            Instant::now(),
            &AtomicU64::new(0),
        ).unwrap();
        assert!(!cut);
        assert_eq!(out, input.as_bytes());
    }
}

#[test]
fn repeated_deltas_warn_once_and_preserve_trace_and_final_reply() {
    let event = concat!(
        r#"{"type":"stream_event","event":{"type":"content_block_delta","#,
        r#""delta":{"type":"text_delta","text":"retry the same route\n"}}}"#,
        "\n"
    );
    let first = event.repeat(3);
    let rest = format!(
        "{}{}",
        event.repeat(6),
        r#"{"type":"result","result":"finished"}"#
    );
    let input = format!("{first}{rest}");
    let mut traces = Vec::new();
    let mut warned = false;
    let (out, ..) = read_and_stream_stdout(
        first.as_bytes().chain(rest.as_bytes()),
        input.len(),
        true,
        Some(&mut |line| traces.push(line.to_vec())),
        || warned = true,
        Instant::now(),
        &AtomicU64::new(0),
    ).unwrap();
    assert!(warned);
    assert_eq!(out, input.as_bytes());
    assert!(
        traces
            .iter()
            .map(Vec::as_slice)
            .eq(input.lines().map(str::as_bytes))
    );
    assert_eq!(
        extract_cli_stream_reply(std::str::from_utf8(&out).unwrap()).unwrap(),
        "finished"
    );
}

#[test]
fn assistant_summary_counts_only_without_streamed_text() {
    let line = "retry the same route\n";
    let delta = serde_json::json!({
        "type": "stream_event",
        "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": line}}
    });
    let summary = serde_json::json!({
        "type": "assistant",
        "message": {"content": [{"type": "text", "text": line.repeat(2)}]}
    });
    // Two lines plus their replay would falsely reach the four-line threshold,
    // while a subsequent summary-only assistant turn after a streamed turn still counts.
    let user_msg = serde_json::json!({
        "type": "message",
        "role": "user",
        "text": line.repeat(4)
    });
    let assistant_msg = serde_json::json!({
        "type": "message",
        "role": "assistant",
        "text": line.repeat(4)
    });
    for (input, expected) in [
        (format!("{delta}\n{delta}\n{summary}"), false),
        (format!("{summary}\n{summary}"), true),
        (format!("{delta}\n{delta}\n{summary}\n{summary}"), true),
        (format!("{user_msg}"), false),
        (format!("{assistant_msg}"), true),
    ] {
        let mut warned = false;
        let (out, ..) = read_and_stream_stdout(
            input.as_bytes(),
            input.len(),
            true,
            None,
            || warned = true,
            Instant::now(),
            &AtomicU64::new(0),
        ).unwrap();
        assert_eq!(warned, expected);
        assert_eq!(out, input.as_bytes());
    }
}

#[test]
fn plain_loop_crosses_a_split_utf8_character_and_still_drains() {
    let phrase = "try the same route \u{2603}\n";
    let input = phrase.repeat(4);
    let (a, b) = input.as_bytes().split_at(phrase.len() - 2);
    let mut reader = a.chain(b).chain(&b"extra bytes past the capture limit"[..]);
    let mut warned = false;
    let (out, _, cut) = read_and_stream_stdout(
        &mut reader,
        input.len() - 1,
        false,
        None,
        || warned = true,
        Instant::now(),
        &AtomicU64::new(0),
    ).unwrap();
    assert!(warned && cut);
    assert_eq!(out, input.as_bytes());
    assert_eq!(reader.read(&mut [0]).unwrap(), 0);
}

#[test]
fn prompt_budget_report_preserves_only_numeric_source_sizes_in_cli_usage() {
    let store = PromptTraceStore::new();
    let id = "pr_budget";
    let frame = json!({"type":"result","result":"ok","usage":{
        "input_tokens":80, "cache_read_input_tokens":20, "cache_creation_input_tokens":10,
        "tools_bytes":72, "skills_bytes":11, "rag_bytes":0, "hooks_bytes":-1,
        "other_bytes":900, "raw":"private",
    }});
    emit_stream_line_to_trace(
        frame.to_string().as_bytes(),
        id, &store, Instant::now(), &AtomicBool::new(false),
    );
    let trace = store.snapshot(id, None);
    let usage = &trace.events.last().unwrap().execution.as_ref().unwrap()["usage"];
    assert_eq!(*usage, json!({
        "input_tokens":80, "cache_read_input_tokens":20, "cache_creation_input_tokens":10,
        "tools_bytes":72, "skills_bytes":11, "rag_bytes":0,
    }));
}
