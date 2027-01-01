use super::*;

fn temp_spill_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "fw-hook-spill-{tag}-{}-{}",
        std::process::id(),
        SPILL_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn only_context_events_spill_usage_output() {
    let skill = temp_spill_root("usage-event");
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    fs::write(
        skill.join("config.json"),
        br#"{"hooks":{"output_spill":{"max_chars":32}}}"#,
    )
    .unwrap();
    let status = serde_json::json!({
        "updated_at": chrono::Utc::now().to_rfc3339(),
        "pace_line": "synthetic usage context",
        "update": {"available": true, "message": "ordinary advisory"}
    });
    fs::write(daemon.join("status.json"), status.to_string()).unwrap();
    let mut out = Vec::new();
    crate::usage_hook::run_io(
        &skill,
        &br#"{"hook_event_name":"Stop","session_id":"skip"}"#[..],
        &mut out,
    );
    assert!(out.is_empty());
    assert!(!skill.join(SPILL_SUBDIR).exists());

    crate::usage_hook::run_io(
        &skill,
        &br#"{"hook_event_name":"SessionStart","session_id":"emit"}"#[..],
        &mut out,
    );
    let reply: Value = serde_json::from_slice(&out).unwrap();
    let context = reply["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert_eq!(context, "synthetic usage context\n[output truncated; saved]");
    assert_eq!(
        fs::read_dir(skill.join(SPILL_SUBDIR).join("emit"))
            .unwrap()
            .count(),
        1
    );
    let _ = fs::remove_dir_all(skill);
}

#[test]
fn empty_under_cap_and_disabled_are_unchanged() {
    let dir = temp_spill_root("noop");
    let cfg = HookSpillConfig {
        directory: Some(dir.clone()),
        ..HookSpillConfig::default()
    };
    assert_eq!(spill_if_oversized("", Some("s1"), "hook", &cfg, None), "");

    let exact_cap = "a".repeat(DEFAULT_MAX_CHARS);
    assert_eq!(
        spill_if_oversized(&exact_cap, Some("s1"), "hook", &cfg, None),
        exact_cap
    );

    let over = "b".repeat(DEFAULT_MAX_CHARS + 50);
    let disabled = HookSpillConfig {
        enabled: false,
        directory: Some(dir.clone()),
        ..HookSpillConfig::default()
    };
    assert_eq!(
        spill_if_oversized(&over, Some("s1"), "hook", &disabled, None),
        over
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn oversized_output_redacts_secrets_before_spilling_and_returns_preview() {
    let dir = temp_spill_root("redact");
    let cfg = HookSpillConfig {
        enabled: true,
        max_chars: DEFAULT_MAX_CHARS,
        preview_head: 120,
        preview_tail: 120,
        directory: Some(dir.clone()),
    };

    let sk = ["sk-", "ant-api03-", "A1b2C3d4E5f6G7h8I9j0"].concat();
    let exact = "opaque-hook-secret-42xyz";
    let middle = "payload ".repeat(1_500);
    let full = format!("HEAD_MARKER api_key={sk} {middle} {exact} TAIL_MARKER");
    assert!(full.chars().count() > DEFAULT_MAX_CHARS);

    let preview = spill_if_oversized_with_secrets(
        &full,
        Some("sess/../escape"),
        "usage_hook",
        &cfg,
        None,
        &[exact],
    );
    assert!(preview.contains("[usage_hook output truncated"));
    assert!(preview.contains("full content saved to "));
    assert!(preview.contains("--- head ---"));
    assert!(preview.contains("--- tail ---"));
    assert!(preview.contains("HEAD_MARKER"));
    assert!(preview.contains("TAIL_MARKER"));
    assert!(!preview.contains(&sk), "preview leaked API key");
    assert!(!preview.contains(exact), "preview leaked exact secret");

    // Extract spill path from header and verify no traversal + file contents + permissions.
    let header = preview.lines().next().unwrap();
    let saved = header
        .split("full content saved to ")
        .nth(1)
        .unwrap()
        .trim_end_matches(']');
    let spill_path = PathBuf::from(saved);
    assert!(
        !spill_path
            .components()
            .any(|c| matches!(c, Component::ParentDir)),
        "spill path contains parent traversal: {spill_path:?}"
    );
    assert!(
        spill_path.starts_with(&dir),
        "path escaped spill root: {spill_path:?}"
    );
    let session_dir_name = spill_path
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .unwrap();
    assert!(!session_dir_name.contains(".."));
    assert!(!session_dir_name.contains('/'));
    assert!(!session_dir_name.contains('\\'));

    let disk_text = fs::read_to_string(&spill_path).unwrap();
    assert!(!disk_text.contains(&sk), "spill file leaked raw API key");
    assert!(!disk_text.contains(exact), "spill file leaked raw exact secret");
    assert!(disk_text.contains("HEAD_MARKER"));
    assert!(disk_text.contains("TAIL_MARKER"));
    assert!(disk_text.contains("<redacted>"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file_mode = fs::metadata(&spill_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        let dir_mode = fs::metadata(spill_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        let base_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(base_mode, 0o700);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn exact_secret_runs_before_regex_redaction_so_tail_cannot_leak() {
    let dir = temp_spill_root("order");
    let cfg = HookSpillConfig {
        enabled: true,
        max_chars: 512,
        preview_head: 64,
        preview_tail: 64,
        directory: Some(dir.clone()),
    };
    // Exact secret contains an email substring; if regex ran first it would rewrite the email
    // and break the exact match, leaking `-secret-tail-999`.
    let exact = ["alice", "@example.com-secret-tail-999"].concat();
    let payload = format!("START {exact} {} END", "z".repeat(600));
    let preview = spill_if_oversized_with_secrets(
        &payload,
        Some("s-order"),
        "hook",
        &cfg,
        None,
        &[exact.as_str()],
    );
    assert!(!preview.contains("secret-tail-999"), "preview leaked tail: {preview}");
    let header = preview.lines().next().unwrap();
    let saved = header
        .split("full content saved to ")
        .nth(1)
        .unwrap()
        .trim_end_matches(']');
    let disk_text = fs::read_to_string(saved).unwrap();
    assert!(!disk_text.contains("secret-tail-999"), "disk leaked tail: {disk_text}");
    assert!(!disk_text.contains("alice@example.com"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cargo_log_keeps_redacted_middle_failure_and_collapses_only_preview_runs() {
    let dir = temp_spill_root("cargo");
    let cfg = HookSpillConfig {
        max_chars: 768,
        directory: Some(dir.clone()),
        ..HookSpillConfig::default()
    };
    let exact = "opaque-value-secret-999";
    let key = ["sk-", "ant-api03-", "A1b2C3d4E5f6G7h8I9j0"].concat();
    let panic = "thread 'tests::delta' panicked at src/lib.rs:42:9";
    let noise = "test noise ... ok\n".repeat(414);
    let mut log = format!(
        "running tests\n{noise}before two\nbefore one\n{panic}\nafter one {exact}\nafter two api_key={key}\n{}",
        "test noise ... ok\n".repeat(405)
    );
    let footer = "test result: FAILED\n";
    log.push_str(&".".repeat(15_000 - log.len() - footer.len()));
    log.push_str(footer);
    assert_eq!(log.len(), 15_000);
    assert!(log.find(panic).unwrap().abs_diff(7_500) < 40);

    let preview =
        spill_if_oversized_with_secrets(&log, Some("cargo"), "test", &cfg, None, &[exact]);
    assert!(preview.chars().count() <= cfg.max_chars);
    assert!(preview.contains("running tests"));
    assert!(preview.contains("test result: FAILED"));
    assert!(preview.contains("test noise ... ok [x414]"));
    assert!(preview.contains("test noise ... ok [x405]"));
    assert_eq!(preview.matches(panic).count(), 1);
    assert!(preview.contains(&format!(
        "--- errors ---\nbefore two\nbefore one\n{panic}\nafter one"
    )));
    assert!(preview.contains("after two"));
    let saved = preview
        .lines()
        .next()
        .unwrap()
        .split_once("full content saved to ")
        .unwrap()
        .1;
    let disk = fs::read_to_string(saved.strip_suffix(']').unwrap()).unwrap();
    assert_eq!(disk.matches("test noise ... ok\n").count(), 819);
    assert!(!disk.contains("[x414]"));
    for redacted in [&disk, &preview] {
        assert!(!redacted.contains(exact));
        assert!(!redacted.contains(&key));
        assert!(redacted.contains("<redacted>"));
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn previews_bound_unicode_and_merge_overlapping_failure_context() {
    let log = format!(
        "{}a\nb\nSyntaxError: 漢\nTraceback\nc\nd\n{}",
        "先頭あ\n".repeat(300),
        "末尾い\n".repeat(300),
    );
    let cfg = HookSpillConfig::default();
    for room in 0..256 {
        let preview = preview::render(String::new(), &log, log.chars().count(), room, &cfg);
        assert!(preview.chars().count() <= room, "{room}: {preview}");
        if room >= 160 {
            assert!(preview.contains("--- errors ---\na\nb\nSyntaxError: 漢\nTraceback\nc\nd"));
            assert_eq!(preview.matches("Traceback").count(), 1);
        }
    }
}

#[test]
fn failures_already_visible_at_the_edges_are_not_repeated() {
    let text = format!(
        "error[E0308]\n{}AssertionError: mismatch",
        "abc\n".repeat(500)
    );
    let cfg = HookSpillConfig::default();
    let preview = preview::render(String::new(), &text, text.chars().count(), 256, &cfg);
    assert!(!preview.contains("--- errors ---"));
    assert_eq!(preview.matches("error[E0308]").count(), 1);
    assert_eq!(preview.matches("AssertionError").count(), 1);
    assert_eq!(preview.matches("[x500]").count(), 1);
}

#[test]
fn tiny_spill_budget_does_not_emit_an_incomplete_path() {
    let dir = temp_spill_root("no-overlap");
    let cfg = HookSpillConfig {
        enabled: true,
        max_chars: 50,
        preview_head: 60,
        preview_tail: 60,
        directory: Some(dir.clone()),
    };
    let preview = spill_if_oversized(&"あ".repeat(90), Some("s-overlap"), "hook", &cfg, None);
    assert!(preview.chars().count() <= cfg.max_chars);
    assert!(preview.contains("truncated"));
    assert!(!preview.contains("saved to "), "never show a partial path");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn spill_io_failure_still_returns_redacted_preview_without_panicking() {
    let dir = temp_spill_root("fail");
    let blocked_base = dir.join("not-a-dir");
    fs::write(&blocked_base, b"blocker").unwrap();

    let cfg = HookSpillConfig {
        enabled: true,
        max_chars: 150,
        preview_head: 24,
        preview_tail: 24,
        directory: Some(blocked_base),
    };
    let sk = ["ghp_", "Z9y8X7w6V5u4T3s2R1q0P9o8"].concat();
    let text = format!("START {sk} {} END", "x".repeat(200));
    let preview = spill_if_oversized(&text, Some("s1"), "rag_inject", &cfg, None);
    assert!(preview.contains("unavailable — spill write failed"));
    assert!(preview.contains("START"));
    assert!(preview.contains("END"));
    assert!(!preview.contains(&sk));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sanitize_session_segment_filters_windows_reserved_device_names() {
    for reserved in [
        "CON", "con", "PRN", "AUX", "NUL", "COM1", "com9", "LPT1", "lpt9", "CON.txt", "nul.log",
    ] {
        let seg = sanitize_session_segment(Some(reserved));
        assert!(
            !is_windows_reserved_device_name(&seg),
            "reserved device name survived sanitization: {reserved} -> {seg}"
        );
        assert!(seg.starts_with("session-"), "expected safe prefix for {reserved}: {seg}");
    }
    assert_eq!(sanitize_session_segment(Some("  ")), "no-session");
    assert_eq!(sanitize_session_segment(Some("...")), "no-session");
    assert_eq!(sanitize_session_segment(Some("COM10")), "COM10");
}

#[test]
fn parses_config_from_json_expands_tilde_and_loads_with_fallbacks() {
    let doc = serde_json::json!({
        "hooks": {
            "output_spill": {
                "enabled": true,
                "max_chars": 12000,
                "preview_head": 300,
                "preview_tail": 250
            }
        }
    });
    let cfg = HookSpillConfig::from_value(&doc);
    assert!(cfg.enabled);
    assert_eq!(cfg.max_chars, 12_000);
    assert_eq!(cfg.preview_head, 300);
    assert_eq!(cfg.preview_tail, 250);

    // Pure tilde expansion helper.
    let fake_home = Path::new("/srv/fake-home");
    assert_eq!(
        expand_tilde_with_home("~/spills", Some(fake_home)),
        fake_home.join("spills")
    );
    assert_eq!(expand_tilde_with_home("~", Some(fake_home)), fake_home);
    assert_eq!(
        expand_tilde_with_home("/abs/dir", Some(fake_home)),
        PathBuf::from("/abs/dir")
    );

    // `HookSpillConfig::load` fallbacks.
    assert_eq!(HookSpillConfig::load(None), HookSpillConfig::default());

    let skill_dir = temp_spill_root("cfg-load");
    assert_eq!(
        HookSpillConfig::load(Some(&skill_dir)),
        HookSpillConfig::default()
    );

    // Invalid config.json + valid hooks-config.json falls back to hooks-config.json.
    fs::write(skill_dir.join("config.json"), b"{not valid json").unwrap();
    fs::write(
        skill_dir.join("hooks-config.json"),
        serde_json::to_vec(&serde_json::json!({
            "output_spill": { "max_chars": 4321, "preview_head": 111 }
        }))
        .unwrap(),
    )
    .unwrap();
    let loaded = HookSpillConfig::load(Some(&skill_dir));
    assert_eq!(loaded.max_chars, 4321);
    assert_eq!(loaded.preview_head, 111);
    assert_eq!(loaded.preview_tail, DEFAULT_PREVIEW_TAIL);

    // Valid config.json without output_spill still falls back to hooks-config.json.
    fs::write(skill_dir.join("config.json"), b"{\"other\": true}").unwrap();
    assert_eq!(HookSpillConfig::load(Some(&skill_dir)).max_chars, 4321);

    // Valid config.json with output_spill takes precedence over hooks-config.json.
    fs::write(
        skill_dir.join("config.json"),
        serde_json::to_vec(&serde_json::json!({
            "hooks": { "output_spill": { "max_chars": 7777, "enabled": false } }
        }))
        .unwrap(),
    )
    .unwrap();
    let primary = HookSpillConfig::load(Some(&skill_dir));
    assert_eq!(primary.max_chars, 7777);
    assert!(!primary.enabled);

    let _ = fs::remove_dir_all(&skill_dir);
}

#[test]
fn spill_hook_envelope_context_spills_oversized_and_preserves_small_or_missing() {
    let skill_dir = temp_spill_root("envelope");
    fs::write(
        skill_dir.join("config.json"),
        serde_json::to_vec(&serde_json::json!({
            "hooks": { "output_spill": { "max_chars": 80, "preview_head": 20, "preview_tail": 20 } }
        }))
        .unwrap(),
    )
    .unwrap();

    let sk = ["sk-", "proj-Zx9Qm2Lp7Wv4Rt8Yb3Nc6"].concat();
    let mut env = serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "UserPromptSubmit",
            "additionalContext": format!("HEAD {sk} {} TAIL", "m".repeat(120))
        }
    });
    spill_hook_envelope_context(&mut env, Some("env-sess"), "rag_inject", Some(&skill_dir));
    let ctx = env["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    assert!(ctx.contains("output truncated"));
    assert!(ctx.chars().count() <= 80);
    assert!(!ctx.contains(&sk));

    // Under-cap envelope stays untouched.
    let mut small = serde_json::json!({
        "hookSpecificOutput": { "additionalContext": "short context" }
    });
    spill_hook_envelope_context(&mut small, Some("env-sess"), "rag_inject", Some(&skill_dir));
    assert_eq!(small["hookSpecificOutput"]["additionalContext"], "short context");

    // Missing additionalContext is a no-op.
    let mut empty = serde_json::json!({ "hookSpecificOutput": {} });
    spill_hook_envelope_context(&mut empty, Some("env-sess"), "rag_inject", Some(&skill_dir));
    assert_eq!(empty, serde_json::json!({ "hookSpecificOutput": {} }));

    let _ = fs::remove_dir_all(&skill_dir);
}

fn make_dir_link(target: &Path, link: &Path) {
    #[cfg(unix)]
    let created = std::os::unix::fs::symlink(target, link).is_ok();
    #[cfg(windows)]
    let created = std::os::windows::fs::symlink_dir(target, link).is_ok()
        || std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &link.to_string_lossy(), &target.to_string_lossy()])
            .output()
            .is_ok_and(|o| o.status.success());
    assert!(created, "could not create symlink or junction for test");
}

#[test]
fn refuses_symlink_or_junction_base_and_ancestor_directories() {
    let dir = temp_spill_root("symlink-refuse");
    let target = dir.join("real-target");
    fs::create_dir_all(&target).unwrap();
    let link = dir.join("link-base");
    make_dir_link(&target, &link);

    // Both direct symlink/junction base AND nested child under a symlinked ancestor must be refused.
    for bad_base in [link.clone(), link.join("nested")] {
        assert!(
            ensure_private_spill_dir(&bad_base, "sess1").is_err(),
            "accepted symlink/junction spill dir: {bad_base:?}"
        );
        let cfg = HookSpillConfig {
            enabled: true,
            max_chars: 40,
            preview_head: 16,
            preview_tail: 16,
            directory: Some(bad_base),
        };
        let preview = spill_if_oversized(&"x".repeat(80), Some("sess1"), "hook", &cfg, None);
        assert!(preview.contains("spill write failed"));
        assert!(preview.chars().count() <= cfg.max_chars);
    }
    assert!(
        fs::read_dir(&target).unwrap().next().is_none(),
        "spill wrote files through symlink/junction into target"
    );

    // Clean up junction/symlink safely without traversing it.
    let _ = fs::remove_dir(&link);
    let _ = fs::remove_file(&link);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn final_envelope_counts_escaped_bytes_and_newline() {
    use crate::core_compat::json::to_python_json_compact;
    let mut envelope = serde_json::json!({"hookSpecificOutput": {
        "hookEventName":"UserPromptSubmit", "additionalContext":""
    }});
    let overhead = to_python_json_compact(&envelope).len() + 1 - 2;
    envelope["hookSpecificOutput"]["additionalContext"] = Value::String("日\n\"\\\t".repeat(500));
    fit_context(&mut envelope, 160 - overhead).unwrap();
    assert!(to_python_json_compact(&envelope).len() < 160);
    assert!(envelope["hookSpecificOutput"]["additionalContext"].as_str().unwrap().starts_with('日'));
    assert!(fit_context(&mut envelope, 2).is_none());
}

#[test]
fn bracketed_spill_directory_is_never_cut_into_a_partial_path() {
    use crate::core_compat::json::to_python_json_compact;
    let header = r"[x output truncated — 9 chars; full content saved to C:\[dev]\spill\a.txt]";
    let text = format!("{header}\n--- head ---\nabc");
    let fit = |end: usize| {
        let cap = to_python_json_compact(&serde_json::json!(&text[..end])).len();
        let mut envelope = serde_json::json!({"hookSpecificOutput": {"additionalContext": text}});
        fit_context(&mut envelope, cap).unwrap();
        envelope["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_owned()
    };
    assert_eq!(fit(header.find(r"\spill").unwrap()), "[output truncated]");
    assert_eq!(fit(header.len()), header);
}

#[test]
fn retention_reaches_every_old_spill_across_capped_passes() {
    const SCAN_CAP: usize = 4;
    let base = temp_spill_root("retention-cursor");
    let put = |session: &str, index: usize, age_secs: u64| {
        let path = base.join(session).join(format!("{index:0width$x}.txt", width = SPILL_HEX_LEN));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "spill").unwrap();
        let modified = SystemTime::now() - std::time::Duration::from_secs(age_secs);
        File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
        path
    };
    let expired_secs = retention::DEFAULT_LIMITS.max_age_secs + 60;
    let limits = |max_scan_entries| retention::Limits { max_scan_entries, ..retention::DEFAULT_LIMITS };
    let pass = |cap| retention::prune(&base, "live", SystemTime::now(), &limits(cap));
    // Recent spills fill the first passes, within one session and across many.
    let recent: Vec<_> = (0..10).map(|i| put("a", i, 60)).chain((0..5).map(|i| put(&format!("b{i}"), 0, 60))).collect();
    let old = [put("a", 10, expired_secs), put("z", 0, expired_secs)];
    let cursor = base.join(retention::CURSOR_FILE);

    pass(SCAN_CAP);
    assert!(old.iter().all(|path| path.exists()) && cursor.exists());
    for _ in 0..20 {
        pass(SCAN_CAP);
    }
    assert!(old.iter().all(|path| !path.exists()));

    // The rotation wraps: a spill behind the cursor expires and is found too.
    let wrapped = put("a", 0, expired_secs);
    for _ in 0..20 {
        pass(SCAN_CAP);
    }
    assert!(!wrapped.exists() && recent[1..].iter().all(|path| path.exists()));

    // One pass from a mid-way or damaged cursor covers everything when it fits, then drops the cursor.
    for damaged in [false, true] {
        let late = [put("a", 0, expired_secs), put("z", 0, expired_secs)];
        pass(SCAN_CAP);
        if damaged {
            fs::write(&cursor, "{").unwrap();
        }
        pass(1_000);
        assert!(late.iter().all(|path| !path.exists()));
        assert!(!cursor.exists());
    }
    let _ = fs::remove_dir_all(base);
}

#[test]
fn retention_prunes_old_spills_but_keeps_the_current_session_and_foreign_files() {
    let dir = temp_spill_root("retention");
    let base = dir.join("spills");
    let put = |session: &str, name: &str, age_secs: u64| {
        let path = base.join(session).join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "spill").unwrap();
        let modified = SystemTime::now() - std::time::Duration::from_secs(age_secs);
        File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
        path
    };
    let name = |c: &str| format!("{}.txt", c.repeat(SPILL_HEX_LEN));
    let expired_secs = retention::DEFAULT_LIMITS.max_age_secs + 60;
    let expired = put("gone", &name("a"), expired_secs);
    let current = put("Live", &name("a"), expired_secs);
    let notes = put("mixed", "notes.txt", expired_secs);
    let mixed = put("mixed", &name("b"), expired_secs);
    let recent = put("recent", &name("c"), 120);
    let newest = put("recent", &name("d"), 60);
    let outside = dir.join("outside").join(name("e"));
    fs::create_dir_all(outside.parent().unwrap()).unwrap();
    fs::rename(put("moved", &name("e"), expired_secs), &outside).unwrap();
    make_dir_link(outside.parent().unwrap(), &base.join("linked"));

    // A real spill runs the pass.
    let cfg = HookSpillConfig { max_chars: 40, directory: Some(base.clone()), ..Default::default() };
    let preview = spill_if_oversized(&"x".repeat(80), Some("live"), "hook", &cfg, None);
    assert!(!preview.contains("spill write failed"));
    assert!(!expired.parent().unwrap().exists() && !mixed.exists());
    for kept in [&current, &notes, &recent, &newest, &outside] {
        assert!(kept.exists(), "{kept:?}");
    }

    // Over a limit, the oldest spill goes first.
    for (max_files, max_total_bytes) in [(1, u64::MAX), (usize::MAX, 5)] {
        put("recent", &name("c"), 120);
        let limits = retention::Limits { max_age_secs: 3_600, max_total_bytes, max_files, ..retention::DEFAULT_LIMITS };
        retention::prune(&base, "live", SystemTime::now(), &limits);
        assert!(!recent.exists() && newest.exists() && current.exists());
    }
    #[cfg(windows)]
    let _ = fs::remove_dir(base.join("linked"));
    let _ = fs::remove_dir_all(dir);
}
