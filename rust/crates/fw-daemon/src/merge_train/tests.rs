//! Whole-train behaviour over real Git repositories, up to the HTTP routes.

use super::{
    test_repo::{TempDir, commit_branch_change, init_base_repo, run_git},
    *,
};
use crate::{
    http::{BearerToken, Response, Snapshot, route_with_services},
    pr_watch::{PrWatcher, tests::FakeGh},
    runner::{SessionService, StubAgentRunner},
    threads::ThreadStore,
    worktrees::WorktreeService,
};
use fw_contract::merge_train::{TrainBuildStatus, TrainDropReason, TrainSlice};
use serde_json::{Value, json};
use std::sync::Arc;

const ARCHITECTURE_MAP: &str = "docs/ARCHITECTURE_MAP.md";
const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const LEFTOVER_MARKERS: &str = "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> other\n";
/// PRs 3 and 5 both rewrite the same generated line. PR 4 ships conflict markers.
const TRAIN: std::ops::RangeInclusive<u64> = 1..=6;
const GENERATED_PRS: [u64; 2] = [3, 5];
const BAD_PR: u64 = 4;

fn slice(pr_number: u64, head_sha: String) -> TrainSlice {
    TrainSlice {
        pr_number,
        pr_url: format!("https://github.com/example/orbis/pull/{pr_number}"),
        head_sha,
        title: format!("PR #{pr_number}"),
        priority: u32::try_from(pr_number).unwrap(),
    }
}

fn numbers(slices: &[TrainSlice]) -> Vec<u64> {
    slices.iter().map(|slice| slice.pr_number).collect()
}

/// Base commit and candidates of the six-PR train.
fn six_pr_train(dir: &Path) -> (String, Vec<TrainSlice>) {
    let root = init_base_repo(dir);
    let base = commit_branch_change(dir, &root, "dev", ARCHITECTURE_MAP, "modules: 1\n");
    let candidates = TRAIN
        .map(|pr| {
            let branch = format!("pr-{pr}");
            let content = if pr == BAD_PR { LEFTOVER_MARKERS } else { "ok\n" };
            let file = format!("slice_{pr}.txt");
            let mut head = commit_branch_change(dir, &base, &branch, &file, content);
            if GENERATED_PRS.contains(&pr) {
                let map = format!("modules: {pr}0\n");
                head = commit_branch_change(dir, &head, &branch, ARCHITECTURE_MAP, &map);
            }
            slice(pr, head)
        })
        .collect();
    (base, candidates)
}

fn marker_check(repo: &Path, base: &str, commit: &str) -> Result<(), CheckFailure> {
    match SystemGitMergeTree::default().conflict_markers(repo, base, commit) {
        Ok(None) => Ok(()),
        Ok(Some(found)) => Err(CheckFailure::Failed(found)),
        Err(err) => Err(CheckFailure::Infrastructure(err)),
    }
}

#[test]
fn six_pr_train_drops_only_the_bad_slice_and_regenerates_the_shared_document_once() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    let (base, candidates) = six_pr_train(repo);
    let git = SystemGitMergeTree::default();

    let report = plan_train(repo, &base, &candidates, &git).unwrap();
    assert_eq!(numbers(&report.plan.ordered_slices), vec![1, 2, 3, 4, 5, 6]);
    assert!(report.plan.dropped.is_empty(), "{:?}", report.plan.dropped);
    assert!(report.plan.pairwise_conflicts.is_empty());
    // The only shared path has a generator, so none of the 15 pairs costs a merge probe.
    assert_eq!((report.pair_probes_run, report.pair_probes_skipped), (0, 15));

    let build =
        build_rollup(repo, &report.plan, &git, |commit, _| marker_check(repo, &base, commit))
            .unwrap();
    let outcome = &build.outcome;
    assert_eq!(outcome.status, TrainBuildStatus::Passed);
    assert_eq!(numbers(&outcome.included_slices), vec![1, 2, 3, 5, 6]);
    assert_eq!(outcome.dropped_slices.len(), 1);
    assert_eq!(outcome.dropped_slices[0].slice.pr_number, BAD_PR);
    let TrainDropReason::CheckFailed { detail } = &outcome.dropped_slices[0].reason else {
        panic!("unexpected reason: {:?}", outcome.dropped_slices[0].reason);
    };
    assert!(detail.starts_with("slice_4.txt:1:"), "{detail}");
    assert_eq!(outcome.bisect_rounds, 1);

    // One pass of one generator settles the shared document.
    assert_eq!(build.regenerate, report.regenerate);
    assert_eq!(build.regenerate.len(), 1);
    assert_eq!(build.regenerate[0].paths, vec![ARCHITECTURE_MAP]);
    assert!(build.regenerate[0].command.contains("generate_architecture_map.py"));

    // The combined tree holds every kept slice and no marker, and nothing local moved.
    let commit = outcome.rollup_commit_sha.as_deref().unwrap();
    let files = run_git(repo, &["ls-tree", "-r", "--name-only", commit]);
    for pr in TRAIN {
        assert_eq!(files.contains(&format!("slice_{pr}.txt")), pr != BAD_PR, "{pr}");
    }
    let map = run_git(repo, &["show", &format!("{commit}:{ARCHITECTURE_MAP}")]);
    assert_eq!(map, "modules: 30");
    assert_eq!(run_git(repo, &["rev-parse", "HEAD"]), base);
    assert!(run_git(repo, &["status", "--porcelain"]).is_empty());
}

