use super::*;

fn scope(paths: &[&str]) -> Vec<String> {
    normalize(&paths.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()).unwrap()
}

fn overlap(a: &[String], b: &[String]) -> bool {
    !find_conflicts_with_policy(a, b, ConflictPolicy::trusted_policy()).is_empty()
}

#[test]
fn paths_overlap_when_one_contains_the_other() {
    for (a, b, expected) in [
        ("src/a.rs", "src/a.rs", true),
        ("src", "./src/a.rs", true),
        ("SRC\\A.rs", "src/a.rs", true),
        ("src/*.rs", "src/http/mod.rs", true),
        ("**/*.md", "src/a.rs", true),
        (".", "src/a.rs", true),
        ("src/a", "src/ab", false),
        ("src/a.rs", "src/b.rs", false),
    ] {
        assert_eq!(overlap(&scope(&[a]), &scope(&[b])), expected, "{a} {b}");
        assert_eq!(overlap(&scope(&[b]), &scope(&[a])), expected, "{b} {a}");
    }
    assert!(!overlap(&[], &scope(&["src"])));
    assert_eq!(scope(&["src/", "./src", "src"]), ["src"]);
    for bad in ["", "/etc", "C:\\x", "../x", "a/../b", "a\nb"] {
        assert_eq!(normalize(&[bad.into()]), Err(Error::Invalid), "{bad:?}");
    }
    assert_eq!(normalize(&vec!["a".into(); MAX_PATHS + 1]), Err(Error::Invalid));
}

#[test]
fn trusted_policy_validates_schema_blocks_traversal_and_enforces_hard_source_precedence() {
    let policy = ConflictPolicy::trusted_policy();
    assert_eq!(policy.version, 1);
    assert_eq!(
        ConflictPolicy::from_json_str(r#"{"version": 2}"#),
        Err("unsupported_policy_version")
    );
    for generated in [
        "docs/ARCHITECTURE_MAP.md", "docs/FEATURE_CATALOG.md", "docs/openapi.v1.json",
        "desktop/src/generated/v1-contract.ts", "mobile/src/generated/v1-client.ts",
        "web/assets/generated/v1-routes.js",
    ] {
        assert_eq!(policy.classify(generated), PathClass::GeneratedArtifact, "{generated}");
    }
    for hub in [
        "rust/Cargo.toml", "rust/Cargo.lock", "rust/crates/fw-daemon/src/lib.rs",
        "rust/crates/fw-core/src/lib.rs", "rust/crates/fw-contract/src/lib.rs",
    ] {
        assert_eq!(policy.classify(hub), PathClass::ImplicitHubLock, "{hub}");
    }
    for traversal in [
        "../docs/ARCHITECTURE_MAP.md", "docs/sub/../ARCHITECTURE_MAP.md",
        "desktop/src/generated/../App.tsx",
    ] {
        assert_eq!(policy.classify(traversal), PathClass::HardSource, "{traversal}");
    }
    let override_json = concat!(
        r#"{"version":1,"default_class":"hard_source","#,
        r#""generated_artifacts":["desktop/src/generated/**"],"#,
        r#""hard_source":["desktop/src/generated/manual.ts"]}"#
    );
    let override_policy = ConflictPolicy::from_json_str(override_json).unwrap();
    assert_eq!(override_policy.classify("desktop/src/generated/manual.ts"), PathClass::HardSource);
    assert_eq!(
        override_policy.classify("desktop/src/generated/auto.ts"),
        PathClass::GeneratedArtifact
    );
}

#[test]
fn fail_closed_on_truncation_empty_exit_one_unc_paths_and_bad_refs() {
    let policy = ConflictPolicy::trusted_policy();
    let oid = "a".repeat(FULL_SHA_LEN);
    let huge = vec![b'x'; MAX_MERGE_TREE_STDOUT_BYTES + 128];
    let (buf, truncated) = read_bounded(huge.as_slice(), MAX_MERGE_TREE_STDOUT_BYTES).unwrap();
    assert_eq!(buf.len(), MAX_MERGE_TREE_STDOUT_BYTES);
    assert!(truncated);
    assert_eq!(
        parse_merge_tree_output(Some(1), &buf, true, b"", policy),
        Err(MergeProbeError::OutputTruncated)
    );
    let empty_conflict = format!("{oid}\0\0");
    assert_eq!(
        parse_merge_tree_output(Some(1), empty_conflict.as_bytes(), false, b"", policy),
        Err(MergeProbeError::EmptyConflictOutput)
    );
    for unc in [r"\\server\share\repo", "//server/share/repo"] {
        assert_eq!(validate_checkout_path(Path::new(unc)), Err(MergeProbeError::InvalidRepo));
    }
    assert_eq!(validate_git_ref("feat/fix#42+hotfix@v2"), Ok("feat/fix#42+hotfix@v2"));
    for bad in ["--upload-pack=bad", "a..b", "a@{0}", "a;rm", "@", "ref.lock"] {
        assert_eq!(validate_git_ref(bad), Err(MergeProbeError::InvalidRef), "{bad}");
    }
}

#[test]
fn probe_inputs_match_git_without_launching_it() {
    use crate::worktrees::tests::{TempGitFixture, run_test_git as git};
    let f = TempGitFixture::new("scope-hot");
    git(&f.repo, &["worktree", "add", "-b", "topic", "../linked"]);
    let linked = f.base.join("linked");
    git(&linked, &["commit", "--allow-empty", "-m", "linked"]);
    let check = |root: &Path, spawns| {
        let expected = git(root, &["rev-parse", "--path-format=absolute", "--git-common-dir",
            "main^{commit}", "HEAD^{commit}", "refs/heads/topic^{commit}"]);
        let lines: Vec<_> = expected.lines().collect();
        PROBE_SPAWNS.with(|n| n.set(0));
        let (objects, base, a, b) = resolve_probe_inputs(root, "main", "HEAD", "refs/heads/topic",
            Instant::now() + Duration::from_secs(6)).unwrap();
        assert_eq!(objects.canonicalize().unwrap(), Path::new(lines[0]).join("objects").canonicalize().unwrap());
        assert_eq!([base, a, b], lines[1..]);
        assert_eq!(PROBE_SPAWNS.with(std::cell::Cell::get), spawns, "{root:?}");
    };
    check(&f.repo, 0);
    check(&linked, 0);
    git(&f.repo, &["pack-refs", "--all", "--prune"]);
    check(&linked, 0);
    git(&linked, &["checkout", "--detach"]);
    check(&linked, 0);
    git(&f.repo, &["config", "include.path", "optional-config"]);
    check(&f.repo, 1);
    assert_eq!(resolve_probe_inputs(&f.repo, "main", "HEAD", "topic", Instant::now()),
               Err(MergeProbeError::GitTimedOut));
}
