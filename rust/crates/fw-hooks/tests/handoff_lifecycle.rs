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
const MAX_DELTA_BYTES: usize = 2_500;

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
        fs::write(self.path("session.jsonl"), body).unwrap();
    }

    fn send_at(&self, now: &str, name: &str, extra: Value) -> Output {
        let mut event = json!({
            "hook_event_name": name,
            "session_id": "s-1",
            "cwd": self.0,
            "transcript_path": self.path("session.jsonl"),
        });
        for (key, value) in extra.as_object().unwrap() {
            event[key] = value.clone();
        }
        self.send_raw(now, event.to_string().as_bytes())
    }

    fn send_raw(&self, now: &str, stdin: &[u8]) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fw-hook-shim"))
            .args(["--module", "handoff_snapshot", "--skill-dir"])
            .arg(&self.0)
            .env("FLEET_WATCH_TEST_NOW", now)
            .env_remove("T3CODE_THREAD_ID")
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

    fn snapshot(&self) -> Option<String> {
        fs::read_to_string(self.path("handoff.md")).ok()
    }

    fn state(&self) -> Value {
        let file = fs::read_dir(self.path("state"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                name.starts_with("lifecycle-") && name.ends_with(".json")
            })
            .unwrap();
        serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn reply(tokens: u64) -> Value {
    json!({"type": "assistant", "sessionId": "s-1", "message": {
        "id": "m", "model": "model", "role": "assistant", "content": "working",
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
}

#[test]
fn a_manual_handoff_is_kept_and_never_blocks() {
    let host = Host::new("manual", json!({"pre_compact_block_once": true}));
    host.transcript(&[reply(100_000)]);
    fs::write(host.path("handoff.md"), "# Mine\n").unwrap();
    let window = json!({"trigger": "auto", "context_window": {"context_window_size": 200_000}});
    assert_silent(&host.send("PreCompact", window));
    assert_eq!(host.snapshot().unwrap(), "# Mine\n");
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
    let error = json!({"type": "assistant", "sessionId": "s-1", "isApiErrorMessage": true,
        "message": {"model": "<synthetic>", "content": "Prompt is too long"}});
    let result =
        json!({"type": "user", "sessionId": "s-1", "message": {"content": "x".repeat(60_000)}});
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
        ("unsent", on.clone(), vec![reply(140_000), result]),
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
        let calls: Vec<_> = (0..6)
            .map(|_| scope.spawn(|| host.send("PostToolUse", json!({"context_tokens": LIMIT}))))
            .collect();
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

    let ids: Vec<String> = (10..30).map(|n| format!("pr-{n}")).collect();
    let rows: Vec<_> = ids.iter().map(|id| (id.as_str(), "in_flight")).collect();
    host.dispatches(&rows);
    let large = start("compact").expect("large delta");
    assert!(large.len() > MAX_DELTA_BYTES / 2 && large.len() <= MAX_DELTA_BYTES);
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