#[test]
fn a_slice_that_only_fails_next_to_another_is_dropped_with_its_partner_named() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    let base = init_base_repo(repo);
    let candidates: Vec<TrainSlice> = (1..=6)
        .map(|pr| {
            let file = format!("slice_{pr}.txt");
            slice(pr, commit_branch_change(repo, &base, &format!("pr-{pr}"), &file, "ok\n"))
        })
        .collect();
    let git = SystemGitMergeTree::default();
    let plan = plan_train(repo, &base, &candidates, &git).unwrap().plan;

    let outcome = build_rollup(repo, &plan, &git, |_, slices| {
        let has = |pr| slices.iter().any(|slice| slice.pr_number == pr);
        if has(2) && has(5) { Err("two schemas".into()) } else { Ok(()) }
    })
    .unwrap()
    .outcome;

    assert_eq!(outcome.status, TrainBuildStatus::Passed);
    assert_eq!(numbers(&outcome.included_slices), vec![1, 2, 3, 4, 6]);
    assert_eq!(outcome.dropped_slices.len(), 1);
    assert_eq!(outcome.dropped_slices[0].slice.pr_number, 5);
    assert_eq!(
        outcome.dropped_slices[0].reason,
        TrainDropReason::CheckFailed {
            detail: "passes alone, fails together with #2: two schemas".into()
        }
    );
}

#[test]
fn a_check_that_cannot_run_stops_the_build_without_blaming_a_slice() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    let (base, candidates) = six_pr_train(repo);
    let git = SystemGitMergeTree::default();
    let plan = plan_train(repo, &base, &candidates, &git).unwrap().plan;
    let result = build_rollup(repo, &plan, &git, |_, _| {
        Err(CheckFailure::Infrastructure(MergeTrainError::GitTimedOut))
    });
    assert_eq!(result.unwrap_err(), MergeTrainError::GitTimedOut);
}

