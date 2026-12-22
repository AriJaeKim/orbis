use fw_core::child_checkpoint::{
    CheckpointContinue, ChildCheckpoint, CHECKPOINT_DIR_ENV, CHECKPOINT_SEQUENCE_ENV,
    CHECKPOINT_TOKENS_ENV, DEFAULT_CHILD_CHECKPOINT_TOKENS, MAX_CHECKPOINT_ARTIFACT_BYTES,
    RUN_ID_ENV,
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
    assert!(!child.checkpoints().exists());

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
