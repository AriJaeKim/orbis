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
    let start = json!({"hook_event_name":"SessionStart", "source":"compact","session_id":id});
    let path = tmp.path.join("daemon/hook_seen.json");
    let state = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    let first = deliver(&tmp, &event).unwrap();
    for (compact, dedup) in [(false, false), (true, false), (true, true)] {
        let mut cfg = fw_hooks::inject::InjectConfig::compact_defaults();
        cfg.compact = compact;
        cfg.dedup = dedup;
        fw_hooks::usage_hook::compute(&tmp.path, &id);
        assert!(state()["sessions"][&id][MODULE_NAME].is_array());
        fw_hooks::usage_hook::run_io_cfg(
            &tmp.path,
            start.to_string().as_bytes(),
            std::io::sink(),
            &cfg,
        );
        assert!(state()["sessions"][&id].get(MODULE_NAME).is_none());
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
    assert!(fw_hooks::usage_hook::compute(&tmp.path, "one").contains("initial usage"));
    assert_eq!(inject("one"), None);
    assert_eq!(
        inject("one").unwrap(),
        format!("{CONTEXT_HEADER}\n- [thread] thread: delta")
    );

    let path = tmp.path.join("daemon/hook_seen.json");
    let raw = fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("alpha"));
    let mut state: Value = serde_json::from_str(&raw).unwrap();
    let me = &mut state["sessions"]["one"];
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
