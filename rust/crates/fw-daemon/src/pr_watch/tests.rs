use super::gh::read_tail;
use super::*;
use crate::storage::tests::temp_root;
use std::collections::{HashMap, VecDeque};

/// Scripted `gh` backend: queued `pr_view` results per PR URL (the last one repeats).
#[derive(Default)]
pub(crate) struct FakeGh {
    pub views: Mutex<HashMap<String, VecDeque<Result<Value, GhError>>>>,
    pub logs: Mutex<HashMap<u64, Result<GhText, GhError>>>,
    pub checks: Mutex<Option<Result<GhText, GhError>>>,
    pub reruns: Mutex<Vec<u64>>,
    pub rerun_error: Mutex<Option<GhError>>,
    pub view_calls: Mutex<usize>,
    /// Makes concurrent log reads wait for each other.
    pub log_barrier: Option<std::sync::Barrier>,
}

impl FakeGh {
    pub(crate) fn push_view(&self, url: &str, view: Result<Value, GhError>) {
        lock(&self.views)
            .entry(url.to_owned())
            .or_default()
            .push_back(view);
    }
}

impl GhBackend for FakeGh {
    fn pr_view(&self, pr: &PrRef) -> Result<Value, GhError> {
        *lock(&self.view_calls) += 1;
        let mut views = lock(&self.views);
        let queue = views.get_mut(&pr.url()).ok_or(GhError::Unavailable)?;
        if queue.len() > 1 {
            queue.pop_front().unwrap()
        } else {
            queue.front().cloned().ok_or(GhError::Unavailable)?
        }
    }
    fn run_log_failed(
        &self,
        _pr: &PrRef,
        run_id: u64,
        _max_bytes: usize,
    ) -> Result<GhText, GhError> {
        if let Some(barrier) = &self.log_barrier {
            barrier.wait();
        }
        lock(&self.logs)
            .get(&run_id)
            .cloned()
            .unwrap_or(Err(GhError::Failed("missing".into())))
    }
    fn pr_checks(&self, _pr: &PrRef, _max_bytes: usize) -> Result<GhText, GhError> {
        lock(&self.checks).clone().unwrap_or(Err(GhError::Unavailable))
    }
    fn rerun_failed(&self, _pr: &PrRef, run_id: u64) -> Result<(), GhError> {
        if let Some(err) = lock(&self.rerun_error).clone() {
            return Err(err);
        }
        lock(&self.reruns).push(run_id);
        Ok(())
    }
}

pub(crate) const URL: &str = "https://github.com/acme/widgets/pull/42";

fn check_run(name: &str, status: &str, conclusion: &str, run: u64) -> Value {
    json!({
        "__typename": "CheckRun",
        "name": name,
        "status": status,
        "conclusion": conclusion,
        "detailsUrl": format!("https://github.com/acme/widgets/actions/runs/{run}/job/9"),
    })
}

pub(crate) fn view(state: &str, head: &str, checks: Vec<Value>, decision: &str) -> Value {
    json!({
        "number": 42,
        "title": "Add widgets",
        "state": state,
        "isDraft": false,
        "headRefOid": head,
        "reviewDecision": decision,
        "latestReviews": [],
        "mergeStateStatus": "CLEAN",
        "statusCheckRollup": checks,
    })
}

fn passing() -> Vec<Value> {
    vec![check_run("build", "COMPLETED", "SUCCESS", 100)]
}

fn pending() -> Vec<Value> {
    vec![check_run("build", "IN_PROGRESS", "", 100)]
}

fn failing() -> Vec<Value> {
    vec![
        check_run("build", "COMPLETED", "FAILURE", 100),
        check_run("lint", "COMPLETED", "SUCCESS", 101),
        check_run("test", "COMPLETED", "TIMED_OUT", 102),
    ]
}

fn watcher(gh: Arc<FakeGh>) -> (Arc<PrWatcher>, Arc<WakeInbox>) {
    let inbox = Arc::new(WakeInbox::new());
    let watcher = PrWatcher::new(gh, inbox.clone(), None).unwrap();
    (Arc::new(watcher), inbox)
}

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

#[test]
fn parse_pr_url_accepts_canonical_and_view_suffixes() {
    let pr = parse_pr_url("https://github.com/acme/widgets/pull/42/files?x=1#top").unwrap();
    assert_eq!(pr.url(), URL);
    assert_eq!(pr.repo_arg(), "acme/widgets");
    let ghe = parse_pr_url("https://GHE.example.com/org/repo.rs/pull/7").unwrap();
    assert_eq!(ghe.repo_arg(), "ghe.example.com/org/repo.rs");
    for bad in [
        "http://github.com/acme/widgets/pull/42",
        "https://github.com/acme/widgets/issues/42",
        "https://github.com/acme/widgets/pull/0",
        "https://github.com/acme/widgets/pull/abc",
        "https://github.com/acme/../pull/1",
        "https://github.com/-acme/widgets/pull/1",
        "https://github.com/acme/widgets/pull/1/files/extra",
        "https://localhost/acme/widgets/pull/1",
        "https://github.com/acme/widgets/pull/1\n",
        "https://github.com/acme/widgets/pull/12345678901",
        "github.com/acme/widgets/pull/1",
    ] {
        assert_eq!(
            parse_pr_url(bad).unwrap_err().code,
            "invalid_pr_url",
            "{bad:?}"
        );
    }
}