#[test]
fn a_conflict_outside_generated_files_still_drops_the_slice() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    let root = init_base_repo(repo);
    let base = commit_branch_change(repo, &root, "dev", ARCHITECTURE_MAP, "modules: 1\n");
    let git = SystemGitMergeTree::default();
    let both = |pr: u64| {
        let branch = format!("pr-{pr}");
        let text = format!("pr{pr}\nline2\nline3\n");
        let head = commit_branch_change(repo, &base, &branch, "shared.txt", &text);
        let map = format!("modules: {pr}0\n");
        slice(pr, commit_branch_change(repo, &head, &branch, ARCHITECTURE_MAP, &map))
    };
    let mixed = plan_train(repo, &base, &[both(1), both(2)], &git).unwrap();
    assert_eq!(mixed.conflicting_paths, [ARCHITECTURE_MAP.into(), "shared.txt".into()].into());
    assert_eq!(numbers(&mixed.plan.ordered_slices), vec![1]);
    assert_eq!((mixed.pair_probes_run, mixed.pair_probes_skipped), (1, 0));
    assert!(matches!(
        mixed.plan.dropped[0].reason,
        TrainDropReason::PairwiseConflict { conflicts_with_pr: 1, .. }
    ));
    assert!(mixed.regenerate.is_empty(), "the dropped slice needs no regeneration");

    // Deleting a generated file against an edit has no text to keep, so it stays a conflict.
    // The delete clashes with both edits and goes last, although it has the best priority.
    run_git(repo, &["checkout", "-B", "pr-3", &base]);
    run_git(repo, &["rm", ARCHITECTURE_MAP]);
    run_git(repo, &["commit", "-m", "drop the map"]);
    let deleted = slice(3, run_git(repo, &["rev-parse", "HEAD"]));
    run_git(repo, &["checkout", "dev"]);
    let edited = |pr: u64| {
        let map = format!("modules: {pr}\n");
        slice(pr, commit_branch_change(repo, &base, &format!("pr-{pr}"), ARCHITECTURE_MAP, &map))
    };
    let report = plan_train(repo, &base, &[deleted, edited(4), edited(5)], &git).unwrap();
    assert_eq!(numbers(&report.plan.ordered_slices), vec![4, 5]);
    assert_eq!((report.pair_probes_run, report.pair_probes_skipped), (2, 1));
    assert_eq!(report.plan.dropped[0].slice.pr_number, 3);
    assert!(matches!(
        report.plan.dropped[0].reason,
        TrainDropReason::PairwiseConflict { conflicts_with_pr: 4, .. }
    ));
}

#[test]
fn conflict_marker_check_ignores_whitespace_and_finds_markers() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    let base = init_base_repo(repo);
    let git = SystemGitMergeTree::default();
    let untidy = "trailing  \r\n \tindent\r\n\r\n\r\n";
    let spaces = commit_branch_change(repo, &base, "pr-1", "a.txt", untidy);
    assert_eq!(git.conflict_markers(repo, &base, &spaces), Ok(None));
    let marked = commit_branch_change(repo, &base, "pr-2", "b.txt", LEFTOVER_MARKERS);
    let found = git.conflict_markers(repo, &base, &marked).unwrap().unwrap();
    assert_eq!(found, "b.txt:1: leftover conflict marker");
    // Markers the base already had are not the slice's fault.
    let later = commit_branch_change(repo, &marked, "pr-3", "c.txt", "ok\n");
    assert_eq!(git.conflict_markers(repo, &marked, &later), Ok(None));
    assert!(matches!(
        git.conflict_markers(repo, &base, &"f".repeat(40)),
        Err(MergeTrainError::MissingObject(_))
    ));
}

#[test]
fn conflict_marker_check_fails_closed_when_whitespace_fills_the_output() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    let root = init_base_repo(repo);
    let git = SystemGitMergeTree::default();
    // More than MAX_STDOUT_BYTES of whitespace reports, with a marker after them.
    let flood = "trailing  \n".repeat(MAX_STDOUT_BYTES / 16);
    let content = format!("{flood}{LEFTOVER_MARKERS}");

    // Personal and repository config cannot turn the reports on.
    run_git(repo, &["config", "core.whitespace", "trailing-space,tab-in-indent"]);
    let commit = commit_branch_change(repo, &root, "pr-1", "a.txt", &content);
    let found = git.conflict_markers(repo, &root, &commit).unwrap().unwrap();
    assert!(found.contains(MARKER_FOUND), "{found}");

    // A `whitespace` attribute outranks config, so the marker falls past the read limit.
    let rule = "*.txt whitespace=trailing-space\n";
    let base = commit_branch_change(repo, &root, "dev", ".gitattributes", rule);
    let commit = commit_branch_change(repo, &base, "pr-2", "a.txt", &content);
    assert_eq!(
        git.conflict_markers(repo, &base, &commit),
        Err(MergeTrainError::GitFailed("diff_tree_output_truncated".into()))
    );
}

struct Server {
    sessions: SessionService,
    worktrees: WorktreeService,
    bearer: BearerToken,
}

