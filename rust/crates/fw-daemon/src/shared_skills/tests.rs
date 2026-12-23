use super::*;
use crate::{
    storage::tests::{TempDir, create_dir_redirect, remove_dir_redirect},
    t3_provider::PrivateHome,
};
use std::fs;

fn put(path: &Path, data: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn pref(name: &str) -> Value {
    json!({"id": name, "name":name,"path":format!(".agents/skills/{name}/SKILL.md"),
        "triggerDescription":"Run checks","enabled":true})
}

fn install(root: &Path, name: &str, body: &str) {
    put(
        &root.join(name).join("SKILL.md"),
        &format!("---\nname: {name}\ndescription: Check releases\n---\n{body}\n"),
    );
}

#[test]
fn discovery_prefers_shared_aliases_and_labels_all_sources() {
    let temp = TempDir::new("skill-discovery");
    let home = temp.path();
    let dirs = runtime::paths::default_skills_dirs_from_home(Some(home), &home.join("fw"));
    for (i, dir) in dirs.iter().enumerate() {
        install(dir, &format!("entry-{i}"), "Read docs");
        install(dir, "release", &format!("copy {i}"));
    }
    put(&dirs[0].join("RELEASE/SKILL.md"), "# Shared heading");
    let items = catalog(&dirs, None, true);
    assert_eq!(items.len(), 8);
    for (i, source) in [
        "Shared", "Shared", "Shared", "Claude", "Codex", "Gemini", "Gemini",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(items[i]["source"], *source);
        assert_eq!(items[i]["enabled"], false);
    }
    assert_eq!(items[7]["root"], "Documents/.agents/skills");
    assert_eq!(items[7]["desc"], "Shared heading");
}

#[test]
fn private_homes_receive_enabled_skills_only_and_claude_excludes_ml_everywhere() {
    let temp = TempDir::new("shared-skill-homes");
    let home = temp.path();
    let local = home.join("fw");
    let state = local.join("daemon/staging");
    let src = home.join(".codex/skills");
    install(&src, "release", "Check releases");
    install(
        &home.join("Documents/.agents/skills"),
        "release",
        "Preferred",
    );
    install(
        &local.join(".agents/skills"),
        "custom-root",
        "From local root",
    );
    for name in [
        "paused",
        "unlisted",
        "notes",
        "model-routing",
        "review",
        "helper",
    ] {
        install(&src, name, "Read the docs");
    }
    put(&src.join("notes/references/guide.md"), "Qwen4 on Colab");
    put(&src.join("review/scripts/embedding.py"), "print(1)");
    put(&src.join("helper/scripts/check.py"), "print(2)");
    put(&src.join("helper/scripts/__init__.py"), "print(3)");
    put(&src.join("helper/scripts/_util.PY"), "print(4)");
    put(&src.join("helper/guide.MD"), "Guide");
    put(&src.join("helper/.hidden.PY"), "private");
    put(&src.join("helper/.env"), "private");
    put(&src.join("helper/auth.json"), "private");
    let mut paused = pref("paused");
    paused["enabled"] = false.into();
    let config = json!({"skills":[pref("release"),pref("custom-root"),paused,pref("notes"),
        pref("model-routing"),pref("review"),pref("helper"),pref("mine"),pref("search")],
        "instructions":{"mine":"Compare releases","search":"Use RAG"}});
    put(&state.join("skills.json"), &config.to_string());
    for phase in ["default", "off", "corrupt"] {
        if phase == "off" {
            crate::toggles::ToggleStore::new(&state).apply_patch(&serde_json::from_value(json!({
                "safety_guardrails":{"claude_ml_context_isolation":false}
            })).unwrap(), 1).unwrap();
        } else if phase == "corrupt" {
            put(&state.join(crate::toggles::TOGGLES_FILE_NAME), "{");
        }
        let settings = load(&state.join("skills.json")).unwrap();
        let items = catalog(std::slice::from_ref(&src), settings.as_ref(), crate::toggles::ml_isolation_enabled(&state));
        let skill = items.iter().find(|s| s["name"] == "notes").unwrap();
        assert_eq!(skill["providers"].as_array().unwrap().contains(&json!("Claude")), phase == "off");
        let guard = PrivateHome::create(home, "claude").unwrap();
        stage(home, &state, "claude", guard.path()).unwrap();
        assert_eq!(guard.path().join(".claude/skills/notes/SKILL.md").exists(), phase == "off");
    }
    for (provider, native) in [
        ("codex", ".codex/skills"),
        ("gemini", ".gemini/config/skills"),
        ("claude", ".claude/skills"),
    ] {
        let guard = PrivateHome::create(home, provider).unwrap();
        stage(home, &state, provider, guard.path()).unwrap();
        let mut paths = vec![native, ".agents/skills"];
        if provider == "gemini" {
            paths.push(".gemini/skills");
        } else {
            paths.push("skills");
        }
        for path in paths {
            let base = guard.path().join(path);
            assert!(
                fs::read_to_string(base.join("release/SKILL.md"))
                    .unwrap()
                    .contains("Preferred")
            );
            assert!(
                fs::read_to_string(base.join("mine/SKILL.md"))
                    .unwrap()
                    .contains("Compare releases")
            );
            assert!(base.join("custom-root/SKILL.md").exists());
            assert!(base.join("helper/scripts/check.py").exists());
            assert!(base.join("helper/scripts/__init__.py").exists());
            assert!(base.join("helper/scripts/_util.PY").exists());
            assert!(base.join("helper/guide.MD").exists());
            assert!(!base.join("helper/.hidden.PY").exists());
            for name in ["paused", "unlisted", "helper/.env", "helper/auth.json"] {
                assert!(!base.join(name).exists());
            }
            for name in ["notes", "model-routing", "review", "search"] {
                assert_eq!(
                    base.join(name).exists(),
                    provider != "claude",
                    "{provider} {path} {name}"
                );
            }
        }
    }
}

#[test]
fn no_follow_no_traversal_and_no_partial_copy_on_rejection() {
    let temp = TempDir::new("skills-fail-closed");
    let home = temp.path();
    let state = home.join("fw/daemon");
    let root = home.join(".agents").join("skills");
    let outside = home.join("outside");
    install(&outside, "foreign", "Never copy");
    let mut prefs = Vec::new();
    for name in ["linked", "credentials", "large", "many", "hard", "primary"] {
        install(&root, name, "Test");
        prefs.push(pref(name));
    }
    let link: PathBuf = root
        .join("linked")
        .join("references")
        .components()
        .collect();
    create_dir_redirect(&link, &outside).unwrap();
    put(&root.join("credentials/guide.txt"), "password=synthetic");
    put(&root.join("primary/SKILL.md"), "# Test\npassword=synthetic");
    put(
        &root.join("large/guide.md"),
        &"x".repeat(fw_core::skills_guard::MAX_SCAN_BYTES + 1),
    );
    for i in 0..fw_core::skills_guard::MAX_SKILL_SCAN_FILES {
        put(&root.join(format!("many/file-{i}.md")), "text");
    }
    fs::hard_link(outside.join("foreign/SKILL.md"), root.join("hard/file.md")).unwrap();
    put(
        &state.join("skills.json"),
        &json!({"skills":prefs}).to_string(),
    );
    let guard = PrivateHome::create(home, "codex").unwrap();
    let result = stage(home, &state, "codex", guard.path());
    remove_dir_redirect(&link);
    result.unwrap();
    assert!(!guard.path().join(".agents").exists());
    assert!(!guard.path().join("skills").exists());
    assert!(workspace::discover(&[home.join("outside/../.agents/skills")]).is_empty());
    for name in ["../foreign", "aux", "sub/dir", "C:drive"] {
        assert!(parse(json!({"skills":[pref(name)]}).to_string().as_bytes()).is_none());
    }
}

#[test]
fn custom_bodies_must_be_safe_and_bound_to_an_existing_id() {
    for bodies in [
        json!({"missing":"Read"}),
        json!({"note":" "}),
        json!({"note":"[bad](../bad)"}),
        json!({"note":"password=synthetic"}),
        json!({"note":"x".repeat(workspace::MAX_SKILL_MD_BYTES)}),
    ] {
        assert!(
            parse(
                json!({"skills":[pref("note")],"instructions":bodies})
                    .to_string()
                    .as_bytes()
            )
            .is_none()
        );
    }
}