#[test]
fn snapshot_classifies_check_runs_and_status_contexts() {
    let mut checks = failing();
    checks.push(json!({"__typename":"StatusContext","context":"ci/legacy","state":"PENDING"}));
    checks.push(json!({"__typename":"CheckRun","name":"docs","status":"COMPLETED","conclusion":"SKIPPED"}));
    let snap = snapshot_from_view(&view("OPEN", "abc", checks, "REVIEW_REQUIRED")).unwrap();
    assert_eq!(snap.checks.total, 5);
    assert_eq!(snap.checks.failed, 2);
    assert_eq!(snap.checks.passed, 1);
    assert_eq!(snap.checks.pending, 1);
    assert_eq!(snap.checks.skipped, 1);
    assert_eq!(snap.checks.overall, ChecksOverall::Pending);
    assert_eq!(snap.failed_checks, vec!["build", "test"]);
    assert_eq!(snap.failed_runs, vec![100, 102]);

    let failed = snapshot_from_view(&view("OPEN", "abc", failing(), "")).unwrap();
    assert_eq!(failed.checks.overall, ChecksOverall::Failing);
    assert_eq!(failed.review_decision, None);
    let none = snapshot_from_view(&view("OPEN", "abc", vec![], "")).unwrap();
    assert_eq!(none.checks.overall, ChecksOverall::None);
    let status_fail = snapshot_from_view(&view(
        "OPEN",
        "abc",
        vec![json!({"context":"ci/x","state":"ERROR"})],
        "",
    ))
    .unwrap();
    assert_eq!(status_fail.checks.overall, ChecksOverall::Failing);
    assert!(snapshot_from_view(&json!({"number": 1, "state": "WEIRD"})).is_err());
    assert!(snapshot_from_view(&json!({"state": "OPEN"})).is_err());
}

#[test]
fn run_id_parsing_is_strict() {
    assert_eq!(
        run_id_from_url("https://github.com/a/b/actions/runs/123/job/4"),
        Some(123)
    );
    assert_eq!(run_id_from_url("https://github.com/a/b/actions/runs/x"), None);
    assert_eq!(run_id_from_url("https://ci.example.com/build/5"), None);
    assert_eq!(run_id_from_url("https://github.com/a/b/actions/runs/0"), None);
}

#[test]
fn diff_detects_terminal_checks_reviews_and_lifecycle() {
    let snap = |state: &str, head: &str, checks: Vec<Value>, decision: &str| {
        snapshot_from_view(&view(state, head, checks, decision)).unwrap()
    };
    let pending_a = snap("OPEN", "a", pending(), "");
    let passing_a = snap("OPEN", "a", passing(), "");
    let failing_a = snap("OPEN", "a", failing(), "");
    let passing_b = snap("OPEN", "b", passing(), "");
    let approved = snap("OPEN", "a", passing(), "APPROVED");
    let merged = snap("MERGED", "a", passing(), "APPROVED");
    let closed = snap("CLOSED", "a", passing(), "");

    assert!(diff(None, &pending_a).is_empty());
    assert_eq!(diff(None, &merged), vec![PrTransition::Merged]);
    assert!(diff(Some(&pending_a), &pending_a).is_empty());
    assert_eq!(
        diff(Some(&pending_a), &passing_a),
        vec![PrTransition::ChecksPassed]
    );
    assert_eq!(
        diff(Some(&passing_a), &failing_a),
        vec![PrTransition::ChecksFailed]
    );
    // Same terminal state on the same head: no repeat wake.
    assert!(diff(Some(&passing_a), &passing_a).is_empty());
    // New head reaching the same terminal state wakes again.
    assert_eq!(
        diff(Some(&passing_a), &passing_b),
        vec![PrTransition::ChecksPassed]
    );
    // Terminal -> pending is not wake-worthy.
    assert!(diff(Some(&passing_a), &pending_a).is_empty());
    assert_eq!(
        diff(Some(&passing_a), &approved),
        vec![PrTransition::ReviewChanged]
    );
    assert_eq!(diff(Some(&approved), &merged), vec![PrTransition::Merged]);
    assert_eq!(diff(Some(&passing_a), &closed), vec![PrTransition::Closed]);

    let mut reviewed = passing_a.clone();
    reviewed.reviews = vec!["octo:COMMENTED".into()];
    assert_eq!(
        diff(Some(&passing_a), &reviewed),
        vec![PrTransition::ReviewChanged]
    );
}

include!("../pr_watch_limits_tests.rs");

#[test]
fn analytics_records_ci_transitions_and_one_outcome_with_or_without_a_link() {
    use crate::analytics_sqlite::{AnalyticsStore, GroupBy, OpKind, ScorecardQuery};
    use crate::storage::tests::TempDir;

    for thread in [None, Some("thr_parent")] {
        let dir = TempDir::new("pr-watch-analytics");
        let gh = Arc::new(FakeGh::default());
        gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
        gh.push_view(URL, Ok(view("OPEN", "a", failing(), "")));
        gh.push_view(URL, Ok(view("OPEN", "a", failing(), "")));
        gh.push_view(URL, Ok(view("MERGED", "b", passing(), "APPROVED")));
        let watcher = PrWatcher::new(gh, Arc::new(WakeInbox::new()), Some(dir.path())).unwrap();
        watcher.watch(URL, thread, now()).unwrap();
        for minute in 1..=3 {
            assert_eq!(watcher.tick(now() + chrono::Duration::minutes(minute)).errors, 0);
        }
        watcher.analytics.as_ref().unwrap().emitter().flush_for_test();
        let store = AnalyticsStore::for_state_dir(dir.path());
        let counts = store.with_ro(|conn| {
            Ok(conn.query_row(
                "SELECT sum(sample_count), sum(error_count) FROM rollup_1h WHERE op_kind=?1",
                [OpKind::CiJob as i64],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )?)
        }).unwrap();
        assert_eq!(counts, Some((2, 1)));
        let (query, _) = crate::analytics_routes::parse_scorecard_query(Some("repo=acme%2Fwidgets"), now()).unwrap();
        let sc = store.query_scorecard(&ScorecardQuery { group_by: GroupBy::Repo, ..query }).unwrap();
        let facts = sc.data_completeness;
        assert_eq!((facts.merged_prs, facts.ci_runs_total), (1, 1));
        assert_eq!(facts.unpriced_tokens, 0);
        assert!(!facts.cost_complete);
        assert_eq!(facts.pr_outcomes_coverage, "partial");
        assert_eq!(sc.kpis.usd_per_merged_pr, None);
        assert_eq!(sc.kpis.priced_usd_per_merged_pr, None);
        assert_eq!(sc.kpis.rework_ratio, None);
        assert_eq!(sc.kpis.ci_flake_rate, None);
        assert_eq!(sc.kpis.ci_flake_delay_ms_total, None);
        assert_eq!(sc.kpis.ci_flake_delay_ms_p50, None);
        assert_eq!(sc.kpis.ci_flake_delay_ms_p95, None);
        assert_eq!(sc.cycle_time_minutes.sample_count, 0);
        assert_eq!(sc.breakdown[0].rework_ratio, None);
        assert_eq!(sc.breakdown[0].ci_flake_rate, None);
        let md = crate::analytics_routes::render_weekly_digest_jst(&store, None, None, now()).unwrap();
        for label in ["Rework Ratio", "CI Flake Rate", "USD / Merged PR"] {
            assert!(md.contains(&format!("| {label} | unknown | unknown | unknown | UNKNOWN |")), "{md}");
        }
    }
}

