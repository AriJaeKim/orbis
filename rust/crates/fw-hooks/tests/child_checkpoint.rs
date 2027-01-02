use fw_core::child_checkpoint::{
    CheckpointContinue, CheckpointReason, ChildCheckpoint, CHECKPOINT_CADENCE_TOKENS_ENV,
    CHECKPOINT_DIR_ENV, CHECKPOINT_SEQUENCE_ENV, CHECKPOINT_TOKENS_ENV,
    DEFAULT_CHILD_CHECKPOINT_TOKENS, MAX_CHECKPOINT_ARTIFACT_BYTES, RUN_ID_ENV,
    YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS,
};
use fw_hooks::child_checkpoint::{run_io, RENEW_AFTER_TOKENS, UNMANAGED_DIR};
use serde_json::{json, Value};
use std::{collections::HashMap, fs, path::PathBuf};

const LIMIT: u64 = DEFAULT_CHILD_CHECKPOINT_TOKENS;

struct Child {
    root: PathBuf,
    env: HashMap<&'static str, String>,
    rows: Vec<Value>,
    event: Value,
}

impl Child {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("fw-child-hook-{name}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let child = Self {
            rows: vec![json!({"type":"user","sessionId":"s1","message":{
                "role":"user","content":"Port the parser"}})],
            event: json!({"hook_event_name":"PostToolUse","session_id":"s1","cwd":root}),
            env: HashMap::new(),
            root,
        };
        child.config(json!({"enabled": true}));
        child
    }

    fn managed(name: &str) -> Self {
        let mut child = Self::new(name);
        let dir = child.checkpoints();
        child.env.insert(RUN_ID_ENV, "del_1".into());
        child
            .env
            .insert(CHECKPOINT_DIR_ENV, dir.to_str().unwrap().into());
        child
    }

    fn checkpoints(&self) -> PathBuf {
        self.root.join("managed")
    }

    fn config(&self, module: Value) {
        let config = json!({"enabled": true, "modules": {"child_checkpoint": module}});
        fs::write(self.root.join("hooks-config.json"), config.to_string()).unwrap();
    }

    fn reply(&mut self, tokens: u64, content: Value) {
        let id = format!("m{}", self.rows.len());
        // The three input classes add up to the context; output is not part of the request.
        self.rows
            .push(json!({"type":"assistant","sessionId":"s1","message":{
            "role":"assistant","id":id,"model":"claude-test","content":content,
            "usage":{"input_tokens":5,"cache_creation_input_tokens":1000,
                "cache_read_input_tokens":tokens - 1005,"output_tokens":9999}}}));
    }

    fn fire(&self) -> Value {
        let transcript = self.root.join("session.jsonl");
        let body: String = self.rows.iter().map(|row| format!("{row}\n")).collect();
        fs::write(&transcript, body).unwrap();
        let mut event = self.event.clone();
        event["transcript_path"] = json!(transcript);
        run_io(
            event.to_string().as_bytes(),
            None,
            Some(&self.root),
            &|key| self.env.get(key).cloned(),
        )
    }

    fn fires(&self) -> bool {
        self.fire() != json!({})
    }

    fn load(&self) -> ChildCheckpoint {
        ChildCheckpoint::load(&self.checkpoints(), "del_1").unwrap()
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn managed_child_checkpoints_at_the_threshold_and_not_one_token_below() {
    let mut child = Child::managed("threshold");
    child.reply(LIMIT - 1, json!([{"type":"text","text":"Lexer done"}]));
    assert_eq!(child.fire(), json!({}));
    assert!(!child.checkpoints().join("del_1.json").exists());
    assert!(child.checkpoints().join("del_1.session").exists());

    child.reply(LIMIT, json!([
        {"type":"text","text":"Starting the AST"},
        {"type":"tool_use","name":"TodoWrite","input":{"todos":[
            {"content":"Lexer","status":"completed"},{"content":"AST","status":"in_progress"}]}},
        {"type":"tool_use","name":"Edit","input":{"file_path":child.root.join("src").join("ast.rs")}},
        {"type":"tool_use","name":"Write","input":{"file_path":"../outside.rs"}}
    ]));
    let output = child.fire();
    let context = output["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert_eq!(output["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    let line = context.lines().find(|line| line.starts_with('{')).unwrap();
    let outcome: CheckpointContinue = serde_json::from_str(line).unwrap();
    assert_eq!(
        (outcome.outcome.as_str(), outcome.tokens, outcome.sequence),
        ("CONTINUE", LIMIT, 1)
    );
    let size = fs::metadata(&outcome.checkpoint_path).unwrap().len() as usize;
    assert!(size <= MAX_CHECKPOINT_ARTIFACT_BYTES);

    let saved = child.load();
    assert_eq!(saved.goal, "Port the parser");
    assert_eq!(saved.progress, "Lexer done\n\nStarting the AST");
    assert_eq!(saved.remaining, ["AST"]);
    assert_eq!(saved.files, ["src/ast.rs"]);
}

#[test]
fn child_is_told_once_then_again_only_after_growth_or_a_compaction() {
    let mut child = Child::managed("renew");
    child.env.insert(CHECKPOINT_SEQUENCE_ENV, "4".into());
    child.reply(LIMIT + 50, json!([]));
    assert!(child.fires());
    assert_eq!(child.load().sequence, 5);
    child.reply(LIMIT + 49 + RENEW_AFTER_TOKENS, json!([]));
    assert!(!child.fires());
    child.reply(LIMIT + 50 + RENEW_AFTER_TOKENS, json!([]));
    assert!(child.fires());
    assert_eq!(child.load().sequence, 6);

    child
        .rows
        .push(json!({"type":"system","subtype":"compact_boundary","sessionId":"s1"}));
    assert!(
        !child.fires(),
        "occupancy is unknown until the next request"
    );
    child.reply(LIMIT, json!([]));
    assert!(child.fires(), "the child filled up again after compacting");
    assert_eq!(child.load().sequence, 7);
}

#[test]
fn daemon_threshold_wins_over_the_module_and_the_default() {
    let mut child = Child::managed("override");
    child.reply(60_000, json!([]));
    assert!(!child.fires());
    child.config(json!({"enabled": true, "threshold_tokens": null}));
    assert!(!child.fires(), "null means the default threshold");
    child.config(json!({"enabled": true, "threshold_tokens": 50_000}));
    child.env.insert(CHECKPOINT_TOKENS_ENV, "70000".into());
    assert!(!child.fires());
    child.env.remove(CHECKPOINT_TOKENS_ENV);
    assert!(child.fires());
    assert_eq!(child.load().threshold_tokens, 50_000);
}

#[test]
fn only_delegated_children_of_an_enabled_module_are_touched() {
    let mut child = Child::new("scope");
    child.reply(LIMIT, json!([]));
    assert!(!child.fires(), "an ordinary session");

    // A daemon run the daemon will not relaunch must finish by itself.
    child.env.insert(RUN_ID_ENV, "del_1".into());
    child.event["thread_id"] = json!("parent%child");
    assert!(!child.fires());
    child.env.clear();

    child.event["agent_id"] = json!("a1");
    assert!(!child.fires(), "a subagent inside the session");
    child.event.as_object_mut().unwrap().remove("agent_id");

    for config in [
        json!({}),
        json!({"enabled": false}),
        json!({"enabled": true, "threshold_tokens": 5}),
        json!({"enabled": true, "threshold_tokens": "100000"}),
    ] {
        child.config(config);
        assert!(!child.fires());
    }
    child.config(json!({"enabled": true}));
    child.event["hook_event_name"] = json!("PreToolUse");
    assert!(!child.fires());
    assert!(!child.root.join(UNMANAGED_DIR).exists());
}

#[test]
fn unmanaged_children_are_recognised_by_thread_id_or_flag() {
    for (n, (key, value)) in [
        ("thread_id", json!("thr_1%2")),
        ("t3_thread_id", json!("thread:subagent:7")),
        ("subagent", json!(true)),
        ("delegated_child", json!(true)),
    ]
    .into_iter()
    .enumerate()
    {
        let mut child = Child::new(&format!("marker{n}"));
        child.reply(LIMIT, json!([]));
        child.event[key] = value;
        assert!(child.fires(), "{key}");
        let dir = child.root.join(UNMANAGED_DIR);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1, "{key}");
    }
    let mut child = Child::new("markerenv");
    child.reply(LIMIT, json!([]));
    child.env.insert("T3CODE_THREAD_ID", "a%b".into());
    assert!(child.fires());
}

#[test]
fn codex_rollouts_report_tokens_plan_and_patched_files() {
    let mut child = Child::managed("codex");
    let usage = |n: u64| {
        json!({"type":"event_msg","payload":{"type":"token_count","info":{
        "total_token_usage":{"input_tokens":900_000,"cached_input_tokens":0},
        "last_token_usage":{"input_tokens":n,"cached_input_tokens":10}}}})
    };
    child.rows = vec![
        json!({"type":"session_meta","payload":{"id":"s1"}}),
        json!({"type":"event_msg","payload":{"type":"user_message","message":"Fix the bug"}}),
        json!({"type":"response_item","payload":{"type":"function_call","name":"update_plan",
            "arguments":json!({"plan":[{"step":"Test it","status":"pending"}]}).to_string()}}),
        json!({"type":"response_item","payload":{"type":"custom_tool_call","name":"apply_patch",
            "input":"*** Begin Patch\n*** Update File: src/a.rs\n@@\n*** Add File: b.rs\n*** End Patch"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"Patched"}]}}),
        usage(LIMIT - 1),
    ];
    assert!(
        !child.fires(),
        "the cumulative total is not the context size"
    );
    child.rows.push(usage(LIMIT));
    assert!(child.fires());
    let saved = child.load();
    assert_eq!(
        (saved.goal.as_str(), saved.progress.as_str()),
        ("Fix the bug", "Patched")
    );
    assert_eq!(saved.remaining, ["Test it"]);
    assert_eq!(saved.files, ["src/a.rs", "b.rs"]);
}

