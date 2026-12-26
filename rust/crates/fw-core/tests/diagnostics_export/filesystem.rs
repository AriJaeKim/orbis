#[cfg(unix)]
fn link_dir(target: &Path, link: &Path) -> bool {
    std::os::unix::fs::symlink(target, link).is_ok()
}
#[cfg(windows)]
fn link_dir(target: &Path, link: &Path) -> bool {
    Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .is_ok_and(|o| o.status.success())
}
#[cfg(unix)]
fn link_file(target: &Path, link: &Path) -> bool {
    std::os::unix::fs::symlink(target, link).is_ok()
}
#[cfg(windows)]
fn link_file(target: &Path, link: &Path) -> bool {
    // Needs Developer Mode or the symlink privilege; callers skip when unavailable.
    std::os::windows::fs::symlink_file(target, link).is_ok()
}

#[test]
fn symlinks_junctions_and_hard_links_are_refused() {
    let t = common::Temp::new();
    let skill = make_skill(&t.0);
    let outside = t.0.join("outside");
    fs::create_dir(&outside).unwrap();
    for name in ["status.json", "install.json", "events.jsonl"] {
        fs::write(outside.join(name), "{\"leak\": \"OUTSIDE_SECRET_999\"}\n").unwrap();
    }
    fs::write(
        outside.join("config.json"),
        "{\"leak\": \"OUTSIDE_SECRET_999\"}",
    )
    .unwrap();
    fs::remove_dir_all(skill.join("daemon")).unwrap();
    assert!(link_dir(&outside, &skill.join("daemon")), "directory link");
    fs::remove_file(skill.join("VERSION")).unwrap();
    fs::hard_link(outside.join("config.json"), skill.join("VERSION")).unwrap();
    let file_link = {
        fs::remove_file(skill.join("config.json")).unwrap();
        link_file(&outside.join("config.json"), &skill.join("config.json"))
    };
    let out = t.0.join("links.zip");
    let s = export_diagnostics(&skill, &out, &opts()).unwrap();
    for source in [
        "daemon/status.json",
        "daemon/install.json",
        "daemon/events.jsonl",
        "VERSION",
    ] {
        assert_eq!(status_of(&s, source), "skipped_unsafe_path", "{source}");
    }
    if file_link {
        assert_eq!(status_of(&s, "config.json"), "skipped_unsafe_path");
    }
    for body in zip_map(&out).values() {
        assert!(!body.contains("OUTSIDE_SECRET_999"));
    }
    // A linked skill folder itself is refused outright.
    let linked_skill = t.0.join("linked-skill");
    assert!(link_dir(&outside, &linked_skill));
    let err = export_diagnostics(&linked_skill, &t.0.join("l.zip"), &opts()).unwrap_err();
    assert_eq!(err.kind(), ExportErrorKind::SkillDir);
    // A linked output leaf is refused and its target is left alone.
    if link_file(&outside.join("config.json"), &t.0.join("linked.zip")) {
        let err = export_diagnostics(&skill, &t.0.join("linked.zip"), &opts()).unwrap_err();
        assert_eq!(err.kind(), ExportErrorKind::OutputPath);
        assert!(
            fs::read_to_string(outside.join("config.json"))
                .unwrap()
                .contains("OUTSIDE")
        );
    }
}

#[test]
fn rejects_bad_output_paths_without_touching_skill_dir() {
    let t = common::Temp::new();
    let skill = make_skill(&t.0);
    let before = snapshot(&skill);
    for bad in [
        skill.join("bundle.zip"),
        skill.join("new").join("deeper").join("bundle.zip"),
        skill.join("daemon").join("x.zip"),
        t.0.join("..").join("escape.zip"),
        t.0.join("out").join("..").join("x.zip"),
        PathBuf::new(),
    ] {
        let err = export_diagnostics(&skill, &bad, &opts()).unwrap_err();
        assert_eq!(err.kind(), ExportErrorKind::OutputPath, "{bad:?}");
    }
    #[cfg(windows)]
    for bad in [r"\\.\NUL", "NUL", r"C:relative.zip"] {
        assert!(
            export_diagnostics(&skill, Path::new(bad), &opts()).is_err(),
            "{bad}"
        );
    }
    #[cfg(windows)]
    {
        let upper = PathBuf::from(skill.to_string_lossy().to_uppercase()).join("x.zip");
        assert!(
            export_diagnostics(&skill, &upper, &opts()).is_err(),
            "case-folded skill path"
        );
    }
    fs::create_dir(t.0.join("dir.zip")).unwrap();
    let err = export_diagnostics(&skill, &t.0.join("dir.zip"), &opts()).unwrap_err();
    assert_eq!(err.kind(), ExportErrorKind::OutputPath);
    assert_eq!(snapshot(&skill), before);
    let err = export_diagnostics(&t.0.join("missing"), &t.0.join("m.zip"), &opts()).unwrap_err();
    assert_eq!(err.kind(), ExportErrorKind::SkillDir);
}