#[test]
fn tick_emits_wakes_on_transitions_and_auto_unwatches_on_merge() {
    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
    gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
    gh.push_view(URL, Ok(view("OPEN", "a", failing(), "")));
    gh.push_view(URL, Ok(view("OPEN", "a", failing(), "")));
    gh.push_view(URL, Ok(view("MERGED", "b", passing(), "APPROVED")));
    let (watcher, inbox) = watcher(gh);
    watcher.watch(URL, Some("thr_parent"), now()).unwrap();

    // Still pending: no wake.
    let report = watcher.tick(now());
    assert_eq!((report.polled, report.wakes), (1, 0));
    // Checks fail: one wake carrying the failing run ids.
    let report = watcher.tick(now());
    assert_eq!(report.wakes, 1);
    let events = inbox.events_for("thr_parent");
    assert_eq!(events[0].kind, KIND_PR_UPDATE);
    assert_eq!(events[0].payload["event"], "checks_failed");
    assert_eq!(events[0].payload["failed_runs"], json!([100, 102]));
    assert_eq!(events[0].payload["unwatched"], false);
    // Unchanged failing state: no duplicate wake.
    assert_eq!(watcher.tick(now()).wakes, 0);
    // Merge (with new head, passing checks and approval): three wakes, then unwatched.
    let report = watcher.tick(now());
    assert_eq!(report.unwatched, 1);
    let kinds: Vec<String> = inbox
        .events_for("thr_parent")
        .iter()
        .skip(1)
        .map(|e| e.payload["event"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(kinds, vec!["checks_passed", "review_changed", "merged"]);
    assert!(
        inbox
            .events_for("thr_parent")
            .last()
            .unwrap()
            .payload["unwatched"]
            .as_bool()
            .unwrap()
    );
    assert!(watcher.is_empty());
    assert_eq!(watcher.tick(now()), TickReport::default());
}

#[test]
fn tick_records_gh_errors_without_dropping_watches() {
    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
    let (watcher, inbox) = watcher(gh.clone());
    watcher.watch(URL, Some("thr_parent"), now()).unwrap();
    lock(&gh.views).insert(URL.into(), VecDeque::from([Err(GhError::Unavailable)]));
    let report = watcher.tick(now());
    assert_eq!((report.polled, report.errors, report.wakes), (1, 1, 0));
    assert_eq!(watcher.list()["watches"][0]["last_error"], "gh_unavailable");
    assert_eq!(watcher.len(), 1);
    assert_eq!(inbox.latest_sequence(), 0);
    lock(&gh.views).insert(
        URL.into(),
        VecDeque::from([Ok(view("OPEN", "a", passing(), ""))]),
    );
    assert_eq!(watcher.tick(now()).wakes, 1);
    assert_eq!(watcher.list()["watches"][0]["last_error"], Value::Null);
}

#[test]
fn spawn_tick_if_due_is_bounded_and_skips_empty_watchers() {
    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
    let (watcher, _) = watcher(gh);
    // Keep the worker in the empty probe while testing single-flight.
    let guard = lock(&watcher.watches);
    let other = Arc::clone(&watcher);
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || tx.send(other.spawn_tick_if_due(Duration::ZERO, ())).unwrap());
    assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap());
    assert!(!watcher.spawn_tick_if_due(Duration::ZERO, ()));
    drop(guard);
    let start = Instant::now();
    while watcher.running.load(Ordering::Acquire) {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(5));
    }
    watcher.watch(URL, None, now()).unwrap();
    // The empty probe started the interval, so the next loop pass does not re-probe.
    assert!(!watcher.spawn_tick_if_due(Duration::from_secs(3600), ()), "empty probe throttled");
    assert!(watcher.spawn_tick_if_due(Duration::ZERO, ()));
    assert!(
        !watcher.spawn_tick_if_due(Duration::from_secs(3600), ()),
        "interval not elapsed"
    );
}

#[test]
fn skipped_only_or_missing_checks_are_never_green() {
    let skipped = json!({"name":"s","status":"COMPLETED","conclusion":"SKIPPED"});
    let only_skipped = snapshot_from_view(&view("OPEN", "a", vec![skipped.clone()], "")).unwrap();
    assert_eq!(only_skipped.checks.overall, ChecksOverall::None);
    let mut missing = view("OPEN", "a", vec![], "");
    missing.as_object_mut().unwrap().remove("statusCheckRollup");
    let missing = snapshot_from_view(&missing).unwrap();
    assert_eq!(missing.checks.overall, ChecksOverall::None);
    let mut with_pass = passing();
    with_pass.push(skipped);
    let green = snapshot_from_view(&view("OPEN", "a", with_pass, "")).unwrap();
    assert_eq!(green.checks.overall, ChecksOverall::Passing);
    // A watch with no baseline never emits checks_passed.
    assert!(diff(Some(&missing), &only_skipped).is_empty());
}