impl Server {
    fn send(&self, method: &str, path: &str, authorized: bool, body: &Value) -> (u16, Value) {
        let body = body.to_string();
        let auth = if authorized {
            format!("Authorization: Bearer {TOKEN}\r\n")
        } else {
            String::new()
        };
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{auth}\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let empty = json!({});
        let response: Response = route_with_services(
            raw.as_bytes(),
            &Snapshot { status: &empty.clone().into(), providers: &empty },
            Some(&self.sessions),
            Some(&self.worktrees),
            Some(&self.bearer),
            chrono::Utc::now(),
        );
        (response.status, serde_json::from_slice(&response.body).unwrap())
    }

    fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        self.send("POST", path, true, body)
    }
}

fn server_for<T>(
    dir: &TempDir,
    prepare: impl FnOnce(&Path) -> T,
) -> (Server, std::path::PathBuf, T) {
    let (repo, trees, state) =
        (dir.path().join("repo"), dir.path().join("trees"), dir.path().join("state"));
    for path in [&repo, &trees, &state] {
        std::fs::create_dir_all(path).unwrap();
    }
    let fixture = prepare(&repo);
    let mut sessions =
        SessionService::new(ThreadStore::open(&state).unwrap(), Arc::new(StubAgentRunner::new()));
    let watcher = PrWatcher::new(Arc::new(FakeGh::default()), sessions.wake_inbox(), None).unwrap();
    sessions.set_pr_watcher(Some(Arc::new(watcher)));
    let server = Server {
        sessions,
        worktrees: WorktreeService::new(&trees, &repo).unwrap(),
        bearer: BearerToken::new(TOKEN).unwrap(),
    };
    (server, repo, fixture)
}

#[test]
fn routes_plan_and_build_a_train_and_refuse_bad_requests() {
    let dir = TempDir::new().unwrap();
    let (server, repo, (base, candidates)) = server_for(&dir, six_pr_train);
    let (plan_path, build_path) = ("/v1/merge-train/plan", "/v1/merge-train/build");
    let request = json!({"base_sha": base, "candidates": candidates});

    let (status, planned) = server.post(plan_path, &request);
    assert_eq!(status, 200, "{planned}");
    assert_eq!(planned["schema_version"], 1);
    assert_eq!(planned["plan"]["ordered_slices"].as_array().unwrap().len(), 6);
    assert_eq!(planned["pair_probes_run"], 0);
    assert_eq!(planned["pair_probes_skipped"], 15);
    assert_eq!(planned["regenerate"][0]["paths"], json!([ARCHITECTURE_MAP]));

    // The plan answer is the build request.
    let (status, built) = server.post(build_path, &json!({"plan": planned["plan"]}));
    assert_eq!(status, 200, "{built}");
    assert_eq!(built["outcome"]["status"], "passed");
    assert_eq!(built["outcome"]["included_slices"].as_array().unwrap().len(), 5);
    assert_eq!(built["outcome"]["dropped_slices"][0]["slice"]["pr_number"], BAD_PR);
    assert_eq!(built["check"]["scope"], "conflict_markers");
    assert_eq!(run_git(&repo, &["rev-parse", "HEAD"]), base);

    let refused = |(status, body): (u16, Value)| {
        (status, body["error"]["code"].as_str().unwrap_or_default().to_owned())
    };
    for path in [plan_path, build_path] {
        assert_eq!(server.send("POST", path, false, &request).0, 401, "{path}");
        assert_eq!(server.send("GET", path, true, &json!({})).0, 405, "{path}");
        assert_eq!(server.post(path, &json!({"command": "make"})).0, 400, "{path}");
        assert_eq!(
            refused(server.post(&format!("{path}?force=1"), &request)),
            (400, "unknown_query_parameter".into())
        );
    }
    let mut elsewhere = request.clone();
    elsewhere["repo_path"] = json!(dir.path().join("state"));
    assert_eq!(server.post(plan_path, &elsewhere).0, 403);
    let mut missing = request.clone();
    missing["candidates"][0]["head_sha"] = json!("f".repeat(40));
    assert_eq!(refused(server.post(plan_path, &missing)), (400, "missing_git_object".into()));
    let mut bad_base = request;
    bad_base["base_sha"] = json!("dev");
    assert_eq!(
        refused(server.post(plan_path, &bad_base)),
        (400, "invalid_merge_train_input".into())
    );
}

