//! Contract tests for the single-root repo-scoped skill index:
//! <= 120c summaries, <= 3,800 B global / <= 1,400 B worker byte caps,
//! zero duplicate listings across roots, and 100% exact tool/skill & mandatory
//! trigger recall.
use super::index::{
    GLOBAL_INDEX_MAX_BYTES, MAX_SUMMARY_CHARS, SKILL_INDEX_FILE, SkillIndexItem,
    SkillIndexProfile, WORKER_INDEX_MAX_BYTES, canonical_root, extract_repo_scope,
    is_mandatory_trigger, item_from_skill, render_index, repo_skills_dir, summarize_trigger,
};
use super::*;
use crate::{
    storage::tests::{TempDir, create_dir_redirect, remove_dir_redirect},
    t3_provider::PrivateHome,
};
use std::{collections::HashSet, fs};

fn put(path: &Path, data: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn install_with_desc(root: &Path, name: &str, desc: &str, body: &str) {
    put(
        &root.join(name).join("SKILL.md"),
        &format!("---\nname: {name}\ndescription: {desc}\n---\n{body}\n"),
    );
}

fn pref_with_desc(name: &str, desc: &str) -> Value {
    json!({
        "id": name,
        "name": name,
        "path": format!(".agents/skills/{name}/SKILL.md"),
        "triggerDescription": desc,
        "enabled": true,
    })
}

#[test]
fn summaries_enforce_120_char_cap_and_preserve_exact_tools_and_triggers() {
    let long_desc = concat!(
        "Run comprehensive multi-stage verification across repository targets, ",
        "checking formatting, lint rules, lockfiles, and release artifacts before ",
        "reporting completion; MUST invoke `tools/verify.py` and ",
        "`fleet-watch doctor --json` on every candidate release."
    );
    let summary = summarize_trigger("release-gate", long_desc, MAX_SUMMARY_CHARS);
    assert!(
        summary.chars().count() <= MAX_SUMMARY_CHARS,
        "len={} summary={summary:?}",
        summary.chars().count()
    );
    assert!(summary.contains("`tools/verify.py`"), "{summary}");
    assert!(summary.contains("`fleet-watch doctor --json`"), "{summary}");
    assert!(is_mandatory_trigger("release-gate", long_desc));

    // Multibyte UTF-8 truncation stays within 120 chars and preserves exact tool tokens.
    let unicode_desc = format!("{} `check_gate`", "🚀 ".repeat(60));
    let unicode_summary = summarize_trigger("unicode-skill", &unicode_desc, MAX_SUMMARY_CHARS);
    assert!(unicode_summary.chars().count() <= MAX_SUMMARY_CHARS);
    assert!(unicode_summary.contains("`check_gate`"), "{unicode_summary}");

    // Secret-bearing descriptions are redacted fail-closed within the 120-char cap.
    let secret_desc = "Run `check_gate` with bearer=ghp_1234567890abcdef1234567890abcdef123456";
    let redacted = summarize_trigger("secret-skill", secret_desc, MAX_SUMMARY_CHARS);
    assert!(redacted.chars().count() <= MAX_SUMMARY_CHARS);
    assert!(!redacted.contains("ghp_1234567890abcdef"));

    // Empty descriptions get a concise exact-name fallback.
    let empty = summarize_trigger("audit-check", "   \n\t ", MAX_SUMMARY_CHARS);
    assert_eq!(empty, "Invoke `audit-check`");
    assert!(empty.chars().count() <= MAX_SUMMARY_CHARS);
}

#[test]
fn global_and_worker_indexes_stay_within_byte_caps_with_100pct_mandatory_recall() {
    let mandatory_specs = [
        (
            "estop-guard",
            "MANDATORY: halt immediately via `estop_halt` on overload or safety trigger.",
        ),
        (
            "grant-verify",
            "ALWAYS verify standing grants SHA-256 via `verify_grants` before acting.",
        ),
        (
            "merge-gate",
            "MUST run `verify_merge --dry-run` before merging any PR into protected branches.",
        ),
        (
            "secret-scrub",
            "NEVER emit raw credentials; run `scrub_secrets` on outbound text.",
        ),
        (
            "blind-review",
            "REQUIRED: run `blind_review` pre-flight check before approving high-risk PRs.",
        ),
    ];

    let mut items: Vec<SkillIndexItem> = mandatory_specs
        .iter()
        .map(|(name, desc)| item_from_skill(name, desc, None))
        .collect();

    // Add 80 verbose non-mandatory skills (~14 KB raw) plus duplicates across roots.
    for i in 0..80 {
        let name = format!("ops-helper-{i:02}");
        let desc = format!(
            concat!(
                "Operational helper #{i} for routine codebase exploration, ",
                "formatting notes, and checklist templates using ",
                "`helper_cmd_{i:02}` with extra commentary to exceed ",
                "single-line budgets."
            ),
            i = i
        );
        items.push(item_from_skill(&name, &desc, None));
        // Duplicate copy from another root must be deduplicated cleanly.
        items.push(item_from_skill(&name, &desc, None));
    }

    let global = render_index(&items, "skills", SkillIndexProfile::Global, None, 2);
    let worker = render_index(&items, "skills", SkillIndexProfile::Worker, None, 2);

    assert!(
        global.bytes <= GLOBAL_INDEX_MAX_BYTES,
        "global bytes {} > {}",
        global.bytes,
        GLOBAL_INDEX_MAX_BYTES
    );
    assert!(
        worker.bytes <= WORKER_INDEX_MAX_BYTES,
        "worker bytes {} > {}",
        worker.bytes,
        WORKER_INDEX_MAX_BYTES
    );
    assert_eq!(global.bytes, global.markdown.len());
    assert_eq!(worker.bytes, worker.markdown.len());
    assert!(global.max_summary_chars <= MAX_SUMMARY_CHARS);
    assert!(worker.max_summary_chars <= MAX_SUMMARY_CHARS);
    assert!(global.bytes > worker.bytes);
    assert!(global.omitted > 0);
    assert!(worker.omitted > global.omitted);

    // Zero duplicate skill entries in either rendered index.
    let global_set: HashSet<&str> = global.included.iter().map(String::as_str).collect();
    let worker_set: HashSet<&str> = worker.included.iter().map(String::as_str).collect();
    assert_eq!(global_set.len(), global.included.len());
    assert_eq!(worker_set.len(), worker.included.len());

    // 100% exact mandatory skill & trigger recall in both global and worker profiles.
    assert_eq!(global.mandatory_count, mandatory_specs.len());
    assert_eq!(global.mandatory_included, mandatory_specs.len());
    assert_eq!(worker.mandatory_count, mandatory_specs.len());
    assert_eq!(worker.mandatory_included, mandatory_specs.len());
    for (name, _) in mandatory_specs {
        assert!(
            global.markdown.contains(&format!("- `{name}` [mandatory]")),
            "missing mandatory skill {name} in global index"
        );
        assert!(
            worker.markdown.contains(&format!("- `{name}` [mandatory]")),
            "missing mandatory skill {name} in worker index"
        );
    }
}

#[test]
fn repo_scoping_includes_matching_repo_and_excludes_unrelated_repos() {
    assert_eq!(extract_repo_scope("[repo:orbis] Check daemon"), Some("orbis".into()));
    assert_eq!(extract_repo_scope("Use for repo:other-app builds"), Some("other-app".into()));
    assert_eq!(extract_repo_scope("General skill"), None);

    let items = vec![
        item_from_skill("global-gate", "MUST run `gate_check`", None),
        item_from_skill("orbis-lint", "[repo:orbis] Run `orbis_lint` checks", Some("orbis")),
        item_from_skill("other-deploy", "[repo:other-app] Deploy other app", None),
    ];

    let scoped = render_index(&items, "skills", SkillIndexProfile::Worker, Some("orbis"), 2);
    assert!(scoped.bytes <= WORKER_INDEX_MAX_BYTES);
    assert_eq!(scoped.repo.as_deref(), Some("orbis"));
    assert!(scoped.included.contains(&"global-gate".to_owned()));
    assert!(scoped.included.contains(&"orbis-lint".to_owned()));
    assert!(!scoped.included.contains(&"other-deploy".to_owned()));
    assert!(!scoped.markdown.contains("other-deploy"));
}

#[test]
fn stage_scoped_writes_single_canonical_root_with_repo_skills_and_rejects_symlinks() {
    let temp = TempDir::new("skills-single-root-repo");
    let home = temp.path();
    let local = home.join("fw");
    let state = local.join("daemon");
    let repo = home.join("workspace/demo-repo");
    let repo_skills = repo.join(".agents/skills");

    // Same skill installed in multiple user roots must appear once in a single staged root.
    let dirs = runtime::paths::default_skills_dirs_from_home(Some(home), &local);
    for dir in &dirs {
        install_with_desc(
            dir,
            "shared-check",
            "MUST run `shared_check` before merging changes.",
            "Run shared check.",
        );
    }
    install_with_desc(
        &repo_skills,
        "repo-only",
        "Run `repo_only_tool` inside demo-repo.",
        "Run repo-only check.",
    );
    install_with_desc(
        &dirs[0],
        "foreign-repo",
        "[repo:other-repo] Run tool for other repo.",
        "Run foreign tool.",
    );

    let mut scan_dirs = vec![repo_skills.clone()];
    scan_dirs.extend(dirs);
    let payload = json!({
        "skills": [
            pref_with_desc("shared-check", "MUST run `shared_check` before merging changes."),
            pref_with_desc("repo-only", "Run `repo_only_tool` inside demo-repo."),
            pref_with_desc("foreign-repo", "[repo:other-repo] Run tool for other repo."),
        ]
    });
    let mut settings = parse_for_put(payload.to_string().as_bytes()).unwrap();
    verify_before_save(&scan_dirs, &mut settings, None).unwrap();
    save(&state, &settings).unwrap();

    for (provider, expected_root, shadow_roots) in [
        ("codex", "skills", [".agents/skills", ".codex/skills"]),
        ("claude", "skills", [".agents/skills", ".claude/skills"]),
        ("gemini", ".gemini/skills", [".agents/skills", ".gemini/config/skills"]),
        ("agy", ".gemini/skills", [".agents/skills", ".gemini/config/skills"]),
    ] {
        assert_eq!(canonical_root(provider), Some(expected_root));
        let guard = PrivateHome::create(home, provider).unwrap();
        let rendered = stage_scoped(
            home,
            &state,
            provider,
            guard.path(),
            Some(&repo),
            SkillIndexProfile::Worker,
        )
        .unwrap()
        .expect("worker index emitted");
        assert!(rendered.bytes <= WORKER_INDEX_MAX_BYTES);
        assert_eq!(rendered.repo.as_deref(), Some("demo-repo"));
        assert_eq!(rendered.included, vec!["shared-check", "repo-only"]);
        assert_eq!(rendered.duplicate_roots_suppressed, 2);

        let root_dir = guard.path().join(expected_root);
        assert!(root_dir.join("shared-check/SKILL.md").is_file());
        assert!(root_dir.join("repo-only/SKILL.md").is_file());
        assert!(!root_dir.join("foreign-repo").exists());
        let index_text = fs::read_to_string(root_dir.join(SKILL_INDEX_FILE)).unwrap();
        assert_eq!(index_text, rendered.markdown);
        assert_eq!(index_text.matches("`shared-check`").count(), 1);
        assert_eq!(index_text.matches("`repo-only`").count(), 1);

        for shadow in shadow_roots {
            assert!(
                !guard.path().join(shadow).exists(),
                "{provider} must not populate duplicate root {shadow}"
            );
        }
    }

    // Fail-closed: traversal and symlinked repo skill directories are rejected.
    assert!(repo_skills_dir(Path::new("../escape")).is_none());
    let outside = home.join("outside-skills");
    fs::create_dir_all(&outside).unwrap();
    let link_repo = home.join("link-repo");
    fs::create_dir_all(link_repo.join(".agents")).unwrap();
    let link_path: PathBuf = link_repo.join(".agents/skills").components().collect();
    create_dir_redirect(&link_path, &outside).unwrap();
    let resolved = repo_skills_dir(&link_repo);
    remove_dir_redirect(&link_path);
    assert!(resolved.is_none());
}
