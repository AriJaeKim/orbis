use super::*;
use crate::doctor_repair::repair_hooks;
use serde_json::json;

#[path = "doctor_fixture.rs"]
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
    assert_eq!(paths, vec![
        (abs.display().to_string(), abs.clone()),
        ("~/.fleet-watch".to_owned(), home.join(".fleet-watch")),
    ]);
    assert_eq!(command_paths("~/x", None), vec![]);
    let single = format!("py '{}'", abs.display());
    assert_eq!(command_paths(&single, None)[0].1, abs);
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
    assert!(agy.contains(&(Some("fleet-watch:x".into()), "PreInvocation".into(), "command", "g".into())));
    assert!(agy.contains(&(Some("fleet-watch:x".into()), "PreToolUse".into(), "command", "n".into())));
    for_each_command(&mut doc, Client::Codex, &mut |_, cmd| cmd.push('!'));
    assert_eq!(doc["hooks"]["Stop"][1]["hooks"][0]["commandWindows"], "w!");
    assert_eq!(doc["fleet-watch:x"]["PreInvocation"][0]["command"], "g", "codex ignores groups");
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
    let found: Vec<(String, String, Issue)> =
        report.findings.iter().map(|f| (norm(&f.file), norm(&f.path), f.issue)).collect();
    let has = |file: &Path, path: &Path, issue| found.contains(&(norm(&file.display().to_string()), norm(&path.display().to_string()), issue));
    for file in [&fx.gemini_file, &fx.t3_file] {
        assert!(has(file, &fx.dead_gemini, Issue::Missing));
        assert!(has(file, &fx.dead_gemini, Issue::EphemeralWorktree));
    }
    assert!(has(&fx.codex_file, &fx.dead_codex, Issue::Missing));
    assert!(has(&fx.codex_file, &fx.ephemeral_lane, Issue::EphemeralWorktree));
    assert!(!has(&fx.codex_file, &fx.ephemeral_lane, Issue::Missing), "the lane script exists");
    assert!(has(&fx.claude_file, &fx.dead_shim, Issue::Missing));
    let windows = report.findings.iter().filter(|f| f.loc.field == "commandWindows").count();
    assert_eq!(windows, 3, "commandWindows: dead guard (missing + ephemeral) and ephemeral lane");
    let groups: Vec<_> = report.findings.iter().filter_map(|f| f.loc.group.as_deref()).collect();
    assert!(groups.contains(&"fleet-watch:guard_protected_branches"), "nested Antigravity hooks");
    assert!(report.findings.iter().any(|f| f.loc.event == PRE_INVOCATION_EVENT));
    assert!(report.findings.iter().all(|f| f.repair_target.is_some()), "every planted path has a canonical copy");
    assert!(report.advisories.iter().any(|a| norm(&a.path) == norm(&fx.user_hook.display().to_string())));
    for planted in fx.planted() {
        assert!(found.iter().any(|(_, path, _)| *path == norm(&planted)), "{planted} not flagged");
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
        assert_eq!(&std::fs::read(&backup).unwrap(), original, "backup holds the original bytes");
    }
    assert!(applied.health.findings.is_empty(), "{:#?}", applied.health.findings);
    assert!(applied.health.ok);
    assert_eq!(applied.health.status, Health::Healthy);
    assert_eq!(applied.health.commands_checked, dry.health.commands_checked);

    let codex: Value = serde_json::from_slice(&std::fs::read(&fx.codex_file).unwrap()).unwrap();
    let pre = &codex["hooks"]["PreToolUse"];
    assert_eq!(pre[0]["hooks"][0]["command"], fx.user_command.as_str(), "unrelated hook kept verbatim");
    assert_eq!(pre[0]["matcher"], "Bash");
    let guard = pre[1]["hooks"][0]["command"].as_str().unwrap();
    assert!(guard.contains(&norm(&fx.skill.join("hooks").join("codex.py").display().to_string())), "{guard}");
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
    assert!(again.changes.is_empty() && again.backups.is_empty(), "repair is idempotent");
    fx.cleanup();
}

#[test]
fn repair_refuses_without_a_canonical_copy_and_rejects_bad_stamps() {
    let fx = HookFixture::new("fw-hooks-repair-missing-copy");
    std::fs::remove_file(fx.skill.join("hooks").join("codex.py")).unwrap();
    let files = files(&fx);
    let before = std::fs::read(&fx.codex_file).unwrap();
    let report = repair_hooks(&files, &fx.skill, Some(&fx.home), true, "s1").unwrap();
    assert!(report.unrepairable.iter().any(|u| u.reason == "no_canonical_copy" && norm(&u.path) == norm(&fx.dead_codex.display().to_string())));
    assert!(!report.health.ok, "the dead codex adapter remains reported");
    let codex: Value = serde_json::from_slice(&std::fs::read(&fx.codex_file).unwrap()).unwrap();
    let guard = codex["hooks"]["PreToolUse"][1]["hooks"][0]["command"].as_str().unwrap();
    assert!(guard.contains("cuw-wt"), "an unfixable path is left alone");
    assert_ne!(before, std::fs::read(&fx.codex_file).unwrap(), "the lane path in the same file is still fixed");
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
    assert_eq!((codex.status, codex.error.as_deref()), (Health::Broken, Some("expected a JSON object")));
    let empty = inspect(&[], &fx.skill, None);
    assert!(empty.ok && empty.status == Health::Healthy && empty.commands_checked == 0);
    fx.cleanup();
}
