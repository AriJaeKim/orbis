#[test]
fn no_tos_noncompliant_gemini_scraper_references_remain_in_fw_daemon_src() {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let forbidden = [
        concat!("bound_account", "_script"),
        concat!("collect_bound", "_account"),
        concat!("gemini_meter", ".py"),
        concat!("--daemon-app", "-only"),
    ];
    for entry in fs::read_dir(&src_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) != Some("rs") {
            continue;
        }
        let content = fs::read_to_string(&path).unwrap();
        for needle in forbidden {
            assert!(
                !content.contains(needle),
                "forbidden reference {needle:?} found in {}",
                path.display()
            );
        }
    }
}

#[cfg(any(unix, windows))]
#[test]
fn usage_rejects_invalid_utf8_in_cli_json_stdout() {
    let dir = temp_root("fw-gemini-utf8");
    let path = dir.join("usage.json");
    let mut bytes = json!({
        "status": "SUCCESS",
        "num_turns": 0,
        "usage": {"total_tokens": 0},
        "command": {
            "name": "usage",
            "data": {
                "groups": [{
                    "displayName": "Gemini",
                    "buckets": [{
                        "bucketId": "gemini-5h",
                        "window": "5h",
                        "remainingFraction": 0.7,
                        "resetTime": "2026-12-04T23:00:00Z"
                    }]
                }]
            }
        }
    })
    .to_string()
    .into_bytes();
    let command = || {
        #[cfg(unix)]
        let mut cmd = Command::new("sh");
        #[cfg(unix)]
        cmd.args(["-c", "echo diagnostic >&2; cat \"$1\"", "sh"])
            .arg(&path);
        #[cfg(windows)]
        let mut cmd = Command::new("powershell.exe");
        #[cfg(windows)]
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::Error.WriteLine('diagnostic'); $bytes = [IO.File]::ReadAllBytes($env:FW_TEST_GEMINI_JSON); [Console]::OpenStandardOutput().Write($bytes, 0, $bytes.Length)",
            ])
            .env("FW_TEST_GEMINI_JSON", &path);
        cmd
    };

    fs::write(&path, &bytes).unwrap();
    run_usage(command(), NOW, &StderrTail::default()).unwrap();
    let index = bytes.windows(6).position(|part| part == b"Gemini").unwrap();
    bytes[index] = 0xff;
    fs::write(&path, &bytes).unwrap();
    let result = run_usage(command(), NOW, &StderrTail::default());
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(result, Err(MeterError::InvalidData));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_agy_uses_path_only_without_an_override() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp_root("fw-agy-mac");
    let exe = root.join("agy");
    fs::write(&exe, "").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    let path = Some(root.as_os_str().to_owned());
    assert_eq!(macos_cli_path(None, path.clone()), Some(exe));
    assert_eq!(macos_cli_path(Some("missing".into()), path), None);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cli_and_state_paths_follow_the_python_collector() {
    let (dir, exe) = binary("fw-gemini-paths");
    let os = |p: &Path| Some(p.as_os_str().to_owned());
    // AGY_BIN, when set, is the only candidate.
    assert_eq!(cli_path_from(os(&exe), None, None), Some(exe.clone()));
    assert_eq!(
        cli_path_from(os(&dir.join("absent.exe")), os(&dir), os(&dir)),
        None
    );
    assert_eq!(
        cli_path_from(Some(OsString::from("  ")), os(&dir), None),
        None
    );
    assert_eq!(
        cli_path_from(Some(OsString::from("agy.exe")), os(&dir), None),
        None
    );
    let installed = dir.join("agy").join("bin");
    fs::create_dir_all(&installed).unwrap();
    fs::write(installed.join("agy.exe"), b"x").unwrap();
    let found = cli_path_from(None, os(&dir), os(&dir));
    if cfg!(windows) {
        assert_eq!(found, Some(installed.join("agy.exe")));
        let path = env::join_paths([Path::new("."), &dir]).unwrap();
        assert_eq!(
            cli_path_from(None, os(&dir.join("missing")), Some(path)),
            Some(exe.clone())
        );
    } else {
        assert_eq!(found, None);
    }
    assert_eq!(cli_path_from(None, None, None), None);

    let text = |s: &str| Some(OsString::from(s));
    let tail = Path::new("claude-usage-watch").join("gemini_cli_state.json");
    assert_eq!(
        state_file_from(text("L"), text("X"), text("H")),
        Some(Path::new("L").join(&tail))
    );
    assert_eq!(
        state_file_from(text(""), text("X"), text("H")),
        Some(Path::new("X").join(&tail))
    );
    assert_eq!(
        state_file_from(None, None, text("H")),
        Some(
            Path::new("H")
                .join(".claude-usage-watch")
                .join("gemini_cli_state.json")
        )
    );
    assert_eq!(state_file_from(None, None, None), None);
    assert!(supports_usage_subcommand(GOOD_HELP));
    assert!(!supports_usage_subcommand(
        "--print-timeout --output-format"
    ));
    let _ = fs::remove_dir_all(&dir);
}