#[test]
fn disjoint_scopes_round_trip_and_shared_generated_paths_are_allowed() {
    let dir = TempDir::new().unwrap();
    let (server, repo, base) = server_for(&dir, init_base_repo);
    let a = slice(
        2,
        commit_branch_change(&repo, &base, "a", "src/ab/a.rs", "a\n"),
    );
    let b = slice(
        1,
        commit_branch_change(&repo, &base, "b", "src/a/b.rs", "b\n"),
    );
    let mut request = json!({"base_sha":base, "candidates":[a,b]});
    request["candidates"][0]["file_scope"] = json!(["src/ab/**", ARCHITECTURE_MAP]);
    request["candidates"][1]["file_scope"] = json!(["./src\\a/", ARCHITECTURE_MAP]);
    let (status, planned) = server.post("/v1/merge-train/plan", &request);
    assert_eq!(status, 200, "{planned}");
    let mut plan = planned["plan"].clone();
    assert_eq!(plan["ordered_slices"][0]["pr_number"], 1);
    assert_eq!(
        plan["ordered_slices"][0]["file_scope"],
        json!(["src/a", ARCHITECTURE_MAP])
    );
    let (status, built) = server.post("/v1/merge-train/build", &json!({"plan":plan}));
    assert_eq!(status, 200, "{built}");
    assert_eq!(
        built["outcome"]["included_slices"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // A caller can submit an edited plan directly. Recheck it before building.
    plan["ordered_slices"][1]["file_scope"] = json!(["SRC/a/b.rs"]);
    let (status, blocked) = server.post("/v1/merge-train/build", &json!({"plan":plan}));
    assert_eq!(status, 409, "{blocked}");
    assert_eq!(
        blocked["conflicts"],
        json!([{"path":"SRC/a/b.rs","class":"hard_source"}])
    );
}

#[test]
fn overlapping_file_scope_blocks_before_git_and_rejects_invalid_declarations() {
    let dir = TempDir::new().unwrap();
    let (server, _, base) = server_for(&dir, init_base_repo);
    // Missing heads would fail with missing_git_object if we dispatched probes.
    let mut request =
        json!({"base_sha":base, "candidates":[slice(1,"a".repeat(40)),slice(2,"b".repeat(40))]});
    let path = "/v1/merge-train/plan";
    request["candidates"][0]["file_scope"] = json!(["tools/**", "rust/Cargo.lock"]);
    request["candidates"][1]["file_scope"] = json!(["TOOLS\\verify.py", "rust"]);
    let (status, blocked) = server.post(path, &request);
    assert_eq!(status, 409, "{blocked}");
    assert_eq!(blocked["error"]["code"], "file_scope_conflict");
    assert_eq!(
        (blocked["pr_a"].as_u64(), blocked["pr_b"].as_u64()),
        (Some(1), Some(2))
    );
    assert_eq!(
        blocked["conflicting_paths"],
        json!(["TOOLS/verify.py", "rust/Cargo.lock"])
    );
    assert_eq!(blocked["conflicts"][0]["class"], "implicit_hub_lock");
    request["candidates"][0]["file_scope"] = json!(["tools/verify.py"]);
    request["candidates"][1]["file_scope"] = json!(["tools/verify.py/child"]);
    let (status, blocked) = server.post(path, &request);
    assert_eq!(status, 409);
    assert_eq!(blocked["conflicts"][0]["class"], "implicit_hub_lock");
    request["candidates"][0]["file_scope"] = json!(["."]);
    assert_eq!(server.post(path, &request).0, 409);
    for bad in [json!(["../a"]), json!([]), json!(["C:/a"]), json!(null)] {
        request["candidates"][1]["file_scope"] = bad;
        assert_eq!(server.post(path, &request).0, 400);
    }
    request["candidates"][1]
        .as_object_mut()
        .unwrap()
        .remove("file_scope");
    assert_eq!(server.post(path, &request).0, 400);
}

#[test]
fn real_three_way_conflicts_return_literal_paths_and_leave_dirty_checkout_intact() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    let root = init_base_repo(repo);
    let path = "bad object with spaces.txt";
    let base = commit_branch_change(repo, &root, "dev", path, "old\n");
    let side = |pr, branch, text| {
        let head = commit_branch_change(repo, &base, branch, path, text);
        slice(
            pr,
            commit_branch_change(repo, &head, branch, "shared.txt", text),
        )
    };
    let candidates = [side(1, "left", "left\n"), side(2, "right", "right\n")];
    std::fs::write(repo.join(path), "staged\n").unwrap();
    run_git(repo, &["add", path]);
    std::fs::write(repo.join(path), "unstaged\n").unwrap();
    let index = run_git(repo, &["write-tree"]);
    let git = SystemGitMergeTree::default();
    let mut report = plan_train(repo, &base, &candidates, &git).unwrap();
    assert_eq!(
        report.conflicting_paths,
        [path.into(), "shared.txt".into()].into()
    );
    assert_eq!(numbers(&report.plan.ordered_slices), [1]);
    // Even a plan that bypassed pair screening is verified against the cumulative tree.
    report.plan.ordered_slices = candidates.to_vec();
    report.plan.dropped.clear();
    let built = build_rollup(repo, &report.plan, &git, |_, _| Ok(())).unwrap();
    assert_eq!(built.conflicting_paths, report.conflicting_paths);
    assert_eq!(numbers(&built.outcome.included_slices), [1]);
    assert_eq!(run_git(repo, &["rev-parse", "HEAD"]), base);
    assert_eq!(run_git(repo, &["write-tree"]), index);
    assert_eq!(
        std::fs::read_to_string(repo.join(path)).unwrap(),
        "unstaged\n"
    );
}

#[test]
fn directory_rename_split_drops_only_the_affected_slice() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    let root = init_base_repo(repo);
    let first = commit_branch_change(repo, &root, "dev", "old/a", "first\n");
    let ancestor = commit_branch_change(repo, &first, "dev", "old/b", "second\n");
    let added = commit_branch_change(repo, &ancestor, "added", "old/c", "new\n");
    std::fs::create_dir(repo.join("one")).unwrap();
    std::fs::create_dir(repo.join("two")).unwrap();
    run_git(repo, &["mv", "old/a", "one/a"]);
    run_git(repo, &["mv", "old/b", "two/b"]);
    run_git(repo, &["commit", "-m", "split directory evenly"]);
    let base = run_git(repo, &["rev-parse", "HEAD"]);
    let healthy = commit_branch_change(repo, &base, "healthy", "other.txt", "ok\n");
    let candidates = [slice(1, added), slice(2, healthy)];
    let report = plan_train(repo, &base, &candidates, &SystemGitMergeTree::default()).unwrap();
    assert_eq!(numbers(&report.plan.ordered_slices), [2]);
    assert_eq!(report.plan.dropped.len(), 1);
    assert_eq!(report.plan.dropped[0].slice.pr_number, 1);
    assert!(matches!(report.plan.dropped[0].reason, TrainDropReason::BaseConflict { .. }));
    assert!(report.conflicting_paths.is_empty());
}