#[test]
fn thread_links_outlive_unwatch_and_merge() {
    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
    gh.push_view(URL, Ok(view("MERGED", "a", passing(), "")));
    let (watcher, _) = watcher(gh);
    let body = watcher.watch(URL, Some("thr_parent"), now()).unwrap();
    assert_eq!(body["linked"], true);
    assert_eq!(watcher.list()["links"][0]["watching"], true);
    watcher.tick(now());
    let list = watcher.list();
    assert_eq!(list["count"], 0);
    assert_eq!(list["links"][0]["state"], "merged");
    assert_eq!(list["links"][0]["last_event"], "merged");
    assert_eq!(list["links"][0]["watching"], false);
    let id = list["links"][0]["id"].as_str().unwrap().to_owned();
    let again = watcher.link(URL, "thr_parent", now()).unwrap();
    assert_eq!(again["id"], json!(id));
    assert_eq!(again["created"], false);
    assert_eq!(watcher.link(URL, "thr_other", now()).unwrap()["created"], true);
    assert_eq!(watcher.link(URL, "../x", now()).unwrap_err().code, "invalid_thread_id");
    watcher.unlink(&id).unwrap();
    assert_eq!(watcher.unlink(&id).unwrap_err().code, "not_found");
    assert_eq!(watcher.list()["link_count"], 1);
}

#[test]
fn ci_logs_fetch_failed_runs_and_redact_secrets() {
    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("OPEN", "a", failing(), "")));
    lock(&gh.logs).insert(
        100,
        Ok(GhText {
            text: "step failed\n-----BEGIN RSA PRIVATE KEY-----\nMIIabc\n-----END RSA PRIVATE KEY-----\ndone".into(),
            truncated: true,
        }),
    );
    let (watcher, _) = watcher(gh);
    let id = watcher.watch(URL, None, now()).unwrap()["id"].as_str().unwrap().to_owned();
    let logs = watcher.ci_logs(&id, None, None).unwrap();
    assert_eq!(logs["source"], "run_log_failed");
    let runs = logs["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    let log = runs[0]["log"].as_str().unwrap();
    assert!(log.contains("step failed"));
    assert!(!log.contains("MIIabc"), "private key must be redacted: {log}");
    assert_eq!(runs[0]["truncated"], true);
    assert_eq!(runs[1]["error"], "gh_failed");
    let advice = watcher.ci_logs_heal_advice(&id, &logs).unwrap();
    assert_eq!(advice["id"], id.as_str());
    assert_eq!(advice["classification"]["class"], "unknown");
    assert!(advice["limits"].is_object(), "{advice}");
    assert!(!advice.to_string().contains("step failed"), "advice carries no log text: {advice}");
    assert!(watcher.ci_logs_heal_advice("pr_nope", &logs).is_none());
    let compact = diagnostic_view(logs);
    assert_eq!(compact["runs"][1]["error"], "gh_failed");
    assert!(!compact.to_string().contains("MIIabc"));
    assert_eq!(watcher.ci_logs("pr_nope", None, None).unwrap_err().status, 404);
    assert_eq!(
        watcher.ci_logs(&id, Some(0), None).unwrap_err().code,
        "invalid_run_id"
    );
}

#[test]
fn ci_logs_fall_back_to_pr_checks_without_failed_runs() {
    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
    *lock(&gh.checks) = Some(Ok(GhText {
        text: "build\tpending\t0\thttps://x\n".into(),
        truncated: false,
    }));
    let (watcher, _) = watcher(gh);
    let id = watcher.watch(URL, None, now()).unwrap()["id"].as_str().unwrap().to_owned();
    let logs = watcher.ci_logs(&id, None, Some(10)).unwrap();
    assert_eq!(logs["source"], "pr_checks");
    assert!(logs["checks"].as_str().unwrap().contains("pending"));
    assert!(watcher.ci_logs_heal_advice(&id, &logs).is_none(), "no failed-run log to classify");
    let compact = diagnostic_view(logs);
    assert_eq!(compact["source"], "pr_checks");
    assert_eq!(compact["action"], "inspect_checks");
    assert!(compact["untrusted_preview"].as_str().unwrap().contains("build pending"));
}

#[test]
fn ci_rerun_targets_failed_runs_and_rejects_green_prs() {
    let gh = Arc::new(FakeGh::default());
    let sha = "a".repeat(40);
    gh.push_view(URL, Ok(view("OPEN", &sha, failing(), "")));
    let (watcher, _) = watcher(gh.clone());
    let id = watcher.watch(URL, None, now()).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = watcher.ci_rerun(&id, None).unwrap();
    assert_eq!(body["rerun"], json!([100, 102]));
    assert_eq!(*lock(&gh.reruns), vec![100, 102]);
    assert_eq!(watcher.ci_rerun(&id, Some(7)).unwrap()["rerun"], json!([7]));

    lock(&gh.views).insert(URL.into(), VecDeque::from([Ok(view("OPEN", &sha, passing(), ""))]));
    let err = watcher.ci_rerun(&id, None).unwrap_err();
    assert_eq!((err.status, err.code), (409, "no_failed_runs"));

    // A rerun that never started gives its slot back, so the same run can try again.
    *lock(&gh.rerun_error) = Some(GhError::Unavailable);
    assert_eq!(watcher.ci_rerun(&id, Some(8)).unwrap_err().code, "gh_unavailable");
    *lock(&gh.rerun_error) = Some(GhError::SpawnFailed("spawn_failed".into()));
    assert_eq!(watcher.ci_rerun(&id, Some(8)).unwrap_err().code, "gh_failed");
    *lock(&gh.rerun_error) = None;
    assert_eq!(watcher.ci_rerun(&id, Some(8)).unwrap()["rerun"], json!([8]));
    // A post-dispatch failure (wait/I/O/exit after launch) may have reached GitHub,
    // so its slot stays spent.
    *lock(&gh.rerun_error) = Some(GhError::Failed("wait_failed".into()));
    assert_eq!(watcher.ci_rerun(&id, Some(10)).unwrap_err().code, "gh_failed");
    *lock(&gh.rerun_error) = None;
    let err = watcher.ci_rerun(&id, Some(10)).unwrap_err();
    assert_eq!((err.status, err.code), (429, "ci_rerun_budget_exhausted"));
    // A timed-out submission may have reached GitHub, so its slot stays spent.
    *lock(&gh.rerun_error) = Some(GhError::TimedOut);
    assert_eq!(watcher.ci_rerun(&id, Some(9)).unwrap_err().code, "gh_failed");
    *lock(&gh.rerun_error) = None;
    let err = watcher.ci_rerun(&id, Some(9)).unwrap_err();
    assert_eq!((err.status, err.code), (429, "ci_rerun_budget_exhausted"));
}