#[test]
fn a_checkpoint_that_cannot_be_saved_does_not_stop_the_child() {
    let mut child = Child::managed("unwritable");
    child.reply(LIMIT, json!([]));
    fs::write(child.checkpoints(), "a file where the directory belongs").unwrap();
    assert!(!child.fires());
    child.env.insert(CHECKPOINT_DIR_ENV, "relative/dir".into());
    assert!(!child.fires());
}

#[test]
fn corrupt_lines_foreign_sessions_and_error_rows_fail_closed() {
    // 1. Corrupt JSONL line in tail fails closed.
    let mut corrupt = Child::managed("corrupt-tail");
    corrupt.reply(LIMIT, json!([{"type":"text","text":"Almost done"}]));
    let transcript = corrupt.root.join("corrupt.jsonl");
    let body = format!("{}\n{{broken json\n{}\n", corrupt.rows[0], corrupt.rows[1]);
    fs::write(&transcript, body).unwrap();
    let mut event = corrupt.event.clone();
    event["transcript_path"] = json!(transcript);
    let out = run_io(
        event.to_string().as_bytes(),
        None,
        Some(&corrupt.root),
        &|key| corrupt.env.get(key).cloned(),
    );
    assert_eq!(out, json!({}));
    assert!(!corrupt.checkpoints().join("del_1.json").exists());

    // 2. Foreign Claude sessionId and error rows are ignored / fail closed.
    let mut foreign = Child::managed("foreign-session");
    foreign.rows.push(json!({
        "type": "user", "sessionId": "other-session",
        "message": {"role": "user", "content": "Foreign goal"}
    }));
    foreign.rows.push(json!({
        "type": "assistant", "sessionId": "other-session",
        "message": {
            "role": "assistant", "id": "m-other", "model": "claude-test",
            "content": [{"type": "text", "text": "Foreign progress"}],
            "usage": {"input_tokens": 5, "cache_creation_input_tokens": 1000,
                "cache_read_input_tokens": LIMIT - 1005, "output_tokens": 10}
        }
    }));
    assert!(!foreign.fires(), "foreign session usage must not trigger checkpoint");

    // API error row with usage must not trigger, and an API error after a valid turn fails closed.
    let mut err_child = Child::managed("api-error");
    err_child.rows.push(json!({
        "type": "assistant", "sessionId": "s1", "isApiErrorMessage": true,
        "message": {
            "role": "assistant", "id": "m-err", "model": "claude-test",
            "content": [{"type": "text", "text": "Error text"}],
            "usage": {"input_tokens": 5, "cache_creation_input_tokens": 1000,
                "cache_read_input_tokens": LIMIT - 1005, "output_tokens": 10}
        }
    }));
    assert!(!err_child.fires(), "isApiErrorMessage row must not trigger checkpoint");

    err_child.rows.clear();
    err_child.rows.push(json!({"type":"user","sessionId":"s1","message":{
        "role":"user","content":"Port the parser"}}));
    err_child.reply(LIMIT, json!([{"type":"text","text":"Real progress"}]));
    err_child.rows.push(json!({
        "type": "system", "sessionId": "s1", "subtype": "api_error", "error": "rate_limit"
    }));
    assert!(!err_child.fires(), "API error after response must fail closed");

    // 3. Codex rollout with foreign session_meta fails closed.
    let mut codex = Child::managed("codex-foreign");
    codex.rows = vec![
        json!({"type":"session_meta","payload":{"id":"other-session"}}),
        json!({"type":"event_msg","payload":{"type":"user_message","message":"Other task"}}),
        json!({"type":"event_msg","payload":{"type":"token_count","info":{
            "last_token_usage":{"input_tokens":LIMIT,"cached_input_tokens":0}}}}),
    ];
    assert!(!codex.fires(), "foreign Codex session_meta must fail closed");
}

