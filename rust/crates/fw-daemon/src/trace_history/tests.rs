use std::{fs, path::Path};

use fw_contract::trace_history::TraceRetentionPolicy;

use super::{Timing, TraceHistory, TraceRecord, store};
use crate::{
    delegate_events::DelegateEventSink,
    runner::{CompletionEvent, CompletionSink},
    sse::EventBus,
    storage::tests::TempDir,
    threads::{DelegateState, NewThread, ThreadStore},
    web_host_routes::{PromptTraceEvent, PromptTraceStore},
};

fn history(dir: &TempDir) -> TraceHistory {
    TraceHistory::new(dir.path(), TraceRetentionPolicy::default())
}

fn result<'a>(run_id: &'a str, call_id: &'a str, output: &'a str) -> TraceRecord<'a> {
    TraceRecord {
        thread_id: Some("thread-1"),
        run_id,
        call_id,
        tool_name: Some("Bash"),
        state: "completed",
        output: Some(output),
        finished: true,
        timing: Timing::Turn(None),
    }
}

fn open_call<'a>(run_id: &'a str, call_id: &'a str, elapsed: u64) -> TraceRecord<'a> {
    TraceRecord {
        state: "running",
        output: None,
        finished: false,
        timing: Timing::Turn(Some(elapsed)),
        ..result(run_id, call_id, "")
    }
}

/// Everything SQLite has put on disk, read while the connection is still open.
fn disk_bytes(dir: &Path) -> (Vec<u8>, Vec<u8>) {
    let db = dir.join(store::FILE_NAME);
    let mut wal = db.clone().into_os_string();
    wal.push("-wal");
    (fs::read(db).unwrap(), fs::read(wal).unwrap_or_default())
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

#[test]
fn rows_and_output_survive_reopen() {
    let dir = TempDir::new("trace-reopen");
    let first = history(&dir);
    first.record(&open_call("run-1", "call-1", 100));
    first.record(&TraceRecord {
        timing: Timing::Turn(Some(350)),
        ..result("run-1", "call-1", "the output")
    });
    drop(first);

    let reopened = history(&dir);
    let rows = reopened.list(Some("thread-1"), None, 10).unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        (
            row.run_id.as_str(),
            row.tool_name.as_str(),
            row.state.as_str()
        ),
        ("run-1", "Bash", "completed")
    );
    assert_eq!(row.duration_ms, Some(250));
    assert_eq!(row.output_bytes, Some(10));
    assert!(row.started_at.is_some() && row.finished_at.is_some());
    assert_eq!(
        row.host,
        crate::host_label::local().unwrap_or(super::UNKNOWN)
    );
    let page = reopened.detail(row.id, 0, 1024).unwrap().unwrap();
    assert_eq!(page.output_chunk, "the output");
    assert!(!page.has_more);
}

#[test]
fn missing_values_stay_unknown_or_null() {
    let dir = TempDir::new("trace-unknown");
    let history = history(&dir);
    history.record(&TraceRecord {
        thread_id: None,
        tool_name: None,
        output: None,
        ..result("run-1", "call-1", "")
    });
    let row = history.list(None, None, 10).unwrap().remove(0);
    assert_eq!(
        (row.thread_id.as_str(), row.tool_name.as_str()),
        ("unknown", "unknown")
    );
    assert_eq!(
        (row.duration_ms, row.output_bytes, row.started_at),
        (None, None, None)
    );
}

#[test]
fn reads_and_deletes_do_not_create_the_database() {
    let dir = TempDir::new("trace-lazy");
    let history = history(&dir);
    assert!(history.list(None, None, 10).unwrap().is_empty());
    assert!(history.detail(1, 0, 10).unwrap().is_none());
    assert_eq!(history.enforce_retention().unwrap(), 0);
    assert_eq!(history.delete_all().unwrap(), 0);
    assert!(!dir.path().join(store::FILE_NAME).exists());
}