#[test]
fn ci_rerun_needs_a_known_head_sha() {
    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("OPEN", "abc", failing(), "")));
    let (watcher, _) = watcher(gh.clone());
    let id = watcher.watch(URL, None, now()).unwrap()["id"].as_str().unwrap().to_owned();
    let err = watcher.ci_rerun(&id, None).unwrap_err();
    assert_eq!((err.status, err.code), (409, "missing_head_sha"));
    assert!(lock(&gh.reruns).is_empty());
}

#[test]
fn spent_reruns_survive_a_restart_and_draft_one_repair_per_run() {
    use fw_core::slot_refill::ProviderGateDecision;

    let state = temp_root("fw-pr-heal");
    let gh = Arc::new(FakeGh::default());
    let (old, new) = ("a".repeat(40), "b".repeat(40));
    gh.push_view(URL, Ok(view("OPEN", &old, failing(), "")));
    lock(&gh.logs).insert(
        100,
        Ok(GhText { text: "error: clippy::needless_return".into(), truncated: false }),
    );
    let open = || PrWatcher::new(gh.clone(), Arc::new(WakeInbox::new()), Some(&state)).unwrap();
    let draft = |watcher: &PrWatcher, id: &str, run: Option<u64>, open_prs: Option<usize>| {
        watcher.draft_exhausted_repair(id, run, ProviderGateDecision::Allow, open_prs, now())
    };
    let first = open();
    let id = first.watch(URL, None, now()).unwrap()["id"].as_str().unwrap().to_owned();
    // Nothing was rerun yet, so there is nothing to repair.
    assert_eq!(draft(&first, &id, None, Some(5)).unwrap_err().code, "no_exhausted_run");
    assert_eq!(first.ci_rerun(&id, None).unwrap()["rerun"], json!([100, 102]));
    drop(first);

    let restarted = open();
    let err = restarted.ci_rerun(&id, None).unwrap_err();
    assert_eq!((err.status, err.code), (429, "ci_rerun_budget_exhausted"));
    assert_eq!(*lock(&gh.reruns), vec![100, 102], "no rerun reached GitHub twice");

    // An unknown open PR count fails closed without spending a repair attempt.
    let repairs = |watcher: &PrWatcher| {
        watcher.ci_heal_budget().state_for(URL).unwrap().unwrap().repair_attempts
    };
    let denied = draft(&restarted, &id, Some(100), None).unwrap();
    assert_eq!(repairs(&restarted), 0, "{denied}");
    let drafted = draft(&restarted, &id, Some(100), Some(5)).unwrap();
    assert_eq!((repairs(&restarted), &drafted["run_id"]), (1, &json!(100)), "{drafted}");
    assert_eq!(draft(&restarted, &id, Some(100), Some(5)).unwrap()["status"], "active");
    assert_eq!(repairs(&restarted), 1, "a repeated request spends nothing");

    // A new head gets a fresh rerun.
    lock(&gh.views).insert(URL.into(), VecDeque::from([Ok(view("OPEN", &new, failing(), ""))]));
    assert_eq!(restarted.ci_rerun(&id, Some(100)).unwrap()["rerun"], json!([100]));
    drop(restarted);
    let _ = std::fs::remove_dir_all(&state);
}

fn clippy_log() -> Result<GhText, GhError> {
    Ok(GhText { text: "error: clippy::needless_return".into(), truncated: false })
}

fn draft_run_100(watcher: &PrWatcher, id: &str) -> Value {
    use fw_core::slot_refill::ProviderGateDecision::Allow;
    watcher.draft_exhausted_repair(id, Some(100), Allow, Some(5), now()).unwrap()
}

#[test]
fn concurrent_repair_requests_for_one_run_spend_one_slot() {
    // Both requests pass the snapshot check before either reaches the budget.
    let barrier = Some(std::sync::Barrier::new(2));
    let gh = Arc::new(FakeGh { log_barrier: barrier, ..FakeGh::default() });
    gh.push_view(URL, Ok(view("OPEN", &"a".repeat(40), failing(), "")));
    lock(&gh.logs).insert(100, clippy_log());
    let (watcher, _) = watcher(gh);
    let id = watcher.watch(URL, None, now()).unwrap()["id"].as_str().unwrap().to_owned();
    watcher.ci_rerun(&id, Some(100)).unwrap();

    let mut statuses = thread::scope(|scope| {
        let handles = [(); 2].map(|()| scope.spawn(|| draft_run_100(&watcher, &id)));
        handles.map(|handle| handle.join().unwrap()["status"].as_str().unwrap().to_owned())
    });
    statuses.sort();
    assert_eq!(statuses, ["active", "drafted"]);
    assert_eq!(watcher.ci_heal_budget().state_for(URL).unwrap().unwrap().repair_attempts, 1);
}

