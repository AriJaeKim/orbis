use super::*;
use crate::analytics_sqlite::{
    DailyUsageFact, HostSampleFact, PrOutcomeFact, PrOutcomeKind, ReviewOutcomeFact,
    ReviewVerdict, day_range_to_utc_ms,
};
use crate::storage::tests::TempDir;
use flate2::read::GzDecoder;
use std::io::Read;

fn test_head<'a>(path: &'a str, query: Option<&'a str>) -> Head<'a> {
    Head {
        tls_group: "", secure_cookie: false, host: Some("127.0.0.1"), origin: None,
        method: "GET", path, query, range: None, if_range: None, if_match: None, if_none_match: None,
        if_modified_since: None, authorization: None, cookie: None, accept: None,
        accept_encoding: None, last_event_id: None, fw_run_id: None, content_type: None,
        content_length: None, body_start: 0, body: &[],
    }
}

#[test]
fn csv_neutralizes_all_cwe_1236_prefixes_and_scrubs_pii() {
    let home = ["C:\\", "Users\\", "ExampleUser"].concat();
    let tok = ["sk-", "ant-api03-", "A1b2C3d4E5f6G7h8I9j0"].concat();
    let email = ["alice.dev", "@example.org"].concat();
    for payload in ["=CMD|' /C calc'!A0", "+1+1", "-2+3", "@SUM(1+1)", "\t=HYPERLINK(\"http://evil\")", "\r=1+1", "\n=1+1", "   =2+2"] {
        let cell = sanitize_csv_text_cell(payload, Some(&home));
        assert!(cell.starts_with("\"'") && cell.ends_with('"'), "not neutralized for {payload:?}: {cell}");
    }
    let dirty = format!("=leak {tok} {email} {home}\\secret.txt 100.88.12.34 devbox.tailnet.ts.net");
    let cell = sanitize_csv_text_cell(&dirty, Some(&home));
    assert!(cell.starts_with("\"'"));
    assert!(!cell.contains(&tok) && !cell.contains(&email) && !cell.contains("ExampleUser"));
    assert!(!cell.contains("100.88.12.34") && !cell.contains("devbox.tailnet.ts.net"));
    assert!(cell.contains("<redacted>") && cell.contains("<email>") && cell.contains("<tailscale>"));
}

#[test]
fn scorecard_csv_json_gzip_and_jst_weekly_digest_end_to_end() {
    let dir = TempDir::new("fw-analytics-routes");
    let store = AnalyticsStore::for_state_dir(dir.path());
    let now = DateTime::parse_from_rfc3339("2026-12-25T16:30:00Z").unwrap().with_timezone(&Utc);
    let day_ms = day_range_to_utc_ms(20261225, 20261225).unwrap().0 + 3_600_000;
    store.record_pr_outcome(&PrOutcomeFact {
        repo: "orbis".into(), pr_number: 77, wave: "w3".into(), author_provider: "anthropic".into(),
        author_model: "claude-opus-5-6".into(), task_class: "rust".into(), outcome: PrOutcomeKind::Merged,
        opened_ms: Some(day_ms - 1_800_000), ready_ms: Some(day_ms - 1_200_000), first_review_ms: Some(day_ms - 600_000),
        closed_ms: day_ms, review_rounds: 1, first_pass_accept: true, rework_commits_72h: Some(0),
        ci_runs_total: 2, ci_reruns_passed: Some(1), ci_flake_delay_ms: Some(12_000), repair_attempts: 0,
        tokens_processed: 40_000, cost_micro_usd: 800_000, cost_complete: true,
    }).unwrap();
    store.record_daily_usage(&DailyUsageFact {
        day_utc: 20261225, repo: "orbis".into(), wave: "w3".into(), provider: "anthropic".into(),
        model: "claude-opus-5-6".into(), task_class: "rust".into(), tokens_in: 10_000,
        tokens_cached: 5_000, tokens_write: 20_000, tokens_out: 1_000, tokens_reason: 0,
        cost_micro_usd: 100_000, cache_save_micro_usd: -1_250_000, unpriced_tokens: 0,
    }).unwrap();
    store.record_review_outcome(&ReviewOutcomeFact {
        review_id: "r1".into(), ts_ms: day_ms, repo: "orbis".into(), wave: "w3".into(),
        author_provider: "anthropic".into(), author_model: "claude-opus-5-6".into(),
        author_family: "claude".into(), reviewer_family: "gemini".into(), task_class: "rust".into(),
        round_num: 1, coverage_complete: true, verdict: ReviewVerdict::Accept, turnaround_min: 10,
    }).unwrap();
    store.record_host_sample(&HostSampleFact {
        ts_ms: day_ms, node: "node_1".into(), ram_pct: 88.0, cpu_pct: 60.0,
        weight_bp: 100, heavy_jobs_cnt: 2, guard_breached: true, peer_idle: Some(true),
    }).unwrap();

    let resp = respond_fleet_scorecard(&test_head(ANALYTICS_SCORECARD_PATH, Some("window=7d&group_by=model")), Some(&store), None, now);
    assert_eq!(resp.status, 200);
    let parsed: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(parsed["schema_version"], SCHEMA_VERSION);
    assert_eq!(parsed["kpis"]["cache_net_savings_usd"], -1.25);

    let csv_resp = respond_analytics_export(&test_head(ANALYTICS_EXPORT_PATH, Some("format=csv&window=7d&group_by=model")), Some(&store), None, now);
    assert_eq!(csv_resp.status, 200);
    let csv_text = String::from_utf8(csv_resp.body).unwrap();
    assert!(csv_text.contains(",-1.250000,"), "negative numeric altered: {csv_text}");

    let gz_resp = respond_analytics_export(&test_head(ANALYTICS_EXPORT_PATH, Some("format=json&window=7d&gzip=1")), Some(&store), None, now);
    assert_eq!(gz_resp.status, 200);
    assert_eq!(gz_resp.header("Content-Encoding"), Some("gzip"));
    assert_eq!(gz_resp.header("X-Content-SHA256"), Some(hex::encode(Sha256::digest(&gz_resp.body)).as_str()));
    let mut plain = String::new();
    GzDecoder::new(gz_resp.body.as_slice()).read_to_string(&mut plain).unwrap();
    assert!(serde_json::from_str::<Value>(&plain).is_ok());

    let dig = respond_weekly_digest(&test_head(ANALYTICS_WEEKLY_DIGEST_PATH, None), Some(&store), None, now);
    assert_eq!(dig.status, 200);
    let md = String::from_utf8(dig.body).unwrap();
    assert!(md.contains("2026-12-20..2026-12-26 (JST, UTC+9)"), "digest: {md}");
    assert!(md.contains("insufficient_n (n=1)") && md.contains("ci_flake_delay"));

    assert_eq!(respond_fleet_scorecard(&test_head(ANALYTICS_SCORECARD_PATH, Some("window=365d")), Some(&store), None, now).status, 400);
    assert_eq!(respond_fleet_scorecard(&test_head(ANALYTICS_SCORECARD_PATH, None), None, None, now).status, 503);
}