#[test]
fn codex_token_counts_need_a_session_meta_that_names_this_session() {
    let count = json!({"type":"event_msg","payload":{"type":"token_count","info":{
        "last_token_usage":{"input_tokens":LIMIT,"cached_input_tokens":0}}}});
    let mut codex = Child::managed("codex-unattributed");
    for (label, meta) in [
        ("no session_meta", None),
        ("empty id", Some(json!({"type":"session_meta","payload":{"id":""}}))),
        ("missing id", Some(json!({"type":"session_meta","payload":{}}))),
    ] {
        codex.rows = meta.into_iter().chain([count.clone()]).collect();
        assert_eq!(codex.fire(), json!({}), "{label}");
        assert!(!codex.checkpoints().join("del_1.json").exists(), "{label}");
    }

    // A usage record names its own session, so it needs no session_meta.
    codex.rows = vec![json!({"type":"token_usage_record","payload":{"session_id":"s1",
        "usage":{"input_tokens":LIMIT,"cached_input_tokens":0}}})];
    assert!(codex.fires());
}

#[test]
fn a_nested_cli_that_runs_a_tool_first_cannot_take_the_run() {
    for start in ["SessionStart", "UserPromptSubmit"] {
        let mut outer = Child::managed(&format!("nested-first-{start}"));
        outer.reply(LIMIT, json!([{"type":"text","text":"Outer work"}]));
        outer.event["hook_event_name"] = json!(start);
        assert_eq!(outer.fire(), json!({}), "{start} only records the owner");
        assert!(!outer.checkpoints().join("del_1.json").exists());
        outer.event["hook_event_name"] = json!("PostToolUse");

        // The nested CLI finishes a tool call before the outer call that started it returns.
        let transcript = outer.root.join("nested.jsonl");
        let row = json!({"type":"assistant","sessionId":"nested","message":{
            "role":"assistant","id":"n1","model":"claude-test",
            "content":[{"type":"text","text":"Nested work"}],
            "usage":{"input_tokens":LIMIT,"cache_creation_input_tokens":0,
                "cache_read_input_tokens":0,"output_tokens":1}}});
        fs::write(&transcript, format!("{row}\n")).unwrap();
        for event in ["SessionStart", "UserPromptSubmit", "PostToolUse"] {
            let mut nested = outer.event.clone();
            nested["hook_event_name"] = json!(event);
            nested["session_id"] = json!("nested");
            nested["transcript_path"] = json!(transcript);
            let out = run_io(nested.to_string().as_bytes(), None, Some(&outer.root), &|key| {
                outer.env.get(key).cloned()
            });
            assert_eq!(out, json!({}), "{start} {event}");
        }
        assert!(!outer.checkpoints().join("del_1.json").exists());

        let owner = fs::read_to_string(outer.checkpoints().join("del_1.session")).unwrap();
        assert_eq!(owner, "s1");
        assert!(outer.fires());
        assert_eq!(outer.load().progress, "Outer work");
    }
}