#[test]
fn an_in_flight_rerun_blocks_the_repair_draft() {
    let gh = Arc::new(FakeGh::default());
    let sha = "a".repeat(40);
    gh.push_view(URL, Ok(view("OPEN", &sha, failing(), "")));
    lock(&gh.logs).insert(100, clippy_log());
    let (watcher, _) = watcher(gh);
    let id = watcher.watch(URL, None, now()).unwrap()["id"].as_str().unwrap().to_owned();
    let budget = watcher.ci_heal_budget();
    assert!(budget.try_consume_rerun(URL, &sha, "run-100", now()).unwrap().is_allowed());

    let blocked = draft_run_100(&watcher, &id);
    assert_eq!((&blocked["status"], &blocked["kind"]), (&json!("active"), &json!("rerun")));
    assert_eq!(budget.state_for(URL).unwrap().unwrap().repair_attempts, 0);

    let kind = crate::ci_heal::AttemptKind::Rerun;
    assert!(budget.complete_active(URL, &sha, "run-100", kind, now()).unwrap());
    assert_eq!(draft_run_100(&watcher, &id)["status"], "drafted");
}

#[test]
fn unwatch_and_rewatch_keep_the_ci_heal_budget() {
    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("OPEN", &"a".repeat(40), failing(), "")));
    lock(&gh.logs).insert(100, clippy_log());
    let (watcher, _) = watcher(gh.clone());
    let watch = || watcher.watch(URL, None, now()).unwrap()["id"].as_str().unwrap().to_owned();
    let id = watch();
    watcher.ci_rerun(&id, None).unwrap();
    assert_eq!(draft_run_100(&watcher, &id)["status"], "drafted");
    let before = watcher.ci_heal_budget().state_for(URL).unwrap().unwrap();
    assert_eq!((before.job_reruns.len(), before.repair_attempts), (2, 1));

    watcher.unwatch(&id).unwrap();
    let id = watch();
    assert_eq!(watcher.ci_heal_budget().state_for(URL).unwrap().unwrap(), before);
    assert_eq!(watcher.ci_rerun(&id, None).unwrap_err().code, "ci_rerun_budget_exhausted");
    assert_eq!(*lock(&gh.reruns), vec![100, 102]);
}

#[test]
fn read_tail_keeps_only_the_last_bytes() {
    let data = vec![b'a'; 100_000]
        .into_iter()
        .chain(b"END".iter().copied())
        .collect::<Vec<u8>>();
    let out = read_tail(&data[..], 1024).unwrap();
    assert!(out.truncated);
    assert_eq!(out.text.len(), 1024);
    assert!(out.text.ends_with("END"));
    let small = read_tail(&b"hello"[..], 1024).unwrap();
    assert_eq!(small, GhText { text: "hello".into(), truncated: false });
}

#[test]
fn pr_watcher_drafts_ci_repair_and_plans_builds_merge_train() {
    use crate::merge_train::test_repo::{TempDir, commit_branch_change, init_base_repo};
    use fw_contract::merge_train::{TrainBuildStatus, TrainSlice};
    use fw_core::slot_refill::ProviderGateDecision;

    let gh = Arc::new(FakeGh::default());
    let sha = "a".repeat(40);
    gh.push_view(URL, Ok(view("OPEN", &sha, failing(), "")));
    let (watcher, _) = watcher(gh);
    let id = watcher.watch(URL, None, now()).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let denied = watcher
        .ci_heal_draft_repair(
            &id,
            "error: clippy::needless_return",
            "rust-clippy",
            ProviderGateDecision::Allow,
            None,
            now(),
        )
        .unwrap();
    assert!(!denied.is_drafted(), "None open_pr_count must fail closed: {denied:?}");

    let draft = watcher
        .ci_heal_draft_repair(
            &id,
            "error: clippy::needless_return",
            "rust-clippy",
            ProviderGateDecision::Allow,
            Some(5),
            now(),
        )
        .unwrap();
    assert!(draft.is_drafted(), "expected repair draft: {draft:?}");
    assert!(
        watcher
            .ci_heal_validate_repair_diff(
                &["rust/crates/fw-daemon/src/foo.rs"],
                "+    let x = 1;\n"
            )
            .is_ok()
    );
    assert!(
        watcher
            .ci_heal_validate_repair_diff(&[".github/workflows/ci.yml"], "")
            .is_err()
    );

    let repo = TempDir::new().unwrap();
    let base = init_base_repo(repo.path());
    let s1 = commit_branch_change(repo.path(), &base, "pr-1", "x.txt", "ok\n");
    let s2 = commit_branch_change(repo.path(), &base, "pr-2", "y.txt", "bad\n");
    let candidates = vec![
        TrainSlice {
            pr_number: 1,
            pr_url: "https://github.com/example/orbis/pull/1".into(),
            head_sha: s1,
            title: "clean".into(),
            priority: 1,
        },
        TrainSlice {
            pr_number: 2,
            pr_url: "https://github.com/example/orbis/pull/2".into(),
            head_sha: s2,
            title: "bad".into(),
            priority: 2,
        },
    ];
    let plan = watcher
        .plan_merge_train(repo.path(), &base, &candidates)
        .unwrap()
        .plan;
    assert_eq!(plan.ordered_slices.len(), 2);
    let outcome = watcher
        .build_merge_train(repo.path(), &plan, |_commit, slices| {
            if slices.iter().any(|s| s.pr_number == 2) {
                Err("pr 2 failed".into())
            } else {
                Ok(())
            }
        })
        .unwrap()
        .outcome;
    assert_eq!(outcome.status, TrainBuildStatus::Passed);
    assert_eq!(outcome.included_slices.len(), 1);
    assert_eq!(outcome.included_slices[0].pr_number, 1);
    assert_eq!(outcome.dropped_slices.len(), 1);
    assert_eq!(outcome.dropped_slices[0].slice.pr_number, 2);
}