#[test]
fn single_host_has_unknown_fairness_and_mixed_peer_coverage_is_unknown() {
    let dir = TempDir::new("analytics-single-host");
    let store = AnalyticsStore::for_state_dir(dir.path());
    let mut sample = HostSampleFact {
        ts_ms: day_range_to_utc_ms(20261225, 20261225).unwrap().0, node: "local".into(),
        ram_pct: 91., cpu_pct: 40., weight_bp: 100, heavy_jobs_cnt: 0,
        guard_breached: true, peer_idle: Some(false),
    };
    let q = ScorecardQuery {
        window_label: "day".into(), start_day: 20261225, end_day: 20261225,
        repo: None, group_by: GroupBy::None,
    };
    store.record_host_sample(&sample).unwrap();
    let sc = store.query_scorecard(&q).unwrap();
    assert_eq!(sc.data_completeness.hosts_sampled, 1);
    assert_eq!(sc.kpis.load_balance_jain_index, None);
    assert_eq!(sc.kpis.guard_breach_asymmetry_pct, Some(0.0));
    let md = render_weekly_digest_jst(&store, Some(20261226), None, Utc::now()).unwrap();
    assert!(md.lines().any(|line| line.starts_with("| Jain Fairness |") && line.ends_with("| UNKNOWN |")));
    sample.peer_idle = None;
    store.record_host_sample(&sample).unwrap();
    assert_eq!(store.query_scorecard(&q).unwrap().kpis.guard_breach_asymmetry_pct, None);
}

#[test]
fn jst_week_uses_exact_midnights_for_facts_hosts_and_bottlenecks() {
    let dir = TempDir::new("analytics-jst");
    let store = AnalyticsStore::for_state_dir(dir.path());
    let ms = |time| DateTime::parse_from_rfc3339(time).unwrap().timestamp_millis();
    let start = ms("2026-12-19T15:00:00Z");
    let next = ms("2026-12-26T15:00:00Z");
    for (id, ts, inside) in [(1, start - 1, false), (2, start, true), (3, next - 1, true), (4, next, false)] {
        let repo = if inside { "inside" } else { "outside" };
        store.record_pr_outcome(&PrOutcomeFact {
            repo: repo.into(), pr_number: id, wave: "w".into(), author_provider: "p".into(),
            author_model: repo.into(), task_class: "rust".into(), outcome: PrOutcomeKind::Merged,
            opened_ms: None, ready_ms: None, first_review_ms: None, closed_ms: ts,
            review_rounds: 1, first_pass_accept: inside, rework_commits_72h: Some(0),
            ci_runs_total: 2, ci_reruns_passed: Some(1),
            ci_flake_delay_ms: Some(if inside { 10 } else { 900 }), repair_attempts: 0,
            tokens_processed: if inside { 7 } else { 999 }, cost_micro_usd: 200_000, cost_complete: true,
        }).unwrap();
        store.record_review_outcome(&ReviewOutcomeFact {
            review_id: id.to_string(), ts_ms: ts, repo: repo.into(), wave: "w".into(),
            author_provider: "p".into(), author_model: repo.into(), author_family: "a".into(),
            reviewer_family: "b".into(), task_class: "rust".into(), round_num: 1, coverage_complete: true,
            verdict: if inside { ReviewVerdict::Accept } else { ReviewVerdict::Revise }, turnaround_min: 20,
        }).unwrap();
        store.record_host_sample(&HostSampleFact {
            ts_ms: ts, node: repo.into(), ram_pct: 40., cpu_pct: 55., weight_bp: 100,
            heavy_jobs_cnt: 1, guard_breached: !inside, peer_idle: Some(!inside),
        }).unwrap();
    }
    let md = render_weekly_digest_jst(&store, Some(20261226), None, Utc::now()).unwrap();
    for expected in ["Merged PRs: 2", "Hosts sampled: 1", "First-Pass ACCEPT | 100.0% | 0.0%",
        "20 ms total flake delay", "7 tok/PR", "insufficient_n (n=2)", "Rework Ratio | 0.00"] {
        assert!(md.contains(expected), "missing {expected} in {md}");
    }
    assert!(!md.contains("outside"), "{md}");
}