#[test]
fn missing_or_truncated_conflict_paths_never_allow_regeneration() {
    for (suffix, truncated) in [
        (&b""[..], false),
        (&b"docs/ARCHITECTURE_MAP.md\0"[..], true),
        (&b"docs/ARCHITECTURE_MAP.md\0\xc3"[..], true),
    ] {
        let output = GitOutput {
            code: Some(1),
            stdout: [format!("{}\0", "a".repeat(40)).as_bytes(), suffix].concat(),
            stderr: String::new(),
            stdout_truncated: truncated,
        };
        assert!(matches!(merge_result(&output), Ok(MergeTreeOutcome::Conflict { paths, .. }) if paths.is_empty()));
    }
}

#[test]
fn malformed_merge_output_and_git_failures_stop_the_probe() {
    let oid = "a".repeat(40);
    for (code, suffix, truncated) in [
        (128, "", false),
        (1, "one", false),
        (1, "one\0\0", false),
        (0, "one\0", false),
        (0, "", true),
    ] {
        let output = GitOutput {
            code: Some(code),
            stdout: format!("{oid}\0{suffix}").into_bytes(),
            stderr: String::new(),
            stdout_truncated: truncated,
        };
        assert!(matches!(
            merge_result(&output),
            Err(MergeTrainError::GitFailed(_))
        ));
    }
}

fn commit_multi(dir: &Path, base: &str, branch: &str, files: &[(&str, &str)]) -> String {
    let mut head = base.to_owned();
    for (file, content) in files {
        head = commit_branch_change(dir, &head, branch, file, content);
    }
    head
}