#[test]
fn managed_session_pin_blocks_nested_cli_and_config_parent_fallback_works() {
    // 1. First event pins session_id "s1" even below threshold; nested CLI "s2" cannot write.
    let mut outer = Child::managed("session-pin");
    outer.reply(LIMIT - 100, json!([{"type":"text","text":"Outer work"}]));
    assert!(!outer.fires());

    let mut nested = outer.event.clone();
    nested["session_id"] = json!("nested-s2");
    let nested_transcript = outer.root.join("nested.jsonl");
    let nested_rows = [
        json!({"type":"user","sessionId":"nested-s2","message":{"role":"user","content":"Nested"}}),
        json!({"type":"assistant","sessionId":"nested-s2","message":{
            "role":"assistant","id":"nm1","model":"claude-test",
            "content":[{"type":"text","text":"Nested progress"}],
            "usage":{"input_tokens":5,"cache_creation_input_tokens":1000,
                "cache_read_input_tokens":LIMIT - 1005,"output_tokens":10}}}),
    ];
    fs::write(
        &nested_transcript,
        nested_rows.map(|r| format!("{r}\n")).concat(),
    )
    .unwrap();
    nested["transcript_path"] = json!(nested_transcript);
    let nested_out = run_io(
        nested.to_string().as_bytes(),
        None,
        Some(&outer.root),
        &|key| outer.env.get(key).cloned(),
    );
    assert_eq!(nested_out, json!({}), "nested CLI must not hijack outer checkpoint");
    assert!(!outer.checkpoints().join("del_1.json").exists());

    // Outer child still checkpoints when it crosses threshold.
    outer.reply(LIMIT, json!([{"type":"text","text":"Outer done"}]));
    assert!(outer.fires());
    assert_eq!(outer.load().goal, "Port the parser");

    // 2. Unmanaged child with --config only (no --skill-dir) falls back to config_path.parent().
    let mut unmanaged = Child::new("config-parent-fallback");
    unmanaged.reply(LIMIT, json!([{"type":"text","text":"Done"}]));
    unmanaged.event["thread_id"] = json!("thr_1%2");
    let transcript = unmanaged.root.join("session.jsonl");
    let body: String = unmanaged.rows.iter().map(|r| format!("{r}\n")).collect();
    fs::write(&transcript, body).unwrap();
    let mut ev = unmanaged.event.clone();
    ev["transcript_path"] = json!(transcript);
    let cfg = unmanaged.root.join("hooks-config.json");
    let out = run_io(ev.to_string().as_bytes(), Some(&cfg), None, &|_| None);
    assert_ne!(out, json!({}));
    assert_eq!(
        fs::read_dir(unmanaged.root.join(UNMANAGED_DIR)).unwrap().count(),
        1
    );
}

