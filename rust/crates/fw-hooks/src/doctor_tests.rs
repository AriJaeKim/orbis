use super::*;
use crate::doctor_repair::repair_hooks;
use serde_json::json;

#[path = "tests/doctor_fixture.rs"]
mod doctor_fixture;
use doctor_fixture::HookFixture;

fn norm(s: &str) -> String {
    s.replace('\\', "/")
}

fn files(fx: &HookFixture) -> Vec<HookFile> {
    discover_files(Some(&fx.home), &|_| None, std::slice::from_ref(&fx.t3_root))
}

#[test]
fn command_paths_respect_quotes_and_home() {
    let home = std::path::absolute("home").unwrap();
    let abs = std::path::absolute("a b").unwrap().join("x.py");
    let cmd = format!("call \"{}\" --skill-dir ~/.fleet-watch rel/x.py", abs.display());
    let paths = command_paths(&cmd, Some(&home));
    assert_eq!(
        paths,
        vec![
            (abs.display().to_string(), abs.clone()),
            ("~/.fleet-watch".to_owned(), home.join(".fleet-watch")),
        ]
    );
    assert_eq!(command_paths("~/x", None), vec![]);
    let single = format!("py '{}'", abs.display());
    assert_eq!(command_paths(&single, None)[0].1, abs);
}