#[test]
fn ci_metrics_deduplicate_watches_and_replayed_results_across_restarts() {
    use crate::analytics_sqlite::AnalyticsStore;
    let dir = crate::storage::tests::TempDir::new("pr-watch-replayed");
    for _ in 0..2 {
        let gh = Arc::new(FakeGh::default());
        for checks in [pending(), failing(), passing()] {
            for _ in 0..2 {
                gh.push_view(URL, Ok(view("OPEN", "abc", checks.clone(), "")));
            }
        }
        let watcher = PrWatcher::new(gh, Arc::new(WakeInbox::new()), Some(dir.path())).unwrap();
        for thread in ["thr_one", "thr_two"] {
            watcher.watch(URL, Some(thread), now()).unwrap();
        }
        for minute in 1..=2 {
            assert_eq!(watcher.tick(now() + chrono::Duration::minutes(minute)).errors, 0);
        }
        watcher.analytics.as_ref().unwrap().emitter().flush_for_test();
        for thread in ["thr_one", "thr_two"] {
            watcher.unwatch(&watch_id(&parse_pr_url(URL).unwrap(), Some(thread))).unwrap();
        }
    }
    let counts = AnalyticsStore::for_state_dir(dir.path()).with_ro(|conn| {
        Ok(conn.query_row("SELECT sum(sample_count),sum(error_count) FROM rollup_1h", [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))?)
    }).unwrap();
    assert_eq!(counts, Some((2, 1)));
}

#[test]
fn watched_cycle_uses_github_times_even_when_first_seen_after_merge() {
    let dir = crate::storage::tests::TempDir::new("pr-watch-cycle");
    let gh = Arc::new(FakeGh::default());
    let mut merged = view("MERGED", "abc", passing(), "APPROVED");
    merged["createdAt"] = json!("2026-12-08T00:00:00Z");
    merged["mergedAt"] = json!("2026-12-08T01:00:00Z");
    merged["closedAt"] = json!("2026-12-09T01:00:00Z");
    gh.push_view(URL, Ok(merged));
    let watcher = PrWatcher::new(gh, Arc::new(WakeInbox::new()), Some(dir.path())).unwrap();
    watcher.watch(URL, None, now()).unwrap();
    watcher.analytics.as_ref().unwrap().emitter().flush_for_test();
    let sc = crate::analytics_sqlite::AnalyticsStore::for_state_dir(dir.path())
        .query_scorecard(&crate::analytics_sqlite::ScorecardQuery {
            window_label: "day".into(), start_day: 20261208, end_day: 20261208,
            repo: None, group_by: crate::analytics_sqlite::GroupBy::None,
        }).unwrap();
    assert_eq!(sc.data_completeness.merged_prs, 1);
    assert!((54..=66).contains(&sc.cycle_time_minutes.p50.unwrap()));
}