#[test]
fn disabled_policy_records_nothing() {
    let dir = TempDir::new("trace-disabled");
    let history = TraceHistory::new(
        dir.path(),
        TraceRetentionPolicy {
            enabled: false,
            ..TraceRetentionPolicy::default()
        },
    );
    history.record(&result("run-1", "call-1", "out"));
    assert!(!dir.path().join(store::FILE_NAME).exists());
}

#[test]
fn list_carries_no_output_even_for_ten_megabytes() {
    let dir = TempDir::new("trace-large");
    let history = history(&dir);
    let output = "OUTPUT-MARKER line of tool output\n".repeat(320_000);
    assert!(output.len() > 10 * 1024 * 1024);
    history.record(&result("run-1", "call-1", &output));
    let rows = history.list(None, None, 10).unwrap();
    assert_eq!(rows[0].output_bytes, Some(output.len() as u64));
    let payload = serde_json::to_string(&rows).unwrap();
    assert!(
        payload.len() < 1024,
        "list payload was {} bytes",
        payload.len()
    );
    assert!(!payload.contains("OUTPUT-MARKER"));
    assert!(!payload.contains("output_chunk"));
    // One detail page stays bounded however much is asked for.
    let page = history.detail(rows[0].id, 0, u64::MAX).unwrap().unwrap();
    assert_eq!(page.output_chunk.len(), 1024 * 1024);
    assert!(page.has_more);
}

#[test]
fn planted_credentials_never_reach_disk_or_pages() {
    let dir = TempDir::new("trace-secrets");
    let history = history(&dir);
    let token = concat!("ghp_", "0123456789abcdef0123456789abcdef0123");
    let password = concat!("planted-", "password-value-4471");
    let key_body = concat!("MIIEpAIBAAKCAQEA", "plantedkeybody0123");
    let password_line = format!("{}{password}", concat!("pass", "word: "));
    let begin = concat!("-----BEGIN ", "RSA PRIVATE KEY-----");
    let end = concat!("-----END ", "RSA PRIVATE KEY-----");
    let output = format!(
        "safe first line\ntoken is {token}\n{password_line}\n{begin}\n{key_body}\n{end}\nsafe last line\n"
    );
    history.record(&TraceRecord {
        tool_name: Some(token),
        ..result("run-1", "call-1", &output)
    });

    let (db, wal) = disk_bytes(dir.path());
    assert!(!wal.is_empty() || contains(&db, "safe first line"));
    for secret in [token, password, key_body] {
        assert!(
            !contains(&db, secret),
            "database holds a planted credential"
        );
        assert!(!contains(&wal, secret), "log holds a planted credential");
    }
    let row = history.list(None, None, 10).unwrap().remove(0);
    let page = history.detail(row.id, 0, 4096).unwrap().unwrap();
    let returned = serde_json::to_string(&page).unwrap();
    for secret in [token, password, key_body] {
        assert!(!returned.contains(secret));
    }
    assert!(page.output_chunk.contains("safe first line"));
    assert!(page.output_chunk.contains("safe last line"));
}

#[test]
fn size_limit_holds_under_sustained_writes() {
    let dir = TempDir::new("trace-size");
    let policy = TraceRetentionPolicy {
        max_bytes: 64 * 1024,
        ..TraceRetentionPolicy::default()
    };
    let history = TraceHistory::new(dir.path(), policy);
    let output = "x".repeat(4000);
    for index in 0..200 {
        history.record(&result("run-1", &format!("call-{index}"), &output));
        let rows = history.list(None, None, 200).unwrap();
        let stored: u64 = rows
            .iter()
            .map(|row| row.output_bytes.unwrap() + store::ROW_OVERHEAD)
            .sum();
        assert!(
            stored <= policy.max_bytes,
            "{stored} bytes after write {index}"
        );
    }
    let rows = history.list(None, None, 200).unwrap();
    assert!(rows.len() > 1 && rows.len() < 200);
    // The newest row is kept and the oldest went first.
    assert!(rows.windows(2).all(|pair| pair[0].id == pair[1].id + 1));
    assert_eq!(rows[0].id, 200);

    // One output larger than the whole limit is cut to fit.
    history.record(&result("run-2", "big", &"y".repeat(1024 * 1024)));
    let row = history.list(None, None, 1).unwrap().remove(0);
    assert_eq!(row.run_id, "run-2");
    assert!(row.output_bytes.unwrap() < policy.max_bytes);
}

