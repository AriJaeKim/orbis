use super::*;

fn deliver(tmp: &TempDir, event: &Value) -> Option<Value> {
    let mut out = Vec::new();
    run_io(
        None,
        Some(&tmp.path),
        event.to_string().as_bytes(),
        &mut out,
    );
    (!out.is_empty()).then(|| serde_json::from_slice(&out).unwrap())
}

fn fixture(requests: usize) -> (TempDir, thread::JoinHandle<()>) {
    let tmp = TempDir::new("history");
    let (port, _, handle) = spawn_mock_daemon(requests, Duration::ZERO, |_, _| {
        (200, json!({"hits":[{"snippet":"same context"}]}))
    });
    tmp.write(
        "daemon/local-api.json",
        &json!({
            "http_port": port, "token": synthetic_bearer_token()
        })
        .to_string(),
    );
    tmp.write(
        "config.json",
        r#"{"rag_inject":{"enabled":true,"scope":"threads"}}"#,
    );
    (tmp, handle)
}

#[test]
fn same_session_isolates_repositories_and_normalizes_subdirectories() {
    let (tmp, handle) = fixture(4);
    fs::create_dir_all(tmp.path.join("first/.git")).unwrap();
    fs::create_dir_all(tmp.path.join("first/src")).unwrap();
    tmp.write("second/.git", "gitdir: ../metadata");
    let ask = |cwd: &str| {
        deliver(
            &tmp,
            &json!({
                "session_id":"shared","cwd":tmp.path.join(cwd),"prompt":"Find prior context about repositories"
            }),
        )
    };
    let first = ask("first").unwrap();
    assert_eq!(ask("first/src"), None);
    assert_eq!(ask("second"), Some(first));
    assert_eq!(ask("first"), None);
    let raw = fs::read_to_string(tmp.path.join("daemon/hook_seen.json")).unwrap();
    assert!(!raw.contains("first") && !raw.contains("second"));
    handle.join().unwrap();
}

struct BrokenOutput {
    fail_write: bool,
}

impl Write for BrokenOutput {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.fail_write {
            Err(std::io::ErrorKind::BrokenPipe.into())
        } else {
            Ok(bytes.len())
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::BrokenPipe.into())
    }
}

#[test]
fn preview_does_not_record_undelivered_context() {
    let (tmp, handle) = fixture(2);
    let event = json!({"session_id":"preview","prompt":"Look up the history of this regression"});
    let cfg = load_config(None, Some(&tmp.path));
    let preview = evaluate_event(&event, &cfg).unwrap();
    assert!(!tmp.path.join("daemon/hook_seen.json").exists());
    assert_eq!(deliver(&tmp, &event), Some(preview));
    handle.join().unwrap();
}

#[test]
fn failed_write_or_flush_allows_same_prompt_to_retry() {
    let (tmp, handle) = fixture(3);
    let event = crate::antigravity_prompt();
    for fail_write in [true, false] {
        run_io(
            None,
            Some(&tmp.path),
            event.to_string().as_bytes(),
            BrokenOutput { fail_write },
        );
        assert!(!tmp.path.join("daemon/hook_seen.json").exists());
    }
    assert!(deliver(&tmp, &event)
        .unwrap()
        .to_string()
        .contains("same context"));
    assert_eq!(deliver(&tmp, &event), Some(json!({})));
    handle.join().unwrap();
}

#[test]
fn compact_session_start_clears_rag_even_when_usage_dedup_is_off() {
    let (tmp, handle) = fixture(4);
    let event = crate::antigravity_prompt();
    let id = event["conversationId"].as_str().unwrap().to_owned();
    let start = json!({"hook_event_name":"SessionStart", "source":"compact","session_id":id,"cwd":event["cwd"]});
    let path = tmp.path.join("daemon/hook_seen.json");
    let state = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    let first = deliver(&tmp, &event).unwrap();
    for (compact, dedup) in [(false, false), (true, false), (true, true)] {
        let mut cfg = fw_hooks::inject::InjectConfig::compact_defaults();
        cfg.compact = compact;
        cfg.dedup = dedup;
        cfg.max_bytes = 8;
        tmp.write(
            "daemon/status.json",
            &json!({"update":{"available":true,"message":"long update".repeat(500)}}).to_string(),
        );
        assert!(state()["sessions"]
            .as_object()
            .unwrap()
            .values()
            .any(|v| v[MODULE_NAME].is_array()));
        fw_hooks::usage_hook::run_io_cfg(
            &tmp.path,
            start.to_string().as_bytes(),
            std::io::sink(),
            &cfg,
        );
        assert!(state()["sessions"]
            .as_object()
            .unwrap()
            .values()
            .all(|v| v.get(MODULE_NAME).is_none()));
        assert_eq!(deliver(&tmp, &event), Some(first.clone()));
    }
    handle.join().unwrap();
}