#[test]
fn errors_never_echo_secrets() {
    let t = common::Temp::new();
    let skill = make_skill(&t.0);
    let secret_dir = t.0.join(fake_anthropic());
    let err = export_diagnostics(&secret_dir, &t.0.join("e.zip"), &opts()).unwrap_err();
    let err2 =
        export_diagnostics(&skill, &skill.join(fake_gh()).join("e.zip"), &opts()).unwrap_err();
    for e in [err, err2] {
        let text = format!("{e} {e:?}");
        assert!(
            !text.contains(&fake_anthropic()) && !text.contains(&fake_gh()),
            "{text}"
        );
        assert!(!text.contains(&t.0.to_string_lossy().to_string()), "{text}");
    }
}

#[test]
fn failed_publish_leaves_existing_output_untouched() {
    let t = common::Temp::new();
    let skill = make_skill(&t.0);
    let out_dir = t.0.join("out");
    fs::create_dir(&out_dir).unwrap();
    let out = out_dir.join("bundle.zip");
    fs::write(&out, b"previous bundle").unwrap();

    #[cfg(windows)]
    let guard = {
        use std::os::windows::fs::OpenOptionsExt;
        // No sharing at all: neither probe nor replace can touch the published file.
        fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&out)
            .unwrap()
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&out_dir, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::write(out_dir.join("probe"), b"x").is_ok() {
            eprintln!("running with write override (root); skipping atomic failure check");
            fs::set_permissions(&out_dir, fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
    }
    let err = export_diagnostics(&skill, &out, &opts()).unwrap_err();
    assert_eq!(err.kind(), ExportErrorKind::Write);
    #[cfg(windows)]
    drop(guard);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&out_dir, fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(fs::read(&out).unwrap(), b"previous bundle");
    let leftovers: Vec<_> = fs::read_dir(&out_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftovers, ["bundle.zip"], "no staged temp files remain");
    // Once released, a retry publishes normally.
    let s = export_diagnostics(&skill, &out, &opts()).unwrap();
    assert_eq!(fs::read(&out).unwrap().len() as u64, s.zip_bytes);
}

#[test]
fn missing_sources_are_reported() {
    let t = common::Temp::new();
    let skill = t.0.join("empty-skill");
    fs::create_dir(&skill).unwrap();
    let s = export_diagnostics(&skill, &t.0.join("e.zip"), &opts()).unwrap();
    assert!(s.included.is_empty());
    assert_eq!(s.missing.len(), 5);
    assert_eq!(s.redacted_count, 0);
    let files = zip_map(&t.0.join("e.zip"));
    assert_eq!(
        files.keys().collect::<Vec<_>>(),
        ["manifest.json", "metadata.json"]
    );
    let meta: serde_json::Value = serde_json::from_str(&files["metadata.json"]).unwrap();
    assert_eq!(meta["watcher_state"], "unknown");
    assert!(meta["fleet_watch_version"].is_null());
}

fn pem_marker(kind: &str) -> String {
    format!("-----{kind} RSA {}-----", ["PRIVATE", " KEY"].concat())
}
fn pem_body(lines: usize) -> Vec<String> {
    (0..lines)
        .map(|i| format!("MIIE{i:02}{}", "Qk9EWWJ5dGVz".repeat(5)))
        .collect()
}
fn events_of(skill: &Path, out: &Path, o: &ExportOptions) -> (ExportSummary, String) {
    let s = export_diagnostics(skill, out, o).unwrap();
    let events = zip_map(out)["files/daemon/events.jsonl"].clone();
    (s, events)
}
fn assert_no_pem_body(events: &str, body: &[String]) {
    for line in body {
        // No 8-byte run of any body line may survive, not just whole lines.
        for chunk in line.as_bytes().windows(8) {
            let chunk = std::str::from_utf8(chunk).unwrap();
            assert!(!events.contains(chunk), "leaked {chunk:?} in {events:?}");
        }
    }
}

#[test]
fn multi_line_plain_text_pem_in_events_is_fully_redacted() {
    let t = common::Temp::new();
    let skill = make_skill(&t.0);
    let body = pem_body(6);
    let mut events = String::from("{\"seq\": 0, \"msg\": \"before\"}\n");
    events.push_str(&format!("key dump: {}\n", pem_marker("BEGIN")));
    for line in &body[..3] {
        events.push_str(&format!("{line}\n"));
    }
    events.push_str(&format!("{} trailing note\n", pem_marker("END")));
    events.push_str("{\"seq\": 1, \"msg\": \"between\"}\n");
    // An unclosed block reaching EOF is redacted through the end of the window.
    events.push_str(&format!("{}\n", pem_marker("BEGIN")));
    for line in &body[3..] {
        events.push_str(&format!("{line}\n"));
    }
    fs::write(skill.join("daemon").join("events.jsonl"), &events).unwrap();
    let (s, out) = events_of(&skill, &t.0.join("pem.zip"), &opts());
    assert_no_pem_body(&out, &body);
    assert!(!out.contains("PRIVATE"), "{out}");
    let lines: Vec<_> = out.lines().collect();
    assert_eq!(
        lines,
        [
            r#"{"msg":"before","seq":0}"#,
            "key dump: <redacted>",
            " trailing note",
            r#"{"msg":"between","seq":1}"#,
            "<redacted>",
        ]
    );
    assert!(s.redacted_count >= 2);
}

#[test]
fn tail_window_starting_mid_pem_never_leaks_key_body() {
    let t = common::Temp::new();
    let skill = make_skill(&t.0);
    let body = pem_body(10);
    let mut head = String::new();
    for seq in 0..20 {
        head.push_str(&format!(
            "{{\"seq\": {seq}, \"msg\": \"{}\"}}\n",
            "p".repeat(60)
        ));
    }
    head.push_str(&format!("{}\n", pem_marker("BEGIN")));
    let mut tail = String::new();
    for line in &body {
        tail.push_str(&format!("{line}\n"));
    }
    tail.push_str(&format!("{}\n", pem_marker("END")));
    tail.push_str("{\"seq\": 99, \"msg\": \"after\"}\n");
    fs::write(
        skill.join("daemon").join("events.jsonl"),
        format!("{head}{tail}"),
    )
    .unwrap();
    // The window starts partway through the fourth body line: BEGIN is out of view.
    let skip = body[..3].iter().map(|l| l.len() + 1).sum::<usize>() + 10;
    let o = ExportOptions {
        max_tail_bytes: tail.len() - skip,
        ..opts()
    };
    let (s, out) = events_of(&skill, &t.0.join("mid.zip"), &o);
    assert_no_pem_body(&out, &body);
    assert!(!out.contains("PRIVATE"), "{out}");
    let lines: Vec<_> = out.lines().collect();
    assert_eq!(lines, ["<redacted>", r#"{"msg":"after","seq":99}"#]);
    let ev = s
        .entries
        .iter()
        .find(|e| e.source == "daemon/events.jsonl")
        .unwrap();
    assert_eq!(ev.truncated, Some(true));
    // Line-capped windows that cut off BEGIN are covered the same way.
    let o = ExportOptions {
        max_tail_lines: 4,
        ..opts()
    };
    let (_, out) = events_of(&skill, &t.0.join("lines.zip"), &o);
    assert_no_pem_body(&out, &body);
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        ["<redacted>", r#"{"msg":"after","seq":99}"#]
    );
}

#[test]
fn manifest_exported_at_is_redacted() {
    let t = common::Temp::new();
    let skill = make_skill(&t.0);
    let o = ExportOptions {
        exported_at: Some(format!("{} {}", STAMP, fake_gh())),
        ..opts()
    };
    let out = t.0.join("stamp.zip");
    export_diagnostics(&skill, &out, &o).unwrap();
    let files = zip_map(&out);
    for name in ["manifest.json", "metadata.json"] {
        assert!(!files[name].contains(&fake_gh()), "leaked in {name}");
    }
}