#[test]
fn age_limit_and_deletes_remove_rows() {
    let dir = TempDir::new("trace-age");
    let history = history(&dir);
    history.record(&result("run-1", "call-1", "one"));
    history.record(&TraceRecord {
        thread_id: Some("thread-2"),
        ..result("run-2", "call-1", "two")
    });
    history.record(&result("run-3", "call-1", "three"));
    assert_eq!(history.delete_thread("thread-2").unwrap(), 1);
    assert_eq!(history.list(None, None, 10).unwrap().len(), 2);

    history.set_policy(TraceRetentionPolicy {
        retention_days: 0,
        ..TraceRetentionPolicy::default()
    });
    std::thread::sleep(std::time::Duration::from_millis(5));
    assert_eq!(history.enforce_retention().unwrap(), 2);

    history.set_policy(TraceRetentionPolicy::default());
    history.record(&result("run-4", "call-1", "four"));
    assert_eq!(history.delete_all().unwrap(), 1);
    assert!(history.list(None, None, 10).unwrap().is_empty());
}

#[test]
fn output_pages_are_exact_slices() {
    let dir = TempDir::new("trace-pages");
    let history = history(&dir);
    let output = "abcdefghij";
    history.record(&result("run-1", "call-1", output));
    let id = history.list(None, None, 1).unwrap()[0].id;
    for (offset, chunk, has_more) in [
        (0, "abcd", true),
        (4, "efgh", true),
        (8, "ij", false),
        (10, "", false),
    ] {
        let page = history.detail(id, offset, 4).unwrap().unwrap();
        assert_eq!(
            (page.offset, page.output_chunk.as_str(), page.has_more),
            (offset, chunk, has_more)
        );
        assert_eq!(page.total_bytes, Some(10));
    }

    let text = "a€b😀c".repeat(20);
    history.record(&result("run-2", "call-1", &text));
    let id = history.list(None, None, 1).unwrap()[0].id;
    for limit in [1, 3, 5, 7, 64] {
        let (mut offset, mut joined) = (0, String::new());
        loop {
            let page = history.detail(id, offset, limit).unwrap().unwrap();
            assert!(!page.output_chunk.is_empty());
            offset = page.offset + page.output_chunk.len() as u64;
            joined.push_str(&page.output_chunk);
            if !page.has_more {
                break;
            }
        }
        assert_eq!(joined, text, "limit {limit}");
    }
}

#[test]
fn list_pages_run_newest_first() {
    let dir = TempDir::new("trace-list");
    let history = history(&dir);
    for index in 0..5 {
        history.record(&result("run-1", &format!("call-{index}"), "out"));
    }
    let first = history.list(None, None, 2).unwrap();
    let second = history.list(None, Some(first[1].id), 2).unwrap();
    assert_eq!(
        first
            .iter()
            .chain(&second)
            .map(|row| row.id)
            .collect::<Vec<_>>(),
        [5, 4, 3, 2]
    );
}

#[test]
fn live_tool_calls_are_persisted() {
    let dir = TempDir::new("trace-live");
    let live = PromptTraceStore::new();
    live.attach_history(dir.path());
    live.bind_thread("prompt-1", Some("thread-9"));
    let event = |kind, status, detail, elapsed_ms| {
        let mut event = PromptTraceEvent::new(kind, "Bash", detail, status, elapsed_ms);
        event.tool_call_id = Some("call-1".into());
        event.tool_name = Some("Bash".into());
        event
    };
    live.push_event("prompt-1", event("tool_call", "running", "the input", 10));
    live.push_event("prompt-1", event("tool_result", "ok", "the result", 40));

    let history = live.history().unwrap();
    let rows = history.list(Some("thread-9"), None, 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].state.as_str(), rows[0].duration_ms),
        ("ok", Some(30))
    );
    let page = history.detail(rows[0].id, 0, 100).unwrap().unwrap();
    assert_eq!(page.output_chunk, "the result");
}