#[test]
fn native_prompt_claim_is_scoped_to_the_checkout() {
    let (tmp, handle) = fixture(2);
    let mut event = crate::antigravity_prompt();
    for repo in ["a", "b"] {
        fs::create_dir_all(tmp.path.join(repo).join(".git")).unwrap();
        event["cwd"] = json!(tmp.path.join(repo));
        assert!(deliver(&tmp, &event)
            .unwrap()
            .to_string()
            .contains("same context"));
    }
    handle.join().unwrap();
}

#[test]
fn session_injects_only_novel_hits_until_their_individual_ttl_expires() {
    let tmp = TempDir::new("delta");
    let turn = AtomicUsize::new(0);
    let (port, _, handle) = spawn_mock_daemon(6, Duration::ZERO, move |_, _| {
        let third = if turn.fetch_add(1, Ordering::SeqCst) < 2 {
            "gamma"
        } else {
            "delta"
        };
        (
            200,
            json!({"hits":[{"snippet":"alpha"},{"snippet":"beta"},{"snippet":third}]}),
        )
    });
    tmp.write(
        "daemon/local-api.json",
        &json!({
            "http_port":port,"token":synthetic_bearer_token()
        })
        .to_string(),
    );
    tmp.write(
        "config.json",
        r#"{"rag_inject":{"enabled":true,"scope":"threads"}}"#,
    );
    let cfg = load_config(None, Some(&tmp.path));
    assert_eq!(cfg.dedup_ttl, Duration::from_secs(1800));
    let inject = |sid: &str| {
        let event = json!({"session_id":sid,"prompt":"Find prior context for the regression"});
        deliver(&tmp, &event).map(|e| {
            e["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap()
                .to_owned()
        })
    };
    let first = inject("one").unwrap();
    assert_eq!(first, format!("{CONTEXT_HEADER}\n- [thread] thread: alpha\n- [thread] thread: beta\n- [thread] thread: gamma"));
    tmp.write("daemon/status.json", r#"{"pace_line":"initial usage"}"#);
    let mut usage = Vec::new();
    fw_hooks::usage_hook::run_io(&tmp.path, &br#"{"session_id":"one"}"#[..], &mut usage);
    assert!(String::from_utf8(usage).unwrap().contains("initial usage"));
    assert_eq!(inject("one"), None);
    assert_eq!(
        inject("one").unwrap(),
        format!("{CONTEXT_HEADER}\n- [thread] thread: delta")
    );

    let path = tmp.path.join("daemon/hook_seen.json");
    let raw = fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("alpha"));
    let mut state: Value = serde_json::from_str(&raw).unwrap();
    let me = state["sessions"]
        .as_object_mut()
        .unwrap()
        .values_mut()
        .next()
        .unwrap();
    assert!(me["off"].is_number());
    let ring = me[MODULE_NAME].as_array_mut().unwrap();
    assert_eq!(ring.len(), 4);
    assert_ne!(
        ring[0][0],
        fw_hooks::inject::line_hash("- [thread] thread: alpha")
    );
    for entry in ring {
        entry[1] = json!(entry[1].as_f64().unwrap() - 1801.0);
    }
    fs::write(&path, state.to_string()).unwrap();
    let refreshed = first.replace("gamma", "delta");
    assert_eq!(inject("one").unwrap(), refreshed);
    assert_eq!(inject("two").unwrap(), refreshed);
    fs::write(&path, "{broken").unwrap();
    assert_eq!(inject("one").unwrap(), refreshed);
    assert_eq!(fs::read_to_string(path).unwrap(), "{broken");
    handle.join().unwrap();
}

#[test]
fn session_only_records_hits_delivered_within_the_wire_budget() {
    let tmp = TempDir::new("wire");
    let (port, _, handle) = spawn_mock_daemon(2, Duration::ZERO, |_, _| {
        (
            200,
            json!({"hits":[{"snippet":"short"},{"snippet":"long ".repeat(40)}]}),
        )
    });
    tmp.write(
        "daemon/local-api.json",
        &json!({
            "http_port":port,"token":synthetic_bearer_token()
        })
        .to_string(),
    );
    let configure = |budget| {
        tmp.write(
            "config.json",
            &json!({"rag_inject":{
                "enabled":true,"scope":"threads","dedup_ttl_s":60,"max_bytes":budget
            }})
            .to_string(),
        );
    };
    configure(160);
    let cfg = load_config(None, Some(&tmp.path));
    assert_eq!(cfg.dedup_ttl, Duration::from_secs(60));
    let event = json!({"session_id":"wire","prompt":"Find context for the wire budget"});
    let first = deliver(&tmp, &event).unwrap();
    assert!(first["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains("short"));
    configure(1024);
    let next = deliver(&tmp, &event).unwrap();
    let delta = next["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(!delta.contains("short"));
    assert!(delta.contains("long long"));
    handle.join().unwrap();
}

fn usage(tmp: &TempDir, event: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    fw_hooks::usage_hook::run_io(&tmp.path, event.to_string().as_bytes(), &mut out);
    out
}

fn status(tmp: &TempDir, level: &str, pace: &str) {
    tmp.write(
        "daemon/status.json",
        &json!({"updated_at":chrono::Utc::now().to_rfc3339(),
        "weekly_pct":41.5,"session_pct":12.0,"weekly_elapsed_pct":45.0,
        "level":level,"pace_line":pace})
        .to_string(),
    );
}

fn context(out: &[u8]) -> String {
    serde_json::from_slice::<Value>(out).unwrap()["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn coach(tmp: &TempDir) {
    tmp.write(
        "daemon/coach-lessons.json",
        &json!({"schema_version":1,"available":true,
        "lessons":[{"id":"L000104","claim":"Verify rollback checksum before headless rollout",
            "category":"ops","op":"annotate","state":"active","tier":"L3","proposer_pinned":true,
            "verifier_pinned":true,"nodes":["rollout"]}]})
        .to_string(),
    );
    tmp.write(
        "hooks-config.json",
        &json!({"enabled":true,"modules":{
        "lesson_prompt_inject":{"enabled":true,"skill_dir":tmp.path},
        "rag_inject":{"enabled":true,"scope":"threads"},
        "prompt_cache_guard":{"enabled":true}}})
        .to_string(),
    );
}

#[test]
fn shared_wire_budget_includes_guard_coach_usage_and_escaped_rag_in_either_order() {
    use fw_hooks::{guards, lesson_prompt_inject};
    let tmp = TempDir::new("combined");
    let (port, _, handle) = spawn_mock_daemon(2, Duration::ZERO, |_, _| {
        (
            200,
            json!({"hits":[{"snippet":"\u{754c}\u{1f642}\"\\ ".repeat(2000)}]}),
        )
    });
    tmp.write(
        "daemon/local-api.json",
        &json!({"http_port":port,"token":synthetic_bearer_token()}).to_string(),
    );
    tmp.write(
        "config.json",
        r#"{"rag_inject":{"enabled":true,"scope":"threads"}}"#,
    );
    coach(&tmp);
    let alert = "HOLD: launch no new workflow before 14:00. ESTOP: stop running workflows and keep the gate closed.";
    status(&tmp, "HOLD", alert);
    for first in [true, false] {
        let id = format!("combined-{first}");
        let event = json!({"hook_event_name":"UserPromptSubmit","session_id":id,"cwd":tmp.path,
            "prompt":"Verify rollback checksum before headless rollout","idle_secs":999,"active_context_tokens":200000});
        let input = event.to_string();
        let start = if first {
            usage(
                &tmp,
                &json!({"hook_event_name":"SessionStart","session_id":id,"cwd":tmp.path}),
            )
        } else {
            vec![]
        };
        let guard = guards::run_with_reader(
            &guards::GuardCli {
                config: tmp.path.join("hooks-config.json"),
                module: "prompt_cache_guard".to_owned(),
            },
            input.as_bytes(),
        );
        assert!(guard.contains("Compact"), "{guard}");
        let mut lesson = Vec::new();
        lesson_prompt_inject::run_io(None, Some(&tmp.path), input.as_bytes(), &mut lesson);
        assert!(context(&lesson).contains("L000104"));
        let mut rag = Vec::new();
        run_io(None, Some(&tmp.path), input.as_bytes(), &mut rag);
        assert!(context(&rag).contains('\u{754c}'));
        let submit = usage(&tmp, &event);
        assert_eq!(context(if first { &start } else { &submit }), alert);
        let total = start.len() + guard.len() + lesson.len() + rag.len() + submit.len();
        assert!(
            total <= fw_hooks::inject::TURN_ONE_HOOK_BUDGET_BYTES,
            "{total}"
        );
    }
    handle.join().unwrap();
}

#[test]
fn usage_retries_write_and_flush_failure_scopes_repos_and_recovers_corruption() {
    let tmp = TempDir::new("usage-retry");
    let pace =
        "USAGE PACE normal pacing with a very long report that would otherwise exceed the limit";
    status(&tmp, "OK", pace);
    let mut event = json!({"session_id":"shared","cwd":tmp.path.join("a")});
    for repo in ["a", "b"] {
        fs::create_dir_all(tmp.path.join(repo).join(".git")).unwrap();
    }
    let seen = tmp.path.join("daemon/hook_seen.json");
    for fail_write in [true, false] {
        fw_hooks::usage_hook::run_io(
            &tmp.path,
            event.to_string().as_bytes(),
            BrokenOutput { fail_write },
        );
        assert!(!seen.exists());
    }
    let line = context(&usage(&tmp, &event));
    assert!(
        line.len() <= 64
            && line.lines().count() == 1
            && line.contains("12.0%")
            && line.contains("41.5%")
            && line.contains("45.0%"),
        "{line}"
    );
    assert!(usage(&tmp, &event).is_empty());
    event["cwd"] = json!(tmp.path.join("b"));
    assert_eq!(context(&usage(&tmp, &event)), line);
    event["cwd"] = json!(tmp.path.join("a"));
    assert!(usage(&tmp, &event).is_empty());
    let stop = "ESTOP: pause immediately. HOLD until the owner verifies the cap and explicitly resumes work.";
    status(&tmp, "ESTOP", stop);
    let before = fs::read(&seen).unwrap();
    fw_hooks::usage_hook::run_io(
        &tmp.path,
        event.to_string().as_bytes(),
        BrokenOutput { fail_write: false },
    );
    assert_eq!(before, fs::read(&seen).unwrap());
    assert_eq!(context(&usage(&tmp, &event)), stop);
    for bad in [
        r#"{"v":1,"sessions":"#,
        r#"{"v":1,"sessions":[]}"#,
        "{broken",
    ] {
        fs::write(&seen, bad).unwrap();
        tmp.write("daemon/prompt-inject-dedup.json", bad);
        assert_eq!(context(&usage(&tmp, &event)), stop);
        assert!(usage(&tmp, &event).is_empty());
    }
    event["hook_event_name"] = json!("SessionStart");
    event["source"] = json!("compact");
    assert_eq!(context(&usage(&tmp, &event)), stop);
}

#[test]
fn critical_alert_precedes_five_newer_events_and_survives_small_configured_cap() {
    let tmp = TempDir::new("alert");
    tmp.write(
        "config.json",
        r#"{"hook_compact":{"enabled":true,"max_bytes":64}}"#,
    );
    status(&tmp, "OK", "PACE OK");
    let event = json!({"session_id":"cap"});
    let _ = usage(&tmp, &event);
    let notice = "Hard-cap HOLD: do not launch new tasks before the reset. ESTOP: preserve every instruction.";
    let mut log = format!("{}\n", json!({"kind":"critical","line":notice}));
    for i in 0..8 {
        log.push_str(&format!(
            "{}\n",
            json!({"kind":"callout","line":format!("routine {i}")})
        ));
    }
    tmp.write("daemon/events.jsonl", &log);
    assert_eq!(context(&usage(&tmp, &event)), notice);
}

#[test]
fn native_coaching_retries_failed_flush_and_resets_after_compaction() {
    let tmp = TempDir::new("coach-flush");
    coach(&tmp);
    let mut event = crate::antigravity_prompt();
    event["lastUserInput"] = json!("Verify rollback checksum before headless rollout");
    let input = event.to_string();
    let run = |out: &mut dyn Write| {
        fw_hooks::lesson_prompt_inject::run_io(None, Some(&tmp.path), input.as_bytes(), out)
    };
    run(&mut BrokenOutput { fail_write: false });
    assert!(!tmp.path.join("daemon/lesson-inject-dedup.json").exists());
    let mut out = Vec::new();
    run(&mut out);
    assert!(String::from_utf8(out).unwrap().contains("L000104"));
    let mut out = Vec::new();
    run(&mut out);
    assert_eq!(out, b"{}\n");
    usage(
        &tmp,
        &json!({"hookEventName":"SessionStart","source":"compact","conversationId":event["conversationId"],"cwd":event["cwd"]}),
    );
    let mut replay = Vec::new();
    run(&mut replay);
    assert!(String::from_utf8(replay).unwrap().contains("L000104"));
}

#[test]
fn warning_and_hold_keep_the_full_pace_line_even_with_compaction() {
    let tmp = TempDir::new("escalation");
    tmp.write(
        "config.json",
        r#"{"hook_compact":{"enabled":true,"max_bytes":64}}"#,
    );
    let event = json!({"session_id":"warning"});
    for level in ["WARNING", "HOLD", "STOP", "ESTOP"] {
        let notice = format!("USAGE PACE | {level}: quota at 99%. Do not launch another workflow until 18:00. Keep running work safe.");
        status(&tmp, level, &notice);
        assert_eq!(context(&usage(&tmp, &event)), notice);
    }
}

#[test]
fn long_pending_stop_takes_priority_over_a_coach_running_first() {
    let tmp = TempDir::new("long-stop");
    coach(&tmp);
    let notice = format!("ESTOP: {} HOLD until reset.", "\u{754c}\"".repeat(218));
    status(&tmp, "ESTOP", &notice);
    let event = json!({"session_id":"long","cwd":tmp.path,
        "prompt":"Verify rollback checksum before headless rollout"});
    let mut lesson = Vec::new();
    fw_hooks::lesson_prompt_inject::run_io(
        None,
        Some(&tmp.path),
        event.to_string().as_bytes(),
        &mut lesson,
    );
    let line = usage(&tmp, &event);
    assert_eq!(context(&line), notice);
    assert!(lesson.len() + line.len() + 205 <= fw_hooks::inject::TURN_ONE_HOOK_BUDGET_BYTES);
    let start = json!({"session_id":"long","cwd":tmp.path,"hook_event_name":"SessionStart","source":"compact"});
    let startup = usage(&tmp, &start);
    assert!(context(&startup).starts_with("ESTOP / HOLD"));
    let submit = usage(&tmp, &event);
    assert!(context(&submit).contains("ESTOP"));
    assert!(startup.len() + submit.len() + 205 <= fw_hooks::inject::TURN_ONE_HOOK_BUDGET_BYTES);
    if context(&submit) != notice {
        let mut next = event.clone();
        next["prompt"] = json!("next");
        assert_eq!(context(&usage(&tmp, &next)), notice);
    }
}

fn usage_cursor(tmp: &TempDir) -> Value {
    let doc: Value =
        serde_json::from_slice(&fs::read(tmp.path.join("daemon/hook_seen.json")).unwrap()).unwrap();
    doc["sessions"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone()
}

#[test]
fn expired_backlog_and_recent_warnings_never_turn_into_a_stop() {
    let tmp = TempDir::new("old-usage");
    status(&tmp, "OK", "PACE OK");
    let mut log = "{\"ts\":\"2020-01-01T00:00:00Z\",\"line\":\"USAGE SESSION STOP 99%\"}\r\n{\"line\":\"WARN\"}\n".repeat(5000);
    let now = chrono::Utc::now().timestamp();
    for record in [
        json!({"ts":now,"line":"WARN near quota"}),
        json!({"ts":now,"line":"USAGE SESSION WARN stop at 99%"}),
        json!({"ts":now-5,"resets_at":now-1,"line":"STOP expired"}),
        json!({"ts":now-5,"line":"USAGE SESSION STOP 99%"}),
        json!({"ts":now,"active":false,"line":"HOLD inactive"}),
        json!({"line":"ESTOP undated"}),
    ] {
        log.push_str(&format!("{record}\n"));
    }
    tmp.write("daemon/events.jsonl", &log);
    let event = json!({"session_id":"expired","prompt":"one"});
    let result = context(&usage(&tmp, &event));
    assert!(
        !result.contains("STOP") && !result.contains("HOLD") && !result.contains("WARN"),
        "{result}"
    );
    assert_eq!(usage_cursor(&tmp)["off"], log.len());
    assert!(usage(&tmp, &event).is_empty());
}

#[test]
fn recovery_chunks_do_not_filter_new_appends_as_history() {
    let tmp = TempDir::new("recovery-chunks");
    status(&tmp, "OK", "PACE OK");
    let mut log = String::new();
    for i in 0..3 {
        let line = format!("ESTOP {i} {}", "x".repeat(250));
        log.push_str(&format!(
            "{}\r\n",
            json!({"ts":chrono::Utc::now().timestamp(),"line":line})
        ));
    }
    tmp.write("daemon/events.jsonl", &log);
    let mut prev = 0;
    for i in 0..4 {
        let event = json!({"session_id":"chunks","prompt":i.to_string()});
        let result = context(&usage(&tmp, &event));
        assert!(result.contains(&format!("ESTOP {i}")), "{result}");
        let next = usage_cursor(&tmp)["off"].as_u64().unwrap();
        assert!(next > prev);
        prev = next;
        if i == 0 {
            log.push_str("{\"line\":\"ESTOP 3 live\"}\n");
            tmp.write("daemon/events.jsonl", &log);
        }
    }
    assert_eq!(prev, log.len() as u64);
}

#[test]
fn oversized_start_preserves_submit_reserve_and_explicit_hold() {
    let tmp = TempDir::new("start-reserve");
    status(&tmp, "ESTOP", &format!("ESTOP {}", "x".repeat(1080)));
    let start = usage(
        &tmp,
        &json!({"session_id":"reserve","hook_event_name":"SessionStart"}),
    );
    assert!(context(&start).starts_with("ESTOP / HOLD"));
    tmp.write(
        "daemon/status.json",
        &json!({"updated_at":chrono::Utc::now().to_rfc3339(),
        "hold":true,"pace_line":"threshold reached"})
        .to_string(),
    );
    let submit = usage(&tmp, &json!({"session_id":"reserve","prompt":"first"}));
    assert_eq!(context(&submit), "HOLD: threshold reached");
    assert!(start.len() + submit.len() + 205 <= fw_hooks::inject::TURN_ONE_HOOK_BUDGET_BYTES);
}

#[test]
fn omitted_nominal_retries_and_truncated_advisory_advances_once() {
    let tmp = TempDir::new("pace-pending");
    tmp.write(
        "daemon/status.json",
        &json!({"updated_at":chrono::Utc::now().to_rfc3339(),
        "session_pct":117.5,"weekly_pct":108.0,"weekly_elapsed_pct":101.0})
        .to_string(),
    );
    let notice = format!("ESTOP {}", "x".repeat(695));
    let mut log = format!(
        "{}\n",
        json!({"ts":chrono::Utc::now().timestamp(),"line":notice})
    );
    tmp.write("daemon/events.jsonl", &log);
    let start = usage(
        &tmp,
        &json!({"session_id":"pace","hook_event_name":"SessionStart"}),
    );
    assert_eq!(context(&start), notice);
    let event = json!({"session_id":"pace","prompt":"submit"});
    let line = context(&usage(&tmp, &event));
    assert!(
        line.contains("117.5%") && line.contains("108.0%") && line.len() <= 64,
        "{line}"
    );
    log.push_str(&format!("{}\n", json!({"line":"ordinary".repeat(500)})));
    tmp.write("daemon/events.jsonl", &log);
    let next = json!({"session_id":"pace","prompt":"next"});
    assert!(context(&usage(&tmp, &next)).starts_with("ordinary"));
    assert_eq!(usage_cursor(&tmp)["off"], log.len());
    assert!(usage(&tmp, &json!({"session_id":"pace","prompt":"last"})).is_empty());
}

#[test]
fn unavailable_store_suppresses_context_but_keeps_minimal_stop() {
    let tmp = TempDir::new("budget-offline");
    status(&tmp, "OK", "PACE OK");
    fs::create_dir(tmp.path.join("daemon/prompt-inject-dedup.json")).unwrap();
    let event = json!({"session_id":"no-store","prompt":"one"});
    assert!(usage(&tmp, &event).is_empty());
    status(&tmp, "WARN", "USAGE SESSION WARN stop at 99%");
    let warning = usage(&tmp, &event);
    assert!(warning.len() < 200 && context(&warning).starts_with("WARN"));
    status(&tmp, "ESTOP", &format!("ESTOP {}", "x".repeat(400)));
    let out = usage(&tmp, &event);
    assert!(out.len() < 200 && context(&out).starts_with("ESTOP / HOLD"));
    assert!(!tmp.path.join("daemon/hook_seen.json").exists());
}

fn live_session(name: &str) -> TempDir {
    let tmp = TempDir::new(name);
    status(&tmp, "OK", "PACE OK");
    tmp.write("daemon/events.jsonl", "");
    usage(&tmp, &json!({"session_id":"live","prompt":"init"}));
    assert_eq!(usage_cursor(&tmp)["off"], 0);
    tmp
}

fn drain_live(tag: &str, event: &str) {
    let tmp = live_session(tag);
    let lines: Vec<_> = (0..7)
        .map(|i| format!("{tag} {i} {}", "?\"".repeat(85)))
        .collect();
    let records: Vec<_> = lines
        .iter()
        .map(|line| format!("{}\r\n", json!({"line":line})))
        .collect();
    tmp.write("daemon/events.jsonl", &records.concat());
    let mut count = 0;
    for i in 0..=lines.len() {
        let out = usage(
            &tmp,
            &json!({"session_id":"live","prompt":i.to_string(),"hook_event_name":event}),
        );
        if count == lines.len() {
            assert!(out.is_empty());
            return;
        }
        assert!(out.len() <= fw_hooks::inject::TURN_ONE_HOOK_BUDGET_BYTES);
        let batch = context(&out);
        let n = batch.lines().count();
        assert!(n > 0 && n < lines.len());
        assert_eq!(batch, lines[count..count + n].join("\n"));
        count += n;
        assert_eq!(usage_cursor(&tmp)["off"], records[..count].concat().len());
    }
    panic!("live backlog did not drain");
}

#[test]
fn live_warnings_drain_without_a_stop() {
    drain_live("WARN", "UserPromptSubmit");
}

#[test]
fn live_stops_drain_in_complete_batches() {
    drain_live("STOP", "UserPromptSubmit");
}

#[test]
fn post_tool_use_bounds_live_batches() {
    drain_live("HOLD", "PostToolUse");
}

#[test]
fn oversized_live_record_is_acknowledged_once() {
    for (tag, expected) in [("WARN stop at 99%", "WARN"), ("STOP", "ESTOP / HOLD")] {
        let tmp = live_session("large-live");
        let log = format!(
            "{}\n",
            json!({"line":format!("{tag} {}", "x".repeat(8192))})
        );
        tmp.write("daemon/events.jsonl", &log);
        let out = usage(&tmp, &json!({"session_id":"live","prompt":"one"}));
        assert!(out.len() < 200 && context(&out).starts_with(expected));
        assert_eq!(usage_cursor(&tmp)["off"], log.len());
        assert!(usage(&tmp, &json!({"session_id":"live","prompt":"two"})).is_empty());
    }
}

#[test]
fn live_cursor_skips_inactive_and_superseded_records() {
    let tmp = live_session("live-filter");
    let now = chrono::Utc::now().timestamp();
    let log = [
        json!({"line":"STOP expired","expires_at":now-1}),
        json!({"line":"ESTOP resolved","resolved":true}),
        json!({"line":"HOLD stale","ts":now-3600}),
        json!({"line":"USAGE SESSION STOP superseded","ts":now-5}),
        json!({"line":"WARN current"}),
    ]
    .iter()
    .map(|r| format!("{r}\n"))
    .collect::<String>();
    tmp.write("daemon/events.jsonl", &log);
    assert_eq!(
        context(&usage(&tmp, &json!({"session_id":"live","prompt":"one"}))),
        "WARN current"
    );
    assert_eq!(usage_cursor(&tmp)["off"], log.len());
}