#[test]
fn young_daly_cadence_writes_silent_preempt_yield_and_never_suppresses_context_threshold() {
    let mut child = Child::managed("young-daly-cadence");
    child.env.insert(
        CHECKPOINT_CADENCE_TOKENS_ENV,
        YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS.to_string(),
    );

    // Below first Young-Daly cadence: no checkpoint file and no hook message.
    child.reply(
        YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS - 1,
        json!([{"type":"text","text":"Early work"}]),
    );
    assert_eq!(child.fire(), json!({}));
    assert!(!child.checkpoints().join("del_1.json").exists());

    // At first cadence (26_600): silently persists PreemptYield without stopping child.
    child.reply(
        YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS,
        json!([{"type":"text","text":"Stage 1"}]),
    );
    assert_eq!(child.fire(), json!({}));
    let first = child.load();
    assert_eq!(first.reason, CheckpointReason::PreemptYield);
    assert_eq!(first.sequence, 1);
    assert_eq!(first.tokens, YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS);

    // Below second cadence (53_199): no duplicate write.
    child.reply(
        YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS * 2 - 1,
        json!([{"type":"text","text":"Still stage 1"}]),
    );
    assert_eq!(child.fire(), json!({}));
    assert_eq!(child.load().sequence, 1);

    // At second cadence (53_200): silently advances PreemptYield checkpoint to sequence 2.
    child.reply(
        YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS * 2,
        json!([{"type":"text","text":"Stage 2"}]),
    );
    assert_eq!(child.fire(), json!({}));
    let second = child.load();
    assert_eq!(second.reason, CheckpointReason::PreemptYield);
    assert_eq!(second.sequence, 2);
    assert_eq!(second.tokens, YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS * 2);

    // A PreemptYield within RENEW_AFTER_TOKENS (10k) of the 100k threshold must NEVER
    // suppress the real ContextThreshold CONTINUE stop at 100k.
    let near_limit = LIMIT - 5_000;
    child.reply(near_limit, json!([{"type":"text","text":"Stage 3"}]));
    assert_eq!(child.fire(), json!({}));
    let near = child.load();
    assert_eq!(near.reason, CheckpointReason::PreemptYield);
    assert_eq!(near.sequence, 3);
    assert_eq!(near.tokens, near_limit);

    child.reply(LIMIT, json!([{"type":"text","text":"Hit context limit"}]));
    let out = child.fire();
    let context = out["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("real ContextThreshold must not be suppressed by prior PreemptYield");
    assert!(context.contains("CONTINUE"), "{context}");
    let at_limit = child.load();
    assert_eq!(at_limit.reason, CheckpointReason::ContextThreshold);
    assert_eq!(at_limit.sequence, 4);
    assert_eq!(at_limit.tokens, LIMIT);

    // Duplicate ContextThreshold within 10k is still suppressed as before.
    child.reply(LIMIT + RENEW_AFTER_TOKENS - 1, json!([]));
    assert_eq!(child.fire(), json!({}));
    assert_eq!(child.load().sequence, 4);
}
