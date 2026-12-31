#[test]
fn view_adds_checked_at_stale_and_last_ok() {
    let agents = ["claude", "codex", "gemini"];
    let mut view = View::default();
    let m = view.render(&agents, &la(), NOW, 30.0);
    let unread = json!({"ok": false, "error": "not read yet", "stale": true, "checked_at": null});
    assert_eq!(m["claude"], unread);
    assert_eq!(m["codex"], unread);
    assert_eq!(m["gemini"], unread);

    view.record(
        "claude",
        NOW,
        json!({"ok": true, "as_of": "x", "five_hour": {"pct": 1.0}}),
    );
    view.record(
        "codex",
        NOW - 100.0,
        json!({"ok": true, "primary": {"pct": 2.0}}),
    );
    let m = view.render(&agents, &la(), NOW, 30.0);
    assert_eq!(
        m["claude"],
        json!({"ok": true, "as_of": "x", "five_hour": {"pct": 1.0}, "stale": false,
                   "checked_at": "2026-12-04T14:00:00-08:00"})
    );
    assert_eq!(m["codex"]["stale"], false);
    assert_eq!(m["codex"]["checked_at"], "2026-12-04T13:58:20-08:00");
    assert!(m["codex"].get("last_ok").is_none());

    // A good read ages into stale after three read periods.
    let m = view.render(&agents, &la(), NOW + 81.0, 30.0);
    assert_eq!(m["codex"]["stale"], true);
    assert_eq!(m["codex"]["ok"], true);
    // A longer poll interval stretches the allowance.
    assert_eq!(
        view.render(&agents, &la(), NOW + 81.0, 120.0)["codex"]["stale"],
        false
    );
    // Read "after" now: the clock moved back.
    assert_eq!(
        view.render(&agents, &la(), NOW - 500.0, 30.0)["claude"]["stale"],
        true
    );

    // A second failure in a row is stale at once and carries the last good read.
    for at in [NOW, NOW + 60.0] {
        view.record(
            "codex",
            at,
            json!({"ok": false, "error": "meter poll timed out"}),
        );
    }
    let m = view.render(&agents, &la(), NOW + 60.0, 30.0);
    assert_eq!(m["codex"]["ok"], false);
    assert_eq!(m["codex"]["stale"], true);
    assert_eq!(m["codex"]["error"], "meter poll timed out");
    assert_eq!(m["codex"]["checked_at"], "2026-12-04T14:01:00-08:00");
    assert_eq!(
        m["codex"]["last_ok"],
        json!({"ok": true, "primary": {"pct": 2.0}, "checked_at": "2026-12-04T13:58:20-08:00"})
    );
    // Only the listed sources are shown.
    let only = view.render(&["claude"], &la(), NOW, 30.0);
    assert_eq!(only.len(), 1);
}

#[test]
fn bundled_codex_picks_this_platform_and_the_newest_build() {
    let home = temp_root("fw-meters-codex");
    let exe = if cfg!(windows) { "codex.exe" } else { "codex" };
    let os = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    let arch = env::consts::ARCH;
    let other_os = if cfg!(windows) { "linux" } else { "windows" };
    let place = |editor: &str, version: &str, platform: &str| {
        let dir = home
            .join(editor)
            .join("extensions")
            .join(format!("openai.chatgpt-{version}"))
            .join("bin")
            .join(platform);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(exe);
        fs::write(&path, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    };
    assert_eq!(bundled_codex(&home, exe), None);
    place(".vscode", "1.0.0", &format!("{other_os}-{arch}"));
    assert_eq!(bundled_codex(&home, exe), None);
    let old = place(".vscode", "1.0.0", &format!("{os}-{arch}"));
    assert_eq!(bundled_codex(&home, exe), Some(old.clone()));
    let new = place(".cursor", "2.0.0", &format!("{os}-{arch}"));
    let later = SystemTime::now() + Duration::from_secs(120);
    fs::File::options()
        .write(true)
        .open(&new)
        .unwrap()
        .set_modified(later)
        .unwrap();
    assert_eq!(bundled_codex(&home, exe), Some(new));
    // PATH search wants a real file in an absolute folder.
    let bin = old.parent().unwrap();
    assert_eq!(
        on_path(Path::new(exe), Some(bin.as_os_str())),
        Some(old.clone())
    );
    assert_eq!(
        on_path(Path::new("absent-tool"), Some(bin.as_os_str())),
        None
    );
    assert_eq!(on_path(Path::new(exe), None), None);
    let _ = fs::remove_dir_all(&home);
}