#[test]
fn pr_watcher_wires_guarded_draft_git_tree_metamorphic_gate_and_oscillation_halt() {
    use crate::ci_heal::{
        DenialReason, DiagnosticAnchor, Ltl3Verdict, MetamorphicViolation, RepairDenialReason,
        RepairDraftOutcome,
    };
    use crate::merge_train::test_repo::{TempDir, run_git};
    use crate::pr_watch::PrRepairCandidate;
    use fw_core::slot_refill::ProviderGateDecision;

    let repo = TempDir::new().unwrap();
    run_git(repo.path(), &["init", "-b", "dev"]);
    std::fs::create_dir_all(repo.path().join("src")).unwrap();
    std::fs::write(repo.path().join("src/auth.rs"), "pub fn check() -> bool {\n    false\n}\n").unwrap();
    std::fs::write(repo.path().join("src/extra.rs"), "pub fn extra() -> i32 {\n    1\n}\n").unwrap();
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "base"]);
    let sha_base = run_git(repo.path(), &["rev-parse", "HEAD"]);

    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("OPEN", &sha_base, failing(), "")));
    let (watcher, _) = watcher(gh.clone());
    let id = watcher.watch(URL, None, now()).unwrap()["id"].as_str().unwrap().to_owned();

    let anchor_auth = DiagnosticAnchor { path: "src/auth.rs".into(), line: Some(2), column: None };

    // 1. Hallucinated anchor against real git tree is rejected by MR3.
    let bad_anchor = DiagnosticAnchor { path: "src/ghost.rs".into(), line: Some(1), column: None };
    let clean_diff = "diff --git a/src/auth.rs b/src/auth.rs\n\
                      --- a/src/auth.rs\n\
                      +++ b/src/auth.rs\n\
                      @@ -1,3 +1,3 @@\n\
                       pub fn check() -> bool {\n\
                      -    false\n\
                      +    true\n\
                       }\n";
    let ghost_res = watcher
        .ci_heal_verify_repair(
            &id,
            &PrRepairCandidate {
                repo_root: repo.path(),
                git_rev: None,
                line_counts: &[("src/auth.rs", 3)],
                changed_paths: &["src/auth.rs"],
                unified_diff: clean_diff,
                anchors: &[bad_anchor],
                baseline_failing_tests: &["auth::check"],
                post_repair_failing_tests: &[],
            },
            now(),
        )
        .unwrap();
    assert!(matches!(ghost_res, Err(MetamorphicViolation::Mr3InvalidAnchor { .. })));

    // 2. Attempt A (`base -> A`) passes MR1–MR3 safety even when `auth::check` is still listed
    //    in `post_repair_failing_tests`; pure `verify` never persists failed states on its own,
    //    so calling `verify` twice in a row does NOT trigger `IdenticalReplay` or halt oscillation!
    std::fs::write(repo.path().join("src/auth.rs"), "pub fn check() -> bool {\n    true\n}\n").unwrap();
    let diff_base_to_a = format!("{}\n", run_git(repo.path(), &["diff"]));
    let cand_a = PrRepairCandidate {
        repo_root: repo.path(),
        git_rev: None,
        line_counts: &[("src/auth.rs", 3)],
        changed_paths: &["src/auth.rs"],
        unified_diff: &diff_base_to_a,
        anchors: std::slice::from_ref(&anchor_auth),
        baseline_failing_tests: &["auth::check"],
        post_repair_failing_tests: &["auth::check"],
    };
    let rep_a1 = watcher
        .ci_heal_verify_repair(&id, &cand_a, now())
        .unwrap()
        .expect("first pure verify passes without recording failed state");
    let rep_a2 = watcher
        .ci_heal_verify_repair(&id, &cand_a, now())
        .unwrap()
        .expect("second pure verify also passes without IdenticalReplay");
    assert_eq!(rep_a1.ltl3_verdict, Ltl3Verdict::Inconclusive);
    assert_eq!(rep_a2.ltl3_verdict, Ltl3Verdict::Inconclusive);
    assert!(watcher.ci_heal_budget().state_for(URL).unwrap().is_none());

    // Explicitly record Attempt A's failure via `ci_heal_record_failed_repair` (no double-record).
    assert_eq!(
        watcher
            .ci_heal_record_failed_repair(&id, &diff_base_to_a, Some(repo.path()), now())
            .unwrap(),
        Ltl3Verdict::Inconclusive
    );
    assert_eq!(
        watcher.ci_heal_budget().state_for(URL).unwrap().unwrap().repair_state_hashes.len(),
        1
    );

    // Commit A and advance watched PR to sha_a.
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "A"]);
    let sha_a = run_git(repo.path(), &["rev-parse", "HEAD"]);
    lock(&gh.views).insert(URL.into(), VecDeque::from([Ok(view("OPEN", &sha_a, failing(), ""))]));
    watcher.tick(now() + chrono::Duration::seconds(5));

    // 3. Attempt B (`A -> B` touching `src/extra.rs`) also fails CI, recorded via `ci_heal_record_failed_repair`.
    std::fs::write(repo.path().join("src/extra.rs"), "pub fn extra() -> i32 {\n    2\n}\n").unwrap();
    let diff_a_to_b = format!("{}\n", run_git(repo.path(), &["diff"]));
    assert_eq!(
        watcher
            .ci_heal_record_failed_repair(&id, &diff_a_to_b, Some(repo.path()), now())
            .unwrap(),
        Ltl3Verdict::Inconclusive
    );
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "B"]);
    let sha_b = run_git(repo.path(), &["rev-parse", "HEAD"]);
    lock(&gh.views).insert(URL.into(), VecDeque::from([Ok(view("OPEN", &sha_b, failing(), ""))]));
    watcher.tick(now() + chrono::Duration::seconds(10));

    // 4. Attempt 3 (`B -> A` reverting `src/extra.rs` back to `1`) hits MR2 oscillation in pure `verify`
    //    without mutating persisted halt state until `ci_heal_record_failed_repair` persists the failure.
    std::fs::write(repo.path().join("src/extra.rs"), "pub fn extra() -> i32 {\n    1\n}\n").unwrap();
    let diff_b_to_a = format!("{}\n", run_git(repo.path(), &["diff"]));
    let anchor_extra = DiagnosticAnchor { path: "src/extra.rs".into(), line: Some(2), column: None };
    let cand_b_to_a = PrRepairCandidate {
        repo_root: repo.path(),
        git_rev: None,
        line_counts: &[("src/extra.rs", 3)],
        changed_paths: &["src/extra.rs"],
        unified_diff: &diff_b_to_a,
        anchors: &[anchor_extra],
        baseline_failing_tests: &["auth::check"],
        post_repair_failing_tests: &[],
    };
    let osc_res1 = watcher.ci_heal_verify_repair(&id, &cand_b_to_a, now()).unwrap();
    let osc_res2 = watcher.ci_heal_verify_repair(&id, &cand_b_to_a, now()).unwrap();
    assert!(matches!(osc_res1, Err(MetamorphicViolation::Mr2StateOscillation { .. })));
    assert!(matches!(osc_res2, Err(MetamorphicViolation::Mr2StateOscillation { .. })));
    assert!(!watcher.ci_heal_budget().state_for(URL).unwrap().unwrap().oscillation_halted);

    assert_eq!(
        watcher
            .ci_heal_record_failed_repair(&id, &diff_b_to_a, Some(repo.path()), now())
            .unwrap(),
        Ltl3Verdict::False
    );
    assert!(watcher.ci_heal_budget().state_for(URL).unwrap().unwrap().oscillation_halted);

    // 5. Advisory endpoint and guarded repair drafter both surface the persisted LTL3 halt
    //    without spending any repair budget slot.
    let advice = watcher.ci_heal_advise(&id, "error: clippy::needless_return").unwrap();
    assert_eq!(advice["ltl3_verdict"], "false");
    assert_eq!(advice["oscillation_halted"], true);

    let draft = watcher
        .ci_heal_draft_repair(
            &id,
            "error: clippy::needless_return",
            "rust-clippy",
            ProviderGateDecision::Allow,
            Some(5),
            now(),
        )
        .unwrap();
    assert_eq!(
        draft,
        RepairDraftOutcome::Denied {
            denial: RepairDenialReason::BudgetDenied { reason: DenialReason::OscillationHalted }
        }
    );
    assert_eq!(watcher.ci_heal_budget().state_for(URL).unwrap().unwrap().repair_attempts, 0);
}