#[test]
fn delegate_completions_are_persisted() {
    let dir = TempDir::new("trace-delegate");
    DelegateEventSink::new(EventBus::default(), dir.path()).emit_with_reply(
        CompletionEvent {
            run_id: "run-7".into(),
            parent_thread_id: "thread-7".into(),
            provider: "codex".into(),
            model: "m".into(),
            state: DelegateState::Completed,
            summary: Some("short".into()),
            emitted_at: "2026-12-25T00:00:00Z".into(),
            survivors: None,
        },
        Some("the full reply"),
    );
    let history = TraceHistory::shared(dir.path());
    let row = history.list(Some("thread-7"), None, 10).unwrap().remove(0);
    assert_eq!(
        (
            row.run_id.as_str(),
            row.tool_name.as_str(),
            row.state.as_str()
        ),
        ("run-7", "subagent", "completed")
    );
    assert_eq!(
        history
            .detail(row.id, 0, 100)
            .unwrap()
            .unwrap()
            .output_chunk,
        "the full reply"
    );
}

#[test]
fn deleting_a_thread_removes_its_history() {
    let dir = TempDir::new("trace-thread-delete");
    let store = ThreadStore::open(dir.path()).unwrap();
    let thread = store
        .create_thread(
            NewThread {
                id: Some("thr_traced".into()),
                title: "Traced".into(),
                provider: "codex".into(),
                model: "m".into(),
                project_id: None,
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let history = TraceHistory::shared(dir.path());
    for (thread_id, call) in [(thread.id.as_str(), "mine"), ("thread-other", "theirs")] {
        history.record(&TraceRecord {
            thread_id: Some(thread_id),
            ..result("run-1", call, "output")
        });
    }
    store.delete_thread(&thread.id).unwrap();
    assert!(history.list(Some(&thread.id), None, 10).unwrap().is_empty());
    assert_eq!(history.list(None, None, 10).unwrap().len(), 1);
}

#[test]
fn newest_bindings_survive_past_the_limit_and_terminal_events_release_them() {
    let store = PromptTraceStore::default();
    for index in 0..256 {
        store.bind_thread(&format!("sched-{index}"), Some("thread-old"));
    }
    // These sort before every `sched-` id, so lexical eviction would drop them.
    store.bind_thread("p_first", Some("thread-a"));
    store.bind_thread("p_second", Some("thread-b"));
    assert_eq!(store.bound_thread("p_first").as_deref(), Some("thread-a"));
    assert_eq!(store.bound_thread("sched-0"), None);
    assert_eq!(store.bound_thread("sched-1"), None);
    assert!(store.bound_thread("sched-2").is_some());

    store.push_event(
        "p_first",
        PromptTraceEvent::new("done", "Done", "", "ok", 1),
    );
    assert_eq!(store.bound_thread("p_first"), None);
    store.push_event(
        "p_second",
        PromptTraceEvent::new("error", "Failed", "", "error", 1),
    );
    assert_eq!(store.bound_thread("p_second"), None);
}

#[test]
fn a_late_starting_record_does_not_reopen_a_finished_subagent() {
    let dir = TempDir::new("trace-late-start");
    let history = history(&dir);
    let subagent = |state, finished| TraceRecord {
        call_id: "subagent",
        state,
        finished,
        output: None,
        timing: Timing::Wall,
        ..result("run-1", "subagent", "")
    };
    history.record(&subagent("completed", true));
    history.record(&subagent("starting", false));
    history.record(&subagent("working", false));
    let rows = history.list(None, None, 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, "completed");
}

#[test]
fn a_new_row_larger_than_a_small_limit_is_cut_and_kept() {
    let dir = TempDir::new("trace-self-evict");
    let policy = TraceRetentionPolicy {
        max_bytes: 2048,
        ..TraceRetentionPolicy::default()
    };
    let history = TraceHistory::new(dir.path(), policy);
    // Long fields push the fixed part of the row well past the flat allowance.
    let long = "f".repeat(256);
    history.record(&TraceRecord {
        thread_id: Some(&long),
        tool_name: Some(&long),
        ..result(&long, "call", &"o".repeat(10_000))
    });
    let row = history.list(None, None, 10).unwrap().remove(0);
    assert!(row.output_bytes.unwrap() > 0);
}

#[test]
fn an_offset_past_the_end_returns_an_empty_last_page() {
    let dir = TempDir::new("trace-offset");
    let history = history(&dir);
    history.record(&result("run-1", "call", "h\u{e9}llo"));
    let id = history.list(None, None, 1).unwrap()[0].id;
    for offset in [6, 7, 1 << 40, u64::MAX] {
        let page = history.detail(id, offset, 10).unwrap().unwrap();
        assert_eq!(
            (page.output_chunk.as_str(), page.offset, page.has_more),
            ("", 6, false),
            "offset {offset}"
        );
    }
}

#[test]
fn late_writes_for_deleted_thread_are_dropped_until_recreated() {
    let dir = TempDir::new("trace-late-after-delete");
    let store = ThreadStore::open(dir.path()).unwrap();
    let thread = store
        .create_thread(
            NewThread {
                id: Some("thr_deleted".into()),
                title: "Deleted".into(),
                provider: "codex".into(),
                model: "m".into(),
                project_id: None,
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let live = PromptTraceStore::new();
    live.attach_history(dir.path());
    live.bind_thread("prompt-1", Some(&thread.id));
    let event = |kind, status, detail, elapsed_ms| {
        let mut event = PromptTraceEvent::new(kind, "Bash", detail, status, elapsed_ms);
        event.tool_call_id = Some("call-1".into());
        event.tool_name = Some("Bash".into());
        event
    };
    live.push_event("prompt-1", event("tool_call", "running", "input", 10));
    store.delete_thread(&thread.id).unwrap();
    // Late tool_result arrives after the thread was deleted.
    live.push_event("prompt-1", event("tool_result", "ok", "late result", 40));

    let history = TraceHistory::shared(dir.path());
    assert!(history.list(Some(&thread.id), None, 10).unwrap().is_empty());

    // Unrelated threads keep recording normally.
    history.record(&result("run-other", "call-2", "kept"));
    assert_eq!(history.list(Some("thread-1"), None, 10).unwrap().len(), 1);

    // Explicitly recreating the same thread ID clears the deleted marker.
    store
        .create_thread(
            NewThread {
                id: Some(thread.id.clone()),
                title: "Recreated".into(),
                provider: "codex".into(),
                model: "m".into(),
                project_id: None,
            },
            chrono::Utc::now(),
        )
        .unwrap();
    history.record(&TraceRecord {
        thread_id: Some(&thread.id),
        ..result("run-new", "call-3", "fresh")
    });
    assert_eq!(history.list(Some(&thread.id), None, 10).unwrap().len(), 1);
}

#[test]
fn maintain_store_enforces_retention_even_when_recording_disabled() {
    use crate::db_maintenance::StoreOutcome;

    let empty = TempDir::new("trace-maintain-empty");
    assert_eq!(
        super::maintain_store(empty.path()),
        StoreOutcome::SkippedMissing
    );
    assert!(!empty.path().join(store::FILE_NAME).exists());

    let dir = TempDir::new("trace-maintain-disabled");
    let history = TraceHistory::shared(dir.path());
    history.record(&result("run-1", "call-1", "stale output"));
    assert_eq!(
        history
            .update_policy(TraceRetentionPolicy {
                enabled: false,
                retention_days: 7,
                ..TraceRetentionPolicy::default()
            })
            .unwrap(),
        0
    );
    assert!(!history.policy().enabled);

    let db = rusqlite::Connection::open(dir.path().join(store::FILE_NAME)).unwrap();
    db.execute("UPDATE entries SET updated_at = 0", []).unwrap();
    drop(db);

    assert_eq!(history.list(None, None, 10).unwrap().len(), 1);
    assert!(matches!(
        super::maintain_store(dir.path()),
        StoreOutcome::Maintained(_)
    ));
    assert!(history.list(None, None, 10).unwrap().is_empty());
}

#[test]
fn list_normalizes_thread_id_filter_like_record_and_delete() {
    let dir = TempDir::new("trace-list-norm");
    let history = history(&dir);
    let long_id = format!("{}-tail", "t".repeat(300));
    history.record(&TraceRecord {
        thread_id: Some(&long_id),
        ..result("run-1", "call-1", "output")
    });

    let rows = history.list(Some(&long_id), None, 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].thread_id.len(), 256);
    assert_eq!(history.delete_thread(&long_id).unwrap(), 1);
    assert!(history.list(Some(&long_id), None, 10).unwrap().is_empty());
}

#[test]
fn purge_thread_clears_rows_without_blocking_future_records() {
    let dir = TempDir::new("trace-purge-live");
    let history = history(&dir);
    history.record(&result("run-1", "call-1", "before purge"));
    assert_eq!(history.list(Some("thread-1"), None, 10).unwrap().len(), 1);

    assert_eq!(history.purge_thread("thread-1").unwrap(), 1);
    assert!(history.list(Some("thread-1"), None, 10).unwrap().is_empty());

    history.record(&result("run-2", "call-2", "after purge"));
    let rows = history.list(Some("thread-1"), None, 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].run_id, "run-2");
}

#[test]
fn only_explicit_false_overrides_the_saved_history_policy() {
    let dir = TempDir::new("trace-history-env");
    let history = history(&dir);
    for enabled in [true, false] {
        history.set_policy(TraceRetentionPolicy {
            enabled,
            ..Default::default()
        });
        for off in [" 0 ", "False", " NO ", "off"] {
            assert!(!history.policy_with_env(Some(off)).enabled, "{off}");
        }
        for other in [None, Some(""), Some("unknown"), Some(" TrUE "), Some("ON")] {
            assert_eq!(history.policy_with_env(other).enabled, enabled, "{other:?}");
        }
    }
}

#[test]
fn home_directories_are_scrubbed_from_tool_results_and_delegate_replies() {
    let dir = TempDir::new("trace-home-scrub");
    let live = PromptTraceStore::new();
    live.attach_history(dir.path());
    live.bind_thread("prompt-home", Some("thread-home"));

    let payload = [
        concat!("win C:\\Users\\", "SyntheticWinUser\\project\\src\\lib.rs"),
        concat!("mac /Users/", "SyntheticMacUser/Documents/notes.md"),
        concat!("linux /home/", "SyntheticLinuxUser/.config/app.toml"),
        "safe relative/notes.md utf8 caf\u{00e9}",
    ]
    .join("\n");

    let mut call = PromptTraceEvent::new("tool_call", "Bash", concat!("input C:\\Users\\", "InputOnlyUser\\a"), "running", 5);
    call.tool_call_id = Some("call-home".into());
    call.tool_name = Some("Bash".into());
    live.push_event("prompt-home", call);

    let mut res = PromptTraceEvent::new("tool_result", "Bash", &payload, "error", 25);
    res.tool_call_id = Some("call-home".into());
    res.tool_name = Some("Bash".into());
    live.push_event("prompt-home", res);

    DelegateEventSink::new(EventBus::default(), dir.path()).emit_with_reply(
        CompletionEvent {
            run_id: "run-home-del".into(),
            parent_thread_id: "thread-home".into(),
            provider: "codex".into(),
            model: "m".into(),
            state: DelegateState::Completed,
            summary: Some("ok".into()),
            emitted_at: "2026-12-29T00:00:00Z".into(),
            survivors: None,
        },
        Some(&payload),
    );

    // Direct store write with both multiline PEM key and home paths verifies both
    // redaction passes compose without dropping non-sensitive lines.
    let history = TraceHistory::shared(dir.path());
    let pem_and_home = [
        concat!("path /home/", "SyntheticPemUser/key.pem"),
        "-----BEGIN PRIVATE KEY-----",
        "SUPER_SECRET_KEY_MATERIAL",
        "-----END PRIVATE KEY-----",
    ]
    .join("\n");
    history.record(&TraceRecord {
        thread_id: Some("thread-pem"),
        ..result("run-pem", "call-pem", &pem_and_home)
    });

    let rows = history.list(Some("thread-home"), None, 10).unwrap();
    assert_eq!(rows.len(), 2);

    let (db_bytes, wal_bytes) = disk_bytes(dir.path());
    for needle in [
        "SyntheticWinUser",
        "SyntheticMacUser",
        "SyntheticLinuxUser",
        "SyntheticPemUser",
        "InputOnlyUser",
        "SUPER_SECRET_KEY_MATERIAL",
    ] {
        assert!(!contains(&db_bytes, needle), "leaked {needle} in sqlite db");
        assert!(!contains(&wal_bytes, needle), "leaked {needle} in sqlite wal");
    }

    for row in &rows {
        let page = history.detail(row.id, 0, 4096).unwrap().unwrap();
        let text = &page.output_chunk;
        for needle in [
            "SyntheticWinUser",
            "SyntheticMacUser",
            "SyntheticLinuxUser",
            "InputOnlyUser",
        ] {
            assert!(!text.contains(needle), "leaked {needle} in detail: {text}");
        }
        assert!(text.contains("%USERPROFILE%\\project\\src\\lib.rs"), "{text}");
        assert!(text.contains("~/Documents/notes.md"), "{text}");
        assert!(text.contains("~/.config/app.toml"), "{text}");
        assert!(text.contains("relative/notes.md utf8 caf\u{00e9}"), "{text}");
    }
    let pem_row = history.list(Some("thread-pem"), None, 10).unwrap().remove(0);
    let pem_text = history.detail(pem_row.id, 0, 4096).unwrap().unwrap().output_chunk;
    assert!(pem_text.contains("~/key.pem"), "{pem_text}");
    assert!(!pem_text.contains("SyntheticPemUser"), "{pem_text}");
    assert!(!pem_text.contains("SUPER_SECRET_KEY_MATERIAL"), "{pem_text}");
}

#[test]
fn home_directory_straddling_byte_cutoff_is_scrubbed_before_truncation() {
    let dir = TempDir::new("trace-home-cutoff");
    let fixed_est = store::ROW_OVERHEAD + 64;
    let max_bytes = fixed_est + 40;
    let history = TraceHistory::new(
        dir.path(),
        TraceRetentionPolicy {
            max_bytes,
            ..TraceRetentionPolicy::default()
        },
    );
    let prefix = "p".repeat(12);
    let raw = format!("{prefix} /home/{}", "BoundaryUserNameThatExceedsLimit/file.txt");
    history.record(&result("run-cut", "call-cut", &raw));

    let (db_bytes, wal_bytes) = disk_bytes(dir.path());
    assert!(!contains(&db_bytes, "BoundaryUser"));
    assert!(!contains(&wal_bytes, "BoundaryUser"));

    let row = history.list(Some("thread-1"), None, 10).unwrap().remove(0);
    let page = history.detail(row.id, 0, 1024).unwrap().unwrap();
    assert!(!page.output_chunk.contains("BoundaryUser"), "{}", page.output_chunk);
    assert!(page.output_chunk.contains("~/"), "{}", page.output_chunk);
}
