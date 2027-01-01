//! `handoff_snapshot` lifecycle events, driven through the real `fw-hook-shim` binary.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const LIMIT: u64 = 150_000;
const NOW: &str = "2026-12-22T12:00:00Z";
const MAX_SNAPSHOT_BYTES: usize = 4_096;
const MAX_DELTA_BYTES: usize = fw_hooks::inject::TURN_ONE_HOOK_BUDGET_BYTES;

struct Host(PathBuf);

impl Host {
    fn new(tag: &str, options: Value) -> Self {
        let path = std::env::temp_dir().join(format!("fw-lifecycle-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        let host = Self(path);
        host.configure(options);
        host.git_head('1');
        host.dispatches(&[("pr-1", "in_flight"), ("pr-2", "blocked")]);
        host
    }

    fn configure(&self, options: Value) {
        let mut module = json!({
            "enabled": true,
            "handoff_path": self.path("handoff.md"),
            "state_root": self.path("state"),
            "dispatch_ledger_path": self.path("ledger.json"),
        });
        for (key, value) in options.as_object().unwrap() {
            module[key] = value.clone();
        }
        let config = json!({
            "enabled": true,
            "roots": {"references": [self.0]},
            "modules": {"handoff_snapshot": module, "auto_clear": {"token_limit": LIMIT}},
        });
        fs::write(self.path("hooks-config.json"), config.to_string()).unwrap();
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn git_head(&self, digit: char) {
        fs::create_dir_all(self.path(".git")).unwrap();
        fs::write(self.path(".git/HEAD"), digit.to_string().repeat(40)).unwrap();
    }

    fn dispatches(&self, rows: &[(&str, &str)]) {
        let rows: serde_json::Map<String, Value> = rows
            .iter()
            .map(|(id, state)| {
                let row = json!({"id": id, "state": state, "owner": "o", "task": "t".repeat(200)});
                ((*id).to_owned(), row)
            })
            .collect();
        let ledger = json!({"schema": 1, "rows": rows});
        fs::write(self.path("ledger.json"), ledger.to_string()).unwrap();
    }

    fn transcript(&self, rows: &[Value]) {
        let body: String = rows.iter().map(|row| format!("{row}\n")).collect();
        self.transcript_raw(&body);
    }

    fn transcript_raw(&self, body: &str) {
        fs::write(self.path("session.jsonl"), body).unwrap();
    }

    fn send_at(&self, now: &str, name: &str, extra: Value) -> Output {
        self.send_at_with_env(now, name, extra, &[])
    }

    fn send_at_with_env(
        &self,
        now: &str,
        name: &str,
        extra: Value,
        extra_env: &[(&str, &str)],
    ) -> Output {
        let mut event = json!({
            "hook_event_name": name,
            "session_id": "s-1",
            "cwd": self.0,
            "transcript_path": self.path("session.jsonl"),
        });
        for (key, value) in extra.as_object().unwrap() {
            event[key] = value.clone();
        }
        self.send_raw_with_env(now, event.to_string().as_bytes(), extra_env)
    }

    fn send_raw(&self, now: &str, stdin: &[u8]) -> Output {
        self.send_raw_with_env(now, stdin, &[])
    }

    fn send_raw_with_env(&self, now: &str, stdin: &[u8], extra_env: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_fw-hook-shim"));
        cmd.args(["--module", "handoff_snapshot", "--skill-dir"])
            .arg(&self.0)
            .env("FLEET_WATCH_TEST_NOW", now)
            .env_remove("T3CODE_THREAD_ID")
            .env_remove("CLAUDE_CODE_DISABLE_1M_CONTEXT");
        for (key, value) in extra_env {
            cmd.env(key, value);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin).unwrap();
        child.wait_with_output().unwrap()
    }

    fn send(&self, name: &str, extra: Value) -> Output {
        self.send_at(NOW, name, extra)
    }

    fn compact(&self, trigger: &str) -> Output {
        self.send("PreCompact", json!({"trigger": trigger}))
    }

    fn compact_with_env(&self, trigger: &str, extra_env: &[(&str, &str)]) -> Output {
        self.send_at_with_env(NOW, "PreCompact", json!({"trigger": trigger}), extra_env)
    }

    fn snapshot(&self) -> Option<String> {
        fs::read_to_string(self.path("handoff.md")).ok()
    }

    fn state_file(&self, prefix: &str) -> PathBuf {
        fs::read_dir(self.path("state"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                name.starts_with(prefix) && name.ends_with(".json")
            })
            .unwrap()
    }

    fn state(&self) -> Value {
        serde_json::from_slice(&fs::read(self.state_file("lifecycle-")).unwrap()).unwrap()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn reply(tokens: u64) -> Value {
    reply_for("m", "model", tokens)
}

fn reply_for(id: &str, model: &str, tokens: u64) -> Value {
    json!({"type": "assistant", "sessionId": "s-1", "message": {
        "id": id, "model": model, "role": "assistant", "content": "working",
        "usage": {"input_tokens": 1, "cache_creation_input_tokens": 0,
                  "cache_read_input_tokens": tokens - 2, "output_tokens": 1}
    }})
}

fn assert_silent(out: &Output) {
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
}

/// Injected context, or `None` for the `{}` no-op.
fn context(out: &Output, event: &str) -> Option<String> {
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    if body == json!({}) {
        return None;
    }
    let inner = &body["hookSpecificOutput"];
    assert_eq!(inner["hookEventName"], event);
    Some(inner["additionalContext"].as_str().unwrap().to_owned())
}

fn sha256(path: &Path) -> String {
    format!("{:x}", Sha256::digest(fs::read(path).unwrap()))
}

#[test]
fn pre_compact_writes_a_bounded_verified_snapshot_and_stays_silent() {
    for provider in ["claude", "codex", "antigravity"] {
        for trigger in ["manual", "auto"] {
            let host = Host::new(&format!("pre-{provider}-{trigger}"), json!({}));
            let out = host.send(
                "PreCompact",
                json!({"trigger": trigger, "provider": provider,
                       "last_assistant_message": "é".repeat(8_000)}),
            );
            assert_silent(&out);
            let text = host.snapshot().expect("snapshot");
            assert!(text.contains("before compaction") && text.contains("pr-1 [in_flight]"));
            assert!(text.len() <= MAX_SNAPSHOT_BYTES);
            assert_eq!(
                host.state()["snapshot_sha256"],
                sha256(&host.path("handoff.md"))
            );
        }
    }
}

#[test]
fn pre_compact_is_silent_when_off_in_a_subagent_or_given_bad_input() {
    for (tag, options, extra) in [
        ("off", json!({"enabled": false}), json!({})),
        ("opted-out", json!({"pre_compact": false}), json!({})),
        ("subagent", json!({}), json!({"agent_id": "a-1"})),
    ] {
        let host = Host::new(tag, options);
        assert_silent(&host.send("PreCompact", extra));
        assert_eq!(host.snapshot(), None, "{tag}");
    }
    let host = Host::new("bad-config", json!({}));
    fs::write(host.path("hooks-config.json"), "broken").unwrap();
    assert_silent(&host.compact("auto"));
    assert_eq!(host.send_raw(NOW, b"broken").stdout, b"{}\n");
    // Bad CLI args for handoff_snapshot must never exit 2 (Claude treats exit 2 as block).
    let bad_cli = Command::new(env!("CARGO_BIN_EXE_fw-hook-shim"))
        .args(["--module", "handoff_snapshot", "--unknown-flag"])
        .output()
        .unwrap();
    assert_ne!(bad_cli.status.code(), Some(2), "{bad_cli:?}");
    assert_eq!(bad_cli.status.code(), Some(1), "{bad_cli:?}");
}

#[test]
fn a_manual_handoff_is_kept_and_never_blocks() {
    let host = Host::new("manual", json!({"pre_compact_block_once": true}));
    host.transcript(&[reply(100_000)]);
    fs::write(host.path("handoff.md"), "# Mine\n").unwrap();
    let window = json!({"trigger": "auto", "context_window": {"context_window_size": 200_000}});
    assert_silent(&host.send("PreCompact", window));
    assert_eq!(host.snapshot().unwrap(), "# Mine\n");
    assert!(!host.path("state").exists(), "should not open state when no snapshot was written");
}

#[test]
fn a_proactive_compaction_is_blocked_at_most_once() {
    let host = Host::new(
        "block",
        json!({"pre_compact_block_once": true, "context_window_tokens": 200_000}),
    );
    host.transcript(&[reply(160_000)]);
    assert_silent(&host.compact("manual"));
    let out = host.compact("auto");
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("handoff.md"));
    assert!(host.snapshot().is_some());
    for _ in 0..2 {
        assert_silent(&host.compact("auto"));
    }
}

#[test]
fn compaction_is_never_blocked_without_proof_of_headroom() {
    let on = json!({"pre_compact_block_once": true, "context_window_tokens": 200_000});
    let on_1m = json!({"pre_compact_block_once": true, "context_window_tokens": 1_000_000});
    let error = json!({"type": "assistant", "sessionId": "s-1", "isApiErrorMessage": true,
        "message": {"model": "<synthetic>", "content": "Prompt is too long"}});
    let system_api_error = json!({"type": "system", "subtype": "api_error", "sessionId": "s-1",
        "error": {"status": 400, "message": "Prompt is too long"}});
    let top_error = json!({"type": "error", "sessionId": "s-1", "error": "invalid_request_error"});
    let result =
        json!({"type": "user", "sessionId": "s-1", "message": {"content": "x".repeat(60_000)}});
    let huge_padding =
        json!({"type": "user", "sessionId": "s-1", "message": {"content": "p".repeat(600_000)}});
    let mut missing_output = reply(100_000);
    missing_output["message"]["usage"]
        .as_object_mut()
        .unwrap()
        .remove("output_tokens");
    let codex = json!({"type": "event_msg", "payload": {"type": "token_count", "info":
        {"last_token_usage": {"input_tokens": 1_000, "cached_input_tokens": 0}}}});
    for (tag, options, rows) in [
        (
            "opt-in",
            json!({"context_window_tokens": 200_000}),
            vec![reply(100_000)],
        ),
        (
            "window",
            json!({"pre_compact_block_once": true}),
            vec![reply(100_000)],
        ),
        ("full", on.clone(), vec![reply(190_000)]),
        ("error", on.clone(), vec![reply(100_000), error]),
        ("sys-api-error", on.clone(), vec![reply(100_000), system_api_error.clone()]),
        ("top-error", on.clone(), vec![reply(100_000), top_error]),
        ("unsent", on.clone(), vec![reply(140_000), result.clone()]),
        // Parallel tool results interleaved between rows sharing the same message.id.
        (
            "interleaved",
            on.clone(),
            vec![
                reply_for("m-par", "model", 140_000),
                result,
                reply_for("m-par", "model", 140_000),
            ],
        ),
        // Tail buffer truncated before response start (no prior assistant or boundary in tail).
        ("truncated-start", on.clone(), vec![huge_padding, reply(100_000)]),
        ("missing-output", on.clone(), vec![missing_output]),
        // 1M fallback must cap 200K models (including plain 4.6) and refuse unknown models.
        (
            "1m-on-plain-opus-4-6",
            on_1m.clone(),
            vec![reply_for("m", "claude-opus-4-6", 190_000)],
        ),
        (
            "1m-on-plain-sonnet-4-6",
            on_1m.clone(),
            vec![reply_for("m", "claude-sonnet-4-6", 190_000)],
        ),
        (
            "1m-on-200k-model",
            on_1m.clone(),
            vec![reply_for("m", "claude-sonnet-4-5-20250929", 190_000)],
        ),
        (
            "1m-on-haiku",
            on_1m.clone(),
            vec![reply_for("m", "claude-haiku-4-5-20251001", 190_000)],
        ),
        ("1m-on-unknown-model", on_1m.clone(), vec![reply(100_000)]),
        ("codex", on.clone(), vec![codex]),
        ("empty", on.clone(), vec![]),
        (
            "state",
            json!({"pre_compact_block_once": true, "context_window_tokens": 200_000,
                         "state_root": ""}),
            vec![reply(100_000)],
        ),
    ] {
        let host = Host::new(&format!("proof-{tag}"), options);
        host.transcript(&rows);
        assert_silent(&host.compact("auto"));
        assert!(host.snapshot().is_some(), "{tag}");
    }

    // Unterminated mid-flush EOF line and unterminated valid api_error row fail closed.
    for (tag, raw) in [
        (
            "partial-eof",
            format!("{}\n{{\"type\":\"system\",\"subtype\":\"api_err", reply(100_000)),
        ),
        (
            "unterminated-api-error",
            format!("{}\n{system_api_error}", reply(100_000)),
        ),
    ] {
        let host = Host::new(&format!("proof-{tag}"), on.clone());
        host.transcript_raw(&raw);
        assert_silent(&host.compact("auto"));
        assert!(host.snapshot().is_some(), "{tag}");
    }

    // CLAUDE_CODE_DISABLE_1M_CONTEXT caps even native-1M models to 200K in fallback mode.
    let host_disabled = Host::new("proof-1m-disabled", on_1m.clone());
    host_disabled.transcript(&[reply_for("m", "claude-opus-5-6", 190_000)]);
    for on in ["1", " YeS ", "ON"] {
        assert_silent(&host_disabled.compact_with_env("auto", &[("CLAUDE_CODE_DISABLE_1M_CONTEXT", on)]));
        assert!(host_disabled.snapshot().is_some());
    }
    for off in ["0", " false ", " NO ", "oFf"] {
        let host = Host::new(&format!("proof-1m-{}", off.trim()), on_1m.clone());
        host.transcript(&[reply_for("m", "claude-opus-5-6", 190_000)]);
        let reply = host.compact_with_env("auto", &[("CLAUDE_CODE_DISABLE_1M_CONTEXT", off)]);
        assert_eq!(reply.status.code(), Some(2), "{off}");
    }

    // Native-1M model with 1M fallback setting still blocks once when well within headroom.
    let host_1m = Host::new("proof-1m-known-ok", on_1m);
    host_1m.transcript(&[reply_for("m", "claude-opus-5-6", 500_000)]);
    assert_eq!(host_1m.compact("auto").status.code(), Some(2));
}

#[test]
fn soft_stop_nudges_at_eighty_percent_and_respects_the_cooldown() {
    let host = Host::new("nudge", json!({"soft_stop_nudge": true}));
    let nudge = |now: &str, tokens: u64| {
        host.transcript(&[reply(tokens)]);
        context(
            &host.send_at(now, "PostToolUse", json!({"tool_name": "Bash"})),
            "PostToolUse",
        )
    };
    assert_eq!(nudge(NOW, LIMIT * 80 / 100 - 1), None);
    assert_eq!(host.snapshot(), None);
    assert!(!host.path("state").exists(), "below threshold should skip creating state/lock");

    let text = nudge(NOW, LIMIT * 80 / 100).expect("nudge");
    assert!(text.contains("80%") && text.contains("Finish the current step"));
    assert!(text.contains("handoff.md") && text.len() < 600, "{text}");
    let snapshot = host.snapshot().unwrap();
    assert!(snapshot.contains("near the clear threshold") && snapshot.len() <= MAX_SNAPSHOT_BYTES);

    assert_eq!(nudge("2026-12-22T12:09:59Z", LIMIT), None);
    assert!(nudge("2026-12-22T12:10:00Z", LIMIT).is_some());
    // Falling below the threshold ends the episode.
    assert_eq!(nudge("2026-12-22T12:10:01Z", 20_000), None);
    assert!(nudge("2026-12-22T12:10:02Z", LIMIT).is_some());
}

#[test]
fn soft_stop_ignores_unusable_measurements_and_accepts_host_counts() {
    let host = Host::new("nudge-source", json!({"soft_stop_nudge": true}));
    let ask = |extra| context(&host.send("PostToolUse", extra), "PostToolUse");
    let sidechain = |mut row: Value| {
        row["isSidechain"] = json!(true);
        row
    };
    let boundary = json!({"type": "system", "subtype": "compact_boundary", "sessionId": "s-1"});
    for rows in [
        vec![],
        vec![sidechain(reply(LIMIT))],
        vec![reply(LIMIT), boundary],
    ] {
        host.transcript(&rows);
        assert_eq!(ask(json!({})), None);
    }
    assert_eq!(
        ask(json!({"context_tokens": LIMIT, "agent_id": "a-1"})),
        None
    );
    assert!(ask(json!({"context_tokens": LIMIT})).is_some());

    let codex = Host::new("nudge-codex", json!({"soft_stop_nudge": true}));
    codex.transcript(&[
        json!({"type": "event_msg", "payload": {"type": "token_count", "info":
        {"last_token_usage": {"input_tokens": LIMIT, "cached_input_tokens": 0}}}}),
    ]);
    assert!(context(&codex.send("PostToolUse", json!({})), "PostToolUse").is_some());

    // Without somewhere to keep the cooldown, stay quiet rather than nudge on every call.
    let stateless = Host::new(
        "nudge-stateless",
        json!({"soft_stop_nudge": true, "state_root": ""}),
    );
    let out = stateless.send("PostToolUse", json!({"context_tokens": LIMIT}));
    assert_eq!(context(&out, "PostToolUse"), None);
}

#[test]
fn parallel_tool_calls_share_one_nudge() {
    let host = Host::new("nudge-parallel", json!({"soft_stop_nudge": true}));
    let count = std::thread::scope(|scope| {
        // Array map starts every call before the first join.
        let calls = [(); 6]
            .map(|()| scope.spawn(|| host.send("PostToolUse", json!({"context_tokens": LIMIT}))));
        calls
            .into_iter()
            .filter_map(|call| context(&call.join().unwrap(), "PostToolUse"))
            .count()
    });
    assert_eq!(count, 1);
}

#[test]
fn compact_restore_emits_only_changes_within_the_budget() {
    let host = Host::new(
        "delta",
        json!({"delta_restore": true, "dispatch_ledger_max_items": 20}),
    );
    let start = |source| {
        context(
            &host.send("SessionStart", json!({"source": source})),
            "SessionStart",
        )
    };
    assert_eq!(start("compact"), None, "no snapshot yet");
    assert_silent(&host.compact("auto"));
    assert_eq!(start("compact"), None, "nothing changed");

    host.git_head('2');
    host.dispatches(&[("pr-2", "blocked")]);
    assert_eq!(start("startup"), None);
    let text = start("compact").expect("delta");
    assert!(text.contains("222222222222") && text.contains("No longer active: pr-1"));
    assert!(
        !text.contains("pr-2") && !text.contains("Session"),
        "{text}"
    );
    // Duplicate/stale SessionStart(source=compact) for the same snapshot must not re-inject.
    assert_eq!(host.state()["delta_restored_sha256"], host.state()["snapshot_sha256"]);
    assert_eq!(start("compact"), None, "duplicate restore is skipped");

    // A new compaction cycle resets the restored digest and enforces the budget cap.
    assert_silent(&host.compact("auto"));
    let ids: Vec<String> = (10..30).map(|n| format!("pr-{n}")).collect();
    let rows: Vec<_> = ids.iter().map(|id| (id.as_str(), "in_flight")).collect();
    host.dispatches(&rows);
    let large = start("compact").expect("large delta");
    assert!(large.contains(&format!("Snapshot: {}", host.path("handoff.md").display())), "{large}");
    assert!(
        large.contains("pr-10") && large.len() <= MAX_DELTA_BYTES,
        "{large}"
    );

    // Deleting a configured ledger reports unavailable rather than finished work.
    host.dispatches(&[("pr-1", "in_flight")]);
    assert_silent(&host.compact("auto"));
    fs::remove_file(host.path("ledger.json")).unwrap();
    let missing = start("compact").expect("missing ledger delta");
    assert!(
        missing.contains("In-flight dispatches: unavailable")
            && !missing.contains("No longer active:"),
        "{missing}"
    );
}

#[test]
fn compact_restore_ignores_a_snapshot_it_did_not_record() {
    let host = Host::new("delta-foreign", json!({"delta_restore": true}));
    let start = || {
        context(
            &host.send("SessionStart", json!({"source": "compact"})),
            "SessionStart",
        )
    };
    assert_silent(&host.compact("auto"));
    host.send(
        "PreCompact",
        json!({"trigger": "auto", "session_id": "s-2"}),
    );
    host.git_head('2');
    assert_eq!(start(), None, "another session replaced the file");
    assert_silent(&host.compact("auto"));
    fs::write(host.path("handoff.md"), "# Mine\n").unwrap();
    host.git_head('3');
    assert_eq!(start(), None, "a manual handoff replaced the file");
}

#[test]
fn stop_keeps_its_reply_and_new_context_features_are_opt_in() {
    let host = Host::new("stop", json!({}));
    let out = host.send("Stop", json!({"stop_hook_active": false}));
    assert_eq!(out.stdout, b"{}\n");
    assert!(host.snapshot().unwrap().contains("at an idle Stop"));
    let out = host.send("PostToolUse", json!({"context_tokens": LIMIT}));
    assert_eq!(context(&out, "PostToolUse"), None);
    host.git_head('2');
    let out = host.send("SessionStart", json!({"source": "compact"}));
    assert_eq!(context(&out, "SessionStart"), None);
}

#[test]
fn antigravity_invocation_and_idle_stop_reach_the_snapshot_handler() {
    let host = Host::new("agy", json!({"manual_handoff":"replace_stale"}));
    let send = |name, id, idle| {
        let event = json!({"hookEventName": name, "conversationId": id, "cwd": host.0,
            "rootConversationId":"agy-1", "fullyIdle":idle, "continuationActive":false});
        let out = host.send_raw(NOW, event.to_string().as_bytes());
        assert!(out.status.success());
    };
    for name in ["SessionStart", "PreInvocation", "Stop"] {
        send(name, "child", true);
    }
    assert!(!host.path("state").exists());
    assert!(host.snapshot().is_none());
    send("PreInvocation", "agy-1", false);
    assert!(fs::read_dir(host.path("state")).unwrap().any(|file| {
        let data = fs::read(file.unwrap().path()).unwrap();
        serde_json::from_slice::<Value>(&data).is_ok_and(|state| state["turn_started_at"].is_number())
    }));
    send("Stop", "agy-1", false);
    assert!(host.snapshot().is_none());
    send("Stop", "agy-1", true);
    let snapshot = host.snapshot().unwrap();
    assert!(snapshot.contains("at an idle Stop"));
    assert!(snapshot.contains("agy-1") && snapshot.contains("antigravity"));
    send("Stop", "child", true);
    assert_eq!(host.snapshot().unwrap(), snapshot);
}

#[test]
fn antigravity_tool_loop_keeps_manual_handoff_until_the_next_prompt() {
    use std::time::{Duration, UNIX_EPOCH};

    let host = Host::new("agy-repeat", json!({"manual_handoff":"replace_stale"}));
    let mut event = crate::antigravity_prompt();
    event["cwd"] = json!(host.0);
    let send = |now, input: &Value| {
        let out = host.send_raw(now, input.to_string().as_bytes());
        assert!(out.status.success(), "{out:?}");
    };
    send(NOW, &event);
    let manual = "Manual handoff written during a tool call\n";
    let path = host.path("handoff.md");
    fs::write(&path, manual).unwrap();
    let start = chrono::DateTime::parse_from_rfc3339(NOW).unwrap().timestamp() as u64;
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(start + 1))
        .unwrap();

    let stamp = host.state_file("snapshot-");
    let initial = fs::read(&stamp).unwrap();
    let mut missing = event.clone();
    missing.as_object_mut().unwrap().shift_remove("lastUserInput");
    missing["invocationNum"] = json!(4);
    send("2026-12-22T12:00:05Z", &missing);
    for value in [Value::Null, json!("  "), json!(false)] {
        missing["lastUserInput"] = value;
        send("2026-12-22T12:00:06Z", &missing);
    }
    assert_eq!(fs::read(&stamp).unwrap(), initial);
    event["invocationNum"] = json!(5);
    send("2026-12-22T12:00:10Z", &event);
    let mut stop = event.clone();
    stop["hookEventName"] = json!("Stop");
    stop["continuationActive"] = json!(false);
    send("2026-12-22T12:00:11Z", &stop);
    assert_eq!(host.snapshot().as_deref(), Some(manual));

    event["lastUserInput"] = json!("Start the next task");
    event["invocationNum"] = json!(6);
    send("2026-12-22T12:00:20Z", &event);
    stop["lastUserInput"] = event["lastUserInput"].clone();
    send("2026-12-22T12:00:21Z", &stop);
    assert!(host.snapshot().unwrap().contains("at an idle Stop"));
}

#[test]
fn antigravity_repeated_invocations_without_text_keep_the_first_turn_start() {
    let host = Host::new("agy-no-text", json!({"manual_handoff":"replace_stale"}));
    let mut event = json!({"hookEventName":"PreInvocation","conversationId":"no-text",
        "cwd":host.0,"invocationNum":1});
    let send = |now, input: &Value| {
        let out = host.send_raw(now, input.to_string().as_bytes());
        assert!(out.status.success(), "{out:?}");
    };
    send(NOW, &event);
    let stamp = host.state_file("snapshot-");
    let initial: Value = serde_json::from_slice(&fs::read(&stamp).unwrap()).unwrap();
    assert!(initial["turn_started_at"].is_number());
    event["invocationNum"] = json!(2);
    send("2026-12-22T12:00:10Z", &event);
    let next: Value = serde_json::from_slice(&fs::read(&stamp).unwrap()).unwrap();
    assert_eq!(next, initial);
}

#[test]
fn only_malformed_turn_stamps_can_be_rebuilt() {
    let host = Host::new("stamp-repair", json!({
        "manual_handoff":"replace_stale", "pre_compact_block_once":true,
        "context_window_tokens":200_000
    }));
    host.transcript(&[reply(160_000)]);
    host.send("UserPromptSubmit", json!({"prompt":"first"}));
    let stamp = host.state_file("snapshot-");
    assert_eq!(host.compact("auto").status.code(), Some(2));
    let lifecycle = host.state_file("lifecycle-");
    for bad in ["{", "[]"] {
        fs::write(&stamp, bad).unwrap();
        fs::write(&lifecycle, bad).unwrap();
        host.send_at("2026-12-22T12:00:10Z", "UserPromptSubmit", json!({}));
        let state: Value = serde_json::from_slice(&fs::read(&stamp).unwrap()).unwrap();
        assert!(state["turn_started_at"].is_number());
        assert_silent(&host.compact("auto"));
        assert_eq!(fs::read_to_string(&lifecycle).unwrap(), bad);
    }
}