#[test]
fn mwis_plan_picks_two_disjoint_slices_over_higher_priority_conflicting_hub() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    let root = init_base_repo(repo);
    let base = commit_multi(repo, &root, "dev", &[("a.txt", "base\n"), ("b.txt", "base\n")]);
    let pr1 = TrainSlice { priority: 0, ..slice(1, commit_multi(repo, &base, "pr-1", &[("a.txt", "hub\n"), ("b.txt", "hub\n")])) };
    let pr2 = TrainSlice { priority: 2, ..slice(2, commit_branch_change(repo, &base, "pr-2", "a.txt", "left\n")) };
    let pr3 = TrainSlice { priority: 2, ..slice(3, commit_branch_change(repo, &base, "pr-3", "b.txt", "right\n")) };
    let report = plan_train(repo, &base, &[pr1, pr2, pr3], &SystemGitMergeTree::default()).unwrap();
    assert_eq!(numbers(&report.plan.ordered_slices), vec![2, 3]);
    assert_eq!(report.plan.dropped.len(), 1);
    assert_eq!(report.plan.dropped[0].slice.pr_number, 1);
    assert!(matches!(report.plan.dropped[0].reason, TrainDropReason::PairwiseConflict { conflicts_with_pr: 2, .. }));
}

#[test]
fn mwis_plan_beats_degree_greedy_on_six_cycle_with_weighted_priorities() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    let root = init_base_repo(repo);
    let base_files: Vec<_> = (0..6).map(|i| (format!("e{i}.txt"), "base\n")).collect();
    let base_refs: Vec<_> = base_files.iter().map(|(f, c)| (f.as_str(), *c)).collect();
    let base = commit_multi(repo, &root, "dev", &base_refs);
    // 6-cycle: every slice has degree 2; degree-greedy picks PR 1 (p=0) -> {1,3,5} (sum 10),
    // while exact MWIS picks {2,4,6} (sum 3, strictly better priority total at max cardinality 3).
    let priorities = [0_u32, 1, 5, 1, 5, 1];
    let candidates: Vec<TrainSlice> = (0..6_usize)
        .map(|i| {
            let pr = (i + 1) as u64;
            let f_prev = format!("e{}.txt", (i + 5) % 6);
            let f_curr = format!("e{i}.txt");
            let tag = format!("pr-{pr}\n");
            let sha = commit_multi(repo, &base, &format!("pr-{pr}"), &[(&f_prev, &tag), (&f_curr, &tag)]);
            TrainSlice { priority: priorities[i], ..slice(pr, sha) }
        })
        .collect();
    let report = plan_train(repo, &base, &candidates, &SystemGitMergeTree::default()).unwrap();
    assert_eq!(numbers(&report.plan.ordered_slices), vec![2, 4, 6]);
    assert_eq!(report.plan.dropped.len(), 3);
    assert!(report.plan.dropped.iter().all(|d| matches!(d.reason, TrainDropReason::PairwiseConflict { .. })));
}

#[test]
fn mwis_plan_quotients_generated_artifacts_without_false_conflict_edges() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    let root = init_base_repo(repo);
    let base = commit_branch_change(repo, &root, "dev", ARCHITECTURE_MAP, "modules: 1\n");
    let candidates: Vec<TrainSlice> = (1..=3_u64)
        .map(|pr| {
            let src = format!("s{pr}.txt");
            let map = format!("modules: {pr}0\n");
            let sha = commit_multi(repo, &base, &format!("gen-{pr}"), &[(&src, "ok\n"), (ARCHITECTURE_MAP, &map)]);
            slice(pr, sha)
        })
        .collect();
    let report = plan_train(repo, &base, &candidates, &SystemGitMergeTree::default()).unwrap();
    assert!(report.plan.pairwise_conflicts.is_empty());
    assert!(report.plan.dropped.is_empty());
    assert_eq!((report.pair_probes_run, report.pair_probes_skipped), (0, 3));
    assert_eq!(numbers(&report.plan.ordered_slices), vec![1, 2, 3]);
    assert_eq!(report.regenerate.len(), 1);
    assert_eq!(report.regenerate[0].paths, vec![ARCHITECTURE_MAP]);
}