#[test]
fn only_recognized_hook_invocations_are_repairable() {
    let fx = HookFixture::new("fw-doctor-signatures");
    let adapter = format!(r#""{}""#, fx.dead_codex.display());
    let lane = format!(r#""{}/personal/tools/feature_lane.py""#, fx.home.display());
    let repairable = |cmd: &str| {
        paths::tokens(cmd, None)
            .iter()
            .any(|token| token.replacement(cmd, &fx.skill).is_ok())
    };
    for prefix in [
        "python -I -B -X utf8",
        "python3.12.exe",
        "pythonw3.11 -W ignore --check-hash-based-pycs always --",
    ] {
        assert!(repairable(&format!("{prefix} {adapter} --module guard_commands")));
    }
    assert!(repairable(&format!(
        r#""{}" --module="usage_statusline""#,
        fx.dead_shim.display()
    )));
    assert!(repairable(&format!("python {lane} --policy policy.json hook post")));
    for cmd in [
        format!("python {lane} export --tag hook"),
        format!("python {lane} --tag hook pre"),
        format!("python {lane} hook export"),
        format!("python {adapter} --module personal_export"),
        format!("python {adapter} -- --module guard_commands"),
        format!("python -c {adapter} --module guard_commands"),
        format!("python -m {adapter} --module guard_commands"),
        format!("python3.fake.exe {adapter} --module guard_commands"),
        format!(r#"python "{}" export --tag hook"#, fx.ephemeral_lane.display()),
    ] {
        assert!(!repairable(&cmd), "{cmd}");
    }
    fx.cleanup();
}

#[test]
fn quoted_apostrophes_and_short_names_survive_repair() {
    let fx = HookFixture::new("fw-doctor-quotes");
    let cmd = format!(
        r#""{}/O'Brien/fw-hook-shim.exe" --module usage_statusline"#,
        fx.home.display()
    );
    let token = paths::tokens(&cmd, None).pop().unwrap();
    for (name, allowed) in [("RUNNER~1", true), ("O'Brien", true), ("~other", false)] {
        let skill = fx.home.join(name);
        std::fs::create_dir_all(skill.join("bin")).unwrap();
        std::fs::write(skill.join("bin/fw-hook-shim.exe"), b"").unwrap();
        assert_eq!(token.replacement(&cmd, &skill).is_ok(), allowed, "{name}");
    }
    fx.cleanup();
}

#[cfg(windows)]
#[test]
fn cmd_style_shim_paths_are_found_and_repaired_in_the_same_form() {
    let fx = HookFixture::new("fw-doctor-cmd");
    let old = fx.home.join("old bin").join("fw-hook-shim.exe");
    let command = |path: &Path| {
        fw_core::context_precedence::hook_command::for_cmd(&format!(
            r#""{}" --module usage_statusline --skill-dir "C:\my skill""#,
            path.display()
        ))
    };
    let skill = fx.home.join("new skill");
    let target = skill.join("bin").join("fw-hook-shim.exe");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, b"").unwrap();
    let mut cmd = command(&old);
    let token = paths::tokens(&cmd, None).into_iter().next().unwrap();
    assert_eq!(token.path, old);
    let to = token.replacement(&cmd, &skill).unwrap();
    cmd.replace_range(token.span, &to);
    assert_eq!(cmd, command(&target));
    fx.cleanup();
}

#[test]
fn relative_host_overrides_surface_without_home() {
    let files = discover_files(None, &|_| Some("relative".into()), &[]);
    let report = inspect(&files, Path::new("unused"), None);
    assert_eq!(report.clients.len(), 2);
    for (client, key) in report.clients.iter().zip(["CLAUDE_CONFIG_DIR", "CODEX_HOME"]) {
        assert_eq!(client.status, Health::Broken);
        assert_eq!(
            client.error.as_ref().unwrap(),
            &format!("{key} must be an absolute path")
        );
    }
}

#[test]
fn preview_and_apply_reject_oversized_serialized_output() {
    let fx = HookFixture::new("fw-doctor-output");
    let doc = json!({
        "statusLine": {"command": format!(r#""{}" --module usage_statusline"#, fx.dead_shim.display())},
        "padding": vec![0; 290_000],
    });
    let original = serde_json::to_vec(&doc).unwrap();
    std::fs::write(&fx.claude_file, &original).unwrap();
    for apply in [false, true] {
        let report = repair_hooks(&files(&fx)[..1], &fx.skill, None, apply, "limit").unwrap();
        assert_eq!(report.errors[0].error, "repaired file too large");
        assert_eq!(report.files_changed, 0);
        assert!(report.backups.is_empty() && report.changes.is_empty());
    }
    assert_eq!(std::fs::read(&fx.claude_file).unwrap(), original);
    fx.cleanup();
}

#[test]
fn walker_covers_claude_codex_and_antigravity_shapes() {
    let mut doc = json!({
        "statusLine": {"command": "s"},
        "hooks": {"Stop": [{"command": "flat"}, {"hooks": [{"command": "c", "commandWindows": "w"}]}]},
        "fleet-watch:x": {"enabled": true, "PreInvocation": [{"command": "g"}], "PreToolUse": [{"hooks": [{"command": "n"}]}]},
        "permissions": {"allow": ["Bash"]},
    });
    let seen = |client| {
        let mut out = Vec::new();
        for_each_command(&mut doc.clone(), client, &mut |loc, cmd| {
            out.push((loc.group.clone(), loc.event.clone(), loc.field, cmd.clone()));
        });
        out
    };
    let claude = seen(Client::Claude);
    assert_eq!(claude.len(), 4, "{claude:?}");
    assert!(claude.contains(&(None, "Stop".into(), "commandWindows", "w".into())));
    let agy = seen(Client::Antigravity);
    assert_eq!(agy.len(), 6, "{agy:?}");
    assert!(agy.contains(&(
        Some("fleet-watch:x".into()),
        "PreInvocation".into(),
        "command",
        "g".into()
    )));
    assert!(agy.contains(&(Some("fleet-watch:x".into()), "PreToolUse".into(), "command", "n".into())));
    for_each_command(&mut doc, Client::Codex, &mut |_, cmd| cmd.push('!'));
    assert_eq!(doc["hooks"]["Stop"][1]["hooks"][0]["commandWindows"], "w!");
    assert_eq!(
        doc["fleet-watch:x"]["PreInvocation"][0]["command"], "g",
        "codex ignores groups"
    );
}

#[test]
fn doctor_flags_every_planted_hook_in_every_client() {
    let fx = HookFixture::new("fw-hooks-doctor-fixture");
    let files = files(&fx);
    assert_eq!(files.len(), 4, "three host files and one T3 provider home");
    assert_eq!(files[3].scope, Scope::T3Provider);
    let report = inspect(&files, &fx.skill, Some(&fx.home));
    assert!(!report.ok);
    assert_eq!(report.status, Health::Broken);
    let found: Vec<(String, String, Issue)> = report
        .findings
        .iter()
        .map(|f| (norm(&f.file), norm(&f.path), f.issue))
        .collect();
    let has = |file: &Path, path: &Path, issue| {
        found.contains(&(
            norm(&file.display().to_string()),
            norm(&path.display().to_string()),
            issue,
        ))
    };
    for file in [&fx.gemini_file, &fx.t3_file] {
        assert!(has(file, &fx.dead_gemini, Issue::Missing));
        assert!(has(file, &fx.dead_gemini, Issue::EphemeralWorktree));
    }
    assert!(has(&fx.codex_file, &fx.dead_codex, Issue::Missing));
    assert!(has(&fx.codex_file, &fx.ephemeral_lane, Issue::EphemeralWorktree));
    assert!(
        !has(&fx.codex_file, &fx.ephemeral_lane, Issue::Missing),
        "the lane script exists"
    );
    assert!(has(&fx.claude_file, &fx.dead_shim, Issue::Missing));
    let windows = report
        .findings
        .iter()
        .filter(|f| f.loc.field == "commandWindows")
        .count();
    assert_eq!(
        windows, 3,
        "commandWindows: dead guard (missing + ephemeral) and ephemeral lane"
    );
    let groups: Vec<_> = report.findings.iter().filter_map(|f| f.loc.group.as_deref()).collect();
    assert!(
        groups.contains(&"fleet-watch:guard_protected_branches"),
        "nested Antigravity hooks"
    );
    assert!(report.findings.iter().any(|f| f.loc.event == PRE_INVOCATION_EVENT));
    assert!(
        report.findings.iter().all(|f| f.repair_target.is_some()),
        "every planted path has a canonical copy"
    );
    assert!(report
        .advisories
        .iter()
        .any(|a| norm(&a.path) == norm(&fx.user_hook.display().to_string())));
    for planted in fx.planted() {
        assert!(
            found.iter().any(|(_, path, _)| *path == norm(&planted)),
            "{planted} not flagged"
        );
    }
    let status = |file: &Path| {
        let want = norm(&file.display().to_string());
        report.clients.iter().find(|c| norm(&c.file) == want).unwrap().status
    };
    assert_eq!(status(&fx.claude_file), Health::Broken);
    assert_eq!(status(&fx.t3_file), Health::Broken);
    fx.cleanup();
}

const PRE_INVOCATION_EVENT: &str = crate::registry::PRE_INVOCATION;

#[test]
fn repair_dry_run_writes_nothing_and_apply_clears_every_finding() {
    let fx = HookFixture::new("fw-hooks-repair-fixture");
    let files = files(&fx);
    let before: Vec<Vec<u8>> = files.iter().map(|f| std::fs::read(&f.path).unwrap()).collect();
    let dry = repair_hooks(&files, &fx.skill, Some(&fx.home), false, "20261220T000000Z").unwrap();
    assert!(!dry.applied && dry.backups.is_empty());
    assert_eq!(dry.files_changed, 4);
    assert!(dry.unrepairable.is_empty(), "{:?}", dry.unrepairable);
    assert!(!dry.health.findings.is_empty());
    let after_dry: Vec<Vec<u8>> = files.iter().map(|f| std::fs::read(&f.path).unwrap()).collect();
    assert_eq!(before, after_dry, "dry run must not write");

    let applied = repair_hooks(&files, &fx.skill, Some(&fx.home), true, "20261220T000000Z").unwrap();
    assert!(applied.applied);
    assert_eq!(applied.changes, dry.changes);
    assert_eq!(applied.backups.len(), 4);
    for (file, original) in files.iter().zip(&before) {
        let backup = format!("{}.bak-20261220T000000Z", file.path.display());
        assert_eq!(
            &std::fs::read(&backup).unwrap(),
            original,
            "backup holds the original bytes"
        );
    }
    assert!(applied.health.findings.is_empty(), "{:#?}", applied.health.findings);
    assert!(applied.health.ok);
    assert_eq!(applied.health.status, Health::Healthy);
    assert_eq!(applied.health.commands_checked, dry.health.commands_checked);

    let codex: Value = serde_json::from_slice(&std::fs::read(&fx.codex_file).unwrap()).unwrap();
    let pre = &codex["hooks"]["PreToolUse"];
    assert_eq!(
        pre[0]["hooks"][0]["command"],
        fx.user_command.as_str(),
        "unrelated hook kept verbatim"
    );
    assert_eq!(pre[0]["matcher"], "Bash");
    let guard = pre[1]["hooks"][0]["command"].as_str().unwrap();
    assert!(
        guard.contains(&norm(
            &registry::canonical_hooks_dir(&fx.skill)
                .join("codex.py")
                .display()
                .to_string()
        )),
        "{guard}"
    );
    assert!(!guard.contains('\\'), "forward-slash style is preserved: {guard}");
    assert_eq!(pre[1]["hooks"][0]["timeout"], 5);
    let claude: Value = serde_json::from_slice(&std::fs::read(&fx.claude_file).unwrap()).unwrap();
    assert_eq!(claude["permissions"]["allow"][0], "Bash(ls:*)");
    let shim = fx.skill.join("bin").join("fw-hook-shim.exe").display().to_string();
    assert!(claude["statusLine"]["command"].as_str().unwrap().contains(&shim));
    let gemini: Value = serde_json::from_slice(&std::fs::read(&fx.gemini_file).unwrap()).unwrap();
    assert_eq!(gemini["local:user"]["Stop"][0]["command"], fx.user_command.as_str());
    assert_eq!(gemini["fleet-watch:auto_clear"]["enabled"], true);

    let again = repair_hooks(&files, &fx.skill, Some(&fx.home), true, "20261220T000000Z").unwrap();
    assert!(
        again.changes.is_empty() && again.backups.is_empty(),
        "repair is idempotent"
    );
    fx.cleanup();
}

#[test]
fn repair_refuses_without_a_canonical_copy_and_rejects_bad_stamps() {
    let fx = HookFixture::new("fw-hooks-repair-missing-copy");
    std::fs::remove_file(registry::canonical_hooks_dir(&fx.skill).join("codex.py")).unwrap();
    let files = files(&fx);
    let before = std::fs::read(&fx.codex_file).unwrap();
    let report = repair_hooks(&files, &fx.skill, Some(&fx.home), true, "s1").unwrap();
    assert!(report
        .unrepairable
        .iter()
        .any(|u| u.reason == "no_canonical_copy" && norm(&u.path) == norm(&fx.dead_codex.display().to_string())));
    assert!(!report.health.ok, "the dead codex adapter remains reported");
    let codex: Value = serde_json::from_slice(&std::fs::read(&fx.codex_file).unwrap()).unwrap();
    let guard = codex["hooks"]["PreToolUse"][1]["hooks"][0]["command"].as_str().unwrap();
    assert!(guard.contains("cuw-wt"), "an unfixable path is left alone");
    assert_ne!(
        before,
        std::fs::read(&fx.codex_file).unwrap(),
        "the lane path in the same file is still fixed"
    );
    for stamp in ["", "../x", "a b", &"x".repeat(33)] {
        assert!(repair_hooks(&files, &fx.skill, Some(&fx.home), false, stamp).is_err());
    }
    fx.cleanup();
}

#[test]
fn invalid_files_are_broken_not_fatal() {
    let fx = HookFixture::new("fw-hooks-doctor-invalid");
    std::fs::write(&fx.codex_file, b"[1,2]").unwrap();
    let report = inspect(&files(&fx), &fx.skill, Some(&fx.home));
    let codex = report.clients.iter().find(|c| c.client == "codex").unwrap();
    assert_eq!(
        (codex.status, codex.error.as_deref()),
        (Health::Broken, Some("expected a JSON object"))
    );
    let empty = inspect(&[], &fx.skill, None);
    assert!(empty.ok && empty.status == Health::Healthy && empty.commands_checked == 0);
    fx.cleanup();
}

#[test]
fn deployed_scripts_are_canonical_and_repair_only_replaces_the_managed_span() {
    let fx = HookFixture::new("fw-doctor-spans");
    for name in registry::ADAPTERS {
        assert!(classify(&registry::canonical_hooks_dir(&fx.skill).join(name), &fx.skill).is_empty());
    }
    for name in registry::LANE_TOOLS {
        assert!(classify(&fx.skill.join(registry::TOOLS_DIR_NAME).join(name), &fx.skill).is_empty());
    }
    let old = fx.dead_codex.display();
    let command = format!(r#"python -I "{old}" --module=guard_commands --log="{old}.log" --other="{old}""#);
    let user = format!(
        r#"python "{}/user/codex.py" --module=guard_commands"#,
        fx.home.display()
    );
    let doc = json!({"hooks":{"Stop":[{"command":command,"commandWindows":user}]}});
    let mut bytes = b"\xef\xbb\xbf".to_vec();
    bytes.extend(serde_json::to_vec(&doc).unwrap());
    std::fs::write(&fx.codex_file, &bytes).unwrap();
    let files = files(&fx);
    let file = &files[1..2];
    let report = repair_hooks(file, &fx.skill, Some(&fx.home), true, "span").unwrap();
    assert_eq!(report.changes.len(), 1, "{report:?}");
    assert_eq!(report.unrepairable.len(), 3);
    let (saved, raw) = snapshot(&file[0]).unwrap().unwrap();
    assert!(raw.starts_with(b"\xef\xbb\xbf"));
    assert_eq!(saved["hooks"]["Stop"][0]["commandWindows"], user);
    assert_eq!(
        saved["hooks"]["Stop"][0]["command"],
        command.replacen(&old.to_string(), &report.changes[0].to, 1)
    );
    assert_eq!(std::fs::read(&report.backups[0]).unwrap(), bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&report.backups[0]).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    fx.cleanup();
}

#[test]
fn bounded_strict_reads_and_partial_results() {
    let fx = HookFixture::new("fw-doctor-limits");
    let duplicate = br#"{"hooks":{"Stop":[],"St\u006fp":[]}}"#;
    std::fs::write(&fx.codex_file, duplicate).unwrap();
    std::fs::write(&fx.claude_file, vec![b' '; MAX_HOOK_FILE_BYTES as usize + 1]).unwrap();
    let report = repair_hooks(&files(&fx), &fx.skill, None, true, "part").unwrap();
    assert_eq!(
        (report.files_changed, report.backups.len(), report.errors.len()),
        (2, 2, 2)
    );
    assert!(report.errors.iter().any(|e| e.error.contains("DuplicateKey")));
    assert!(report.errors.iter().any(|e| e.error.contains("too_large")));
    assert_eq!(std::fs::read(&fx.codex_file).unwrap(), duplicate);
    fx.cleanup();
}

#[test]
fn stale_snapshot_is_never_installed() {
    let fx = HookFixture::new("fw-doctor-stale");
    let path = &fx.codex_file;
    std::fs::write(path, b"{\"a\":1}").unwrap();
    let original = read_bytes(path).unwrap().unwrap();
    let parent = path.parent().unwrap();
    let dir = storage::open_verified_dir_nofollow(parent).unwrap();
    let backup = "hooks.json.bak-stale";
    let result = dir.backup_and_replace(path, backup, &original, b"{}", || {
        assert!(parent.join(backup).exists());
        std::fs::write(path, b"{\"a\":2}")?;
        Ok(read_bytes(path).unwrap().unwrap())
    });
    assert!(result.is_err());
    assert!(!parent.join(backup).exists());
    assert_eq!(std::fs::read(path).unwrap(), b"{\"a\":2}");
    fx.cleanup();
}

#[test]
fn provider_scan_surfaces_overflow_and_invalid_roots() {
    let fx = HookFixture::new("fw-doctor-overflow");
    for i in 0..MAX_T3_PROVIDER_HOMES {
        std::fs::create_dir(fx.t3_root.join(i.to_string())).unwrap();
    }
    let report = inspect(&files(&fx), &fx.skill, None);
    assert!(report
        .clients
        .iter()
        .any(|c| c.error.as_deref() == Some("provider home limit exceeded")));
    let files = discover_files(None, &|_| None, std::slice::from_ref(&fx.codex_file));
    assert!(inspect(&files, &fx.skill, None).clients[0].error.is_some());
    fx.cleanup();
}

#[test]
fn windows_style_home_and_quoted_flags() {
    let home = std::path::absolute("my home").unwrap();
    let cmd = r#"call py --config="~\folder one\file" "--other=~/folder two/file""#;
    let found = command_paths(cmd, Some(&home));
    assert_eq!(found[0].1, home.join("folder one/file"));
    assert_eq!(found[1].1, home.join("folder two/file"));
}

#[cfg(unix)]
#[test]
fn linked_ancestors_and_dangling_leaves_are_broken() {
    use std::os::unix::fs::symlink;
    let fx = HookFixture::new("fw-doctor-links");
    let linked = fx.home.join("link");
    symlink(fx.codex_file.parent().unwrap(), &linked).unwrap();
    assert!(read_bytes(&linked.join("hooks.json")).is_err());
    std::fs::create_dir(fx.codex_file.parent().unwrap().join("nested")).unwrap();
    assert!(storage::open_verified_dir_nofollow(&linked.join("nested")).is_err());
    std::fs::remove_file(&fx.codex_file).unwrap();
    symlink(fx.home.join("missing"), &fx.codex_file).unwrap();
    let report = inspect(&files(&fx), &fx.skill, None);
    assert!(report.clients[1].exists && report.clients[1].error.is_some());
    fx.cleanup();
}

#[cfg(windows)]
#[test]
fn windows_adapter_comparison_ignores_ascii_case_and_slash_style() {
    let fx = HookFixture::new("fw-doctor-case");
    let command = format!(
        r#"call "C:\Program Files\Python\python.exe" -I "{}" --module guard_commands"#,
        norm(&fx.dead_codex.display().to_string()).to_ascii_uppercase()
    );
    let token = paths::tokens(&command, None).pop().unwrap();
    let installed = token.replacement(&command, &fx.skill).unwrap();
    assert!(installed.ends_with("/hooks-pack/adapters/codex.py"));
    assert!(classify(Path::new(&installed.to_ascii_uppercase()), &fx.skill).is_empty());
    fx.cleanup();
}
