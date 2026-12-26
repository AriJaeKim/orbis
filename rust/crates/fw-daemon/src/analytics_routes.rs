//! Analytics HTTP handlers, privacy-scrubbed CSV/JSON exports (CWE-1236 safe),
//! and deterministic zero-LLM JST (UTC+9) weekly Markdown digest.
#![forbid(unsafe_code)]

use crate::{
    analytics_sqlite::{
        AnalyticsError, AnalyticsStore, DimKind, HOST_SAMPLE_INTERVAL_SECS, day_range_to_utc_ms,
        day_utc_from_ms, load_dim_kind, merge_blob_into, naive_date_to_yyyymmdd,
        sanitize_dim_label, shift_day, yyyymmdd_to_naive_date,
    },
    http::{Head, Response, SCHEMA_VERSION, error, json_response},
};
use chrono::{DateTime, FixedOffset, Utc};
use flate2::{Compression, write::GzEncoder};
use fw_core::{
    quantile_sketch::{QuantileSketch, SketchScale},
    redact::{
        REDACTED_UNAVAILABLE, scrub_diagnostics_text_fail_closed,
        scrub_diagnostics_value_fail_closed,
    },
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    io::Write,
};

/// Canonical route paths (mounted in `http/` by Wave 3 Tail Integrator).
pub const ANALYTICS_SCORECARD_PATH: &str = "/v1/analytics/fleet-scorecard";
pub const ANALYTICS_EXPORT_PATH: &str = "/v1/analytics/export";
pub const ANALYTICS_WEEKLY_DIGEST_PATH: &str = "/v1/analytics/digest/weekly";
/// Hard cap on exported analytics payload bytes (2 MiB).
pub const MAX_ANALYTICS_EXPORT_BYTES: usize = 2 * 1024 * 1024;
const JST_OFFSET_SECS: i32 = 9 * 3600;
const MIN_ROUTING_SAMPLES: i64 = 5;
const SCRUB_MAX_DEPTH: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalyticsRouteError {
    BadRequest(&'static str),
    PayloadTooLarge,
    Unavailable,
}

impl From<AnalyticsError> for AnalyticsRouteError {
    fn from(err: AnalyticsError) -> Self {
        match err {
            AnalyticsError::InvalidInput => Self::BadRequest("invalid_analytics_query"),
            AnalyticsError::InvalidPath | AnalyticsError::StoreUnavailable => Self::Unavailable,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupBy { #[default] None, Model, Repo, TaskClass, Wave }

#[derive(Debug, Clone)]
pub struct ScorecardQuery {
    pub window_label: String, pub start_day: i32, pub end_day: i32,
    pub repo: Option<String>, pub group_by: GroupBy,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DataCompleteness {
    pub pr_outcomes_coverage: String, pub cost_complete: bool, pub unpriced_tokens: i64,
    pub hosts_sampled: u64, pub merged_prs: i64, pub abandoned_prs: i64,
    pub reviews_total: i64, pub ci_runs_total: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FleetKpis {
    pub first_pass_accept_rate: Option<f64>, pub rework_ratio: Option<f64>,
    pub tokens_per_merged_pr: Option<f64>, pub usd_per_merged_pr: Option<f64>,
    pub priced_usd_per_merged_pr: Option<f64>, pub cache_net_savings_usd: Option<f64>,
    pub cache_hit_pct: Option<f64>, pub ci_flake_delay_ms_total: Option<i64>,
    pub ci_flake_delay_ms_p50: Option<u64>, pub ci_flake_delay_ms_p95: Option<u64>,
    pub ci_flake_rate: Option<f64>, pub load_balance_jain_index: Option<f64>,
    pub guard_breach_asymmetry_pct: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuantileSummary { pub p50: Option<u64>, pub p95: Option<u64>, pub sample_count: u64 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BreakdownRow {
    pub group: String, pub merged_prs: i64, pub reviews_total: i64,
    pub first_pass_accept_rate: Option<f64>, pub rework_ratio: Option<f64>,
    pub tokens_per_merged_pr: Option<f64>, pub usd_per_merged_pr: Option<f64>,
    pub cache_net_savings_usd: Option<f64>, pub ci_flake_rate: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetScorecard {
    pub window_label: String, pub start_day: i32, pub end_day: i32,
    pub data_completeness: DataCompleteness, pub kpis: FleetKpis,
    pub cycle_time_minutes: QuantileSummary, pub review_turnaround_minutes: QuantileSummary,
    pub breakdown: Vec<BreakdownRow>,
}

pub(crate) fn empty_scorecard(q: &ScorecardQuery) -> FleetScorecard {
    FleetScorecard {
        window_label: q.window_label.clone(), start_day: q.start_day, end_day: q.end_day,
        data_completeness: DataCompleteness { pr_outcomes_coverage: "none".into(), ..DataCompleteness::default() },
        kpis: FleetKpis::default(), cycle_time_minutes: QuantileSummary::default(),
        review_turnaround_minutes: QuantileSummary::default(), breakdown: Vec::new(),
    }
}

pub(crate) fn build_kpis(
    v: &[i64; 17], flk: &QuantileSketch, jain: Option<f64>, asym: Option<f64>, cost_ok: bool,
) -> FleetKpis {
    let (merged, tok, c_den) = (v[0], v[2] + v[3] + v[4] + v[5] + v[6], v[2] + v[3]);
    let priced_usd = (merged > 0 && v[7] > 0).then_some((v[7] as f64) / 1_000_000.0 / (merged as f64));
    FleetKpis {
        first_pass_accept_rate: (v[10] > 0).then_some((v[11] as f64) / (v[10] as f64)),
        rework_ratio: (merged > 0).then_some(((v[12] as f64) + (v[13] as f64)) / (merged as f64)),
        tokens_per_merged_pr: (merged > 0 && tok > 0).then_some((tok as f64) / (merged as f64)),
        usd_per_merged_pr: if cost_ok { priced_usd } else { None },
        priced_usd_per_merged_pr: priced_usd,
        cache_net_savings_usd: (c_den + v[4] > 0 || v[8] != 0).then_some((v[8] as f64) / 1_000_000.0),
        cache_hit_pct: (c_den > 0).then_some(100.0 * (v[3] as f64) / (c_den as f64)),
        ci_flake_delay_ms_total: (v[14] > 0).then_some(v[16]),
        ci_flake_delay_ms_p50: flk.p50(), ci_flake_delay_ms_p95: flk.p95(),
        ci_flake_rate: (v[14] > 0).then_some((v[15] as f64) / (v[14] as f64)),
        load_balance_jain_index: jain, guard_breach_asymmetry_pct: asym,
    }
}

impl AnalyticsStore {
    pub fn query_scorecard(&self, query: &ScorecardQuery) -> Result<FleetScorecard, AnalyticsError> {
        let (start_ms, end_ms) =
            day_range_to_utc_ms(query.start_day, query.end_day).ok_or(AnalyticsError::InvalidInput)?;
        let res = self.with_ro(|conn| {
            let repo_id_filter = match query.repo.as_deref() {
                Some(lbl) => match conn
                    .query_row(
                        "SELECT id FROM dim_dict WHERE kind=?1 AND label=?2",
                        params![DimKind::Repo as i64, sanitize_dim_label(lbl)],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?
                {
                    Some(id) => Some(id),
                    None => return Ok(empty_scorecard(query)),
                },
                None => None,
            };
            let dim_labels = match query.group_by {
                GroupBy::None => HashMap::new(),
                GroupBy::Model => load_dim_kind(conn, DimKind::Model)?,
                GroupBy::Repo => load_dim_kind(conn, DimKind::Repo)?,
                GroupBy::TaskClass => load_dim_kind(conn, DimKind::TaskClass)?,
                GroupBy::Wave => load_dim_kind(conn, DimKind::Wave)?,
            };
            let (mut agg, mut groups) = ([0i64; 17], BTreeMap::<i64, [i64; 17]>::new());
            let (mut flk, mut cyc, mut rev) = (
                QuantileSketch::with_scale(SketchScale::WideLatencyMs),
                QuantileSketch::with_scale(SketchScale::CycleMinutes),
                QuantileSketch::with_scale(SketchScale::CycleMinutes),
            );
            let mut stmt = conn.prepare_cached(
                "SELECT repo_id,wave_id,model_id,task_class_id,pr_merged,pr_abandoned,tokens_in,\
                 tokens_cached,tokens_write,tokens_out,tokens_reason,cost_micro_usd,\
                 cache_save_micro_usd,unpriced_tokens,reviews_total,reviews_first_accept,\
                 reviews_revise,rework_commits_72h,ci_runs_total,ci_rerun_pass_same_sha,\
                 ci_flake_delay_ms,ci_flake_hist_blob,cycle_hist_blob,review_hist_blob \
                 FROM rollup_1d WHERE day_utc BETWEEN ?1 AND ?2",
            )?;
            let mut rows = stmt.query(params![query.start_day, query.end_day])?;
            while let Some(r) = rows.next()? {
                let repo_id: i64 = r.get(0)?;
                if repo_id_filter.is_some_and(|want| want != repo_id) { continue; }
                let mut row = [0i64; 17];
                for (i, slot) in row.iter_mut().enumerate() { *slot = r.get(4 + i).unwrap_or(0); }
                for (a, b) in agg.iter_mut().zip(row.iter()) { *a += *b; }
                merge_blob_into(&mut flk, r.get::<_, Vec<u8>>(21).ok());
                merge_blob_into(&mut cyc, r.get::<_, Vec<u8>>(22).ok());
                merge_blob_into(&mut rev, r.get::<_, Vec<u8>>(23).ok());
                let gk = match query.group_by {
                    GroupBy::None => None, GroupBy::Wave => r.get(1).ok(),
                    GroupBy::Model => r.get(2).ok(), GroupBy::TaskClass => r.get(3).ok(),
                    GroupBy::Repo => Some(repo_id),
                };
                if let Some(id) = gk {
                    let entry = groups.entry(id).or_insert([0i64; 17]);
                    for (a, b) in entry.iter_mut().zip(row.iter()) { *a += *b; }
                }
            }
            let (hosts, jain, asym) = query_host_fairness(conn, start_ms, end_ms)?;
            let tot_tok = agg[2] + agg[3] + agg[4] + agg[5] + agg[6];
            let cost_ok = agg[9] == 0 && (agg[7] > 0 || tot_tok == 0);
            let cov = if agg[0] + agg[1] == 0 { "none" } else if cost_ok { "complete" } else { "partial" };
            let empty_f = QuantileSketch::with_scale(SketchScale::WideLatencyMs);
            let mut breakdown: Vec<BreakdownRow> = groups.into_iter().map(|(id, g)| {
                let gk = build_kpis(&g, &empty_f, None, None, g[9] == 0);
                BreakdownRow {
                    group: dim_labels.get(&id).cloned().unwrap_or_else(|| format!("id_{id}")),
                    merged_prs: g[0], reviews_total: g[10], first_pass_accept_rate: gk.first_pass_accept_rate,
                    rework_ratio: gk.rework_ratio, tokens_per_merged_pr: gk.tokens_per_merged_pr,
                    usd_per_merged_pr: gk.usd_per_merged_pr, cache_net_savings_usd: gk.cache_net_savings_usd,
                    ci_flake_rate: gk.ci_flake_rate,
                }
            }).collect();
            breakdown.sort_by(|a, b| a.group.cmp(&b.group));
            Ok(FleetScorecard {
                window_label: query.window_label.clone(), start_day: query.start_day, end_day: query.end_day,
                data_completeness: DataCompleteness {
                    pr_outcomes_coverage: cov.into(), cost_complete: cost_ok, unpriced_tokens: agg[9],
                    hosts_sampled: hosts, merged_prs: agg[0], abandoned_prs: agg[1],
                    reviews_total: agg[10], ci_runs_total: agg[14],
                },
                kpis: build_kpis(&agg, &flk, jain, asym, cost_ok),
                cycle_time_minutes: QuantileSummary { p50: cyc.p50(), p95: cyc.p95(), sample_count: cyc.count() },
                review_turnaround_minutes: QuantileSummary { p50: rev.p50(), p95: rev.p95(), sample_count: rev.count() },
                breakdown,
            })
        })?;
        Ok(res.unwrap_or_else(|| empty_scorecard(query)))
    }
}

fn query_host_fairness(conn: &Connection, start_ms: i64, end_ms: i64) -> Result<(u64, Option<f64>, Option<f64>), AnalyticsError> {
    let mut stmt = conn.prepare_cached(
        "SELECT node_id,SUM(samples),SUM(sum_ram_bp),SUM(sum_cpu_bp),AVG(weight_bp),SUM(peer_idle_s) \
         FROM host_balance_1h WHERE hour_ms BETWEEN ?1 AND ?2 GROUP BY node_id",
    )?;
    let mut rows = stmt.query(params![start_ms, end_ms])?;
    let (mut loads, mut tot_s, mut tot_idle) = (Vec::new(), 0i64, 0i64);
    while let Some(r) = rows.next()? {
        let s: i64 = r.get(1).unwrap_or(0);
        if s <= 0 { continue; }
        let avg = ((r.get::<_, i64>(2).unwrap_or(0) + r.get::<_, i64>(3).unwrap_or(0)) as f64) / (2.0 * (s as f64));
        loads.push(avg / r.get::<_, f64>(4).unwrap_or(100.0).max(1.0));
        tot_s += s; tot_idle += r.get::<_, i64>(5).unwrap_or(0);
    }
    let n = loads.len() as u64;
    if n == 0 { return Ok((0, None, None)); }
    let (su, su2): (f64, f64) = (loads.iter().sum(), loads.iter().map(|u| u * u).sum());
    let jain = (su2 > 0.0).then_some((su * su) / ((n as f64) * su2));
    let secs = (tot_s * HOST_SAMPLE_INTERVAL_SECS) as f64;
    Ok((n, jain, (secs > 0.0).then_some((100.0 * (tot_idle as f64) / secs).min(100.0))))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat { Json, Csv }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportOptions { pub format: ExportFormat, pub gzip: bool }

/// Parse `window=7d|30d|90d`, optional `repo`, `group_by`, `format`, and `gzip`.
pub fn parse_scorecard_query(
    raw_query: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(ScorecardQuery, ExportOptions), AnalyticsRouteError> {
    let (mut window, mut repo, mut group_by) = ("30d", None, GroupBy::None);
    let (mut format, mut gzip) = (ExportFormat::Json, false);
    if let Some(q) = raw_query && !q.is_empty() {
        for pair in q.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').ok_or(AnalyticsRouteError::BadRequest("invalid_query_param"))?;
            match k {
                "window" => window = match v {
                    "7d" => "7d", "30d" => "30d", "90d" => "90d",
                    _ => return Err(AnalyticsRouteError::BadRequest("invalid_window")),
                },
                "repo" => {
                    let v = crate::workspace_routes::percent_decode(v)
                        .map_err(|_| AnalyticsRouteError::BadRequest("invalid_repo"))?;
                    if v.is_empty() || v.len() > 128
                        || !v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
                    {
                        return Err(AnalyticsRouteError::BadRequest("invalid_repo"));
                    }
                    repo = Some(v);
                }
                "group_by" => group_by = match v {
                    "none" => GroupBy::None, "model" => GroupBy::Model, "repo" => GroupBy::Repo,
                    "task_class" => GroupBy::TaskClass, "wave" => GroupBy::Wave,
                    _ => return Err(AnalyticsRouteError::BadRequest("invalid_group_by")),
                },
                "format" => format = match v {
                    "json" => ExportFormat::Json, "csv" => ExportFormat::Csv,
                    _ => return Err(AnalyticsRouteError::BadRequest("invalid_format")),
                },
                "gzip" => gzip = match v {
                    "0" | "false" => false, "1" | "true" => true,
                    _ => return Err(AnalyticsRouteError::BadRequest("invalid_gzip")),
                },
                _ => return Err(AnalyticsRouteError::BadRequest("unknown_query_param")),
            }
        }
    }
    let end_day = day_utc_from_ms(now.timestamp_millis());
    let span: i64 = match window { "7d" => 6, "90d" => 89, _ => 29 };
    let start_day = shift_day(end_day, -span).ok_or(AnalyticsRouteError::BadRequest("invalid_date_window"))?;
    Ok((
        ScorecardQuery { window_label: window.to_owned(), start_day, end_day, repo, group_by },
        ExportOptions { format, gzip },
    ))
}

/// Compute the canonical `/v1/analytics/fleet-scorecard` JSON payload.
pub fn fleet_scorecard(
    store: &AnalyticsStore,
    query: &ScorecardQuery,
    home_dir: Option<&str>,
) -> Result<Value, AnalyticsRouteError> {
    let sc = store.query_scorecard(query)?;
    Ok(scrub_json_value(scorecard_to_value(&sc), home_dir))
}

fn scorecard_to_value(sc: &FleetScorecard) -> Value {
    json!({
        "schema_version": SCHEMA_VERSION,
        "window": { "label": sc.window_label, "start_day": sc.start_day, "end_day": sc.end_day, "tz": "UTC" },
        "data_completeness": sc.data_completeness,
        "kpis": sc.kpis,
        "cycle_time_minutes": sc.cycle_time_minutes,
        "review_turnaround_minutes": sc.review_turnaround_minutes,
        "breakdown": sc.breakdown,
    })
}

/// Scrub secrets, emails, user-home paths, Tailscale CGNAT IPs (`100.64.0.0/10`), and `.ts.net` names.
#[must_use]
pub fn scrub_analytics_text(raw: &str, home_dir: Option<&str>) -> String {
    scrub_tailscale_tokens(&scrub_diagnostics_text_fail_closed(raw, home_dir))
}

fn scrub_tailscale_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut tok = String::new();
    let flush = |t: &mut String, dst: &mut String| {
        if !t.is_empty() {
            dst.push_str(if is_tailscale_host_or_ip(t) { "<tailscale>" } else { t.as_str() });
            t.clear();
        }
    };
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-') { tok.push(ch); }
        else { flush(&mut tok, &mut out); out.push(ch); }
    }
    flush(&mut tok, &mut out);
    out
}

fn is_tailscale_host_or_ip(tok: &str) -> bool {
    let trimmed = tok.trim_matches('.');
    if trimmed.to_ascii_lowercase().ends_with(".ts.net") { return true; }
    let mut p = trimmed.split('.');
    let (Some(a), Some(b), Some(c), Some(d), None) = (p.next(), p.next(), p.next(), p.next(), p.next()) else {
        return false;
    };
    matches!((a.parse::<u8>(), b.parse::<u8>(), c.parse::<u8>(), d.parse::<u8>()), (Ok(100), Ok(64..=127), Ok(_), Ok(_)))
}

fn scrub_json_value(value: Value, home_dir: Option<&str>) -> Value {
    scrub_diagnostics_value_fail_closed(|| Ok::<Value, std::convert::Infallible>(scrub_val_rec(value, home_dir, 0)))
}

fn scrub_val_rec(value: Value, home_dir: Option<&str>, depth: usize) -> Value {
    if depth >= SCRUB_MAX_DEPTH { return Value::String(REDACTED_UNAVAILABLE.to_owned()); }
    match value {
        Value::String(s) => Value::String(scrub_analytics_text(&s, home_dir)),
        Value::Array(arr) => Value::Array(arr.into_iter().map(|v| scrub_val_rec(v, home_dir, depth + 1)).collect()),
        Value::Object(map) => {
            let mut clean = Map::with_capacity(map.len());
            for (k, v) in map { clean.insert(scrub_analytics_text(&k, home_dir), scrub_val_rec(v, home_dir, depth + 1)); }
            Value::Object(clean)
        }
        other => other,
    }
}

/// Neutralize spreadsheet formula prefixes (CWE-1236: `=`, `+`, `-`, `@`, `\t`, `\r`, `\n`),
/// scrub PII/secrets/home paths, and apply RFC 4180 quoting for text CSV cells.
#[must_use]
pub fn sanitize_csv_text_cell(raw: &str, home_dir: Option<&str>) -> String {
    let scrubbed = scrub_analytics_text(raw, home_dir);
    let first_byte = scrubbed.as_bytes().first().copied();
    let first_non_space = scrubbed.as_bytes().iter().copied().find(|b| *b != b' ');
    let dangerous = |b: u8| matches!(b, b'=' | b'+' | b'-' | b'@' | b'\t' | b'\r' | b'\n');
    let neutralized = if first_byte.is_some_and(dangerous) || first_non_space.is_some_and(dangerous) {
        format!("'{scrubbed}")
    } else {
        scrubbed
    };
    format!("\"{}\"", neutralized.replace('"', "\"\""))
}

fn csv_f64(v: Option<f64>) -> String {
    match v { Some(x) if x.is_finite() => format!("{x:.6}"), _ => String::new() }
}
fn csv_u64(v: Option<u64>) -> String { v.map_or_else(String::new, |x| x.to_string()) }
fn csv_i64(v: Option<i64>) -> String { v.map_or_else(String::new, |x| x.to_string()) }

/// Produce a privacy-scrubbed JSON export of the fleet scorecard.
pub fn export_scorecard_json(
    store: &AnalyticsStore, query: &ScorecardQuery, home_dir: Option<&str>,
) -> Result<Vec<u8>, AnalyticsRouteError> {
    let bytes = serde_json::to_vec_pretty(&fleet_scorecard(store, query, home_dir)?)
        .map_err(|_| AnalyticsRouteError::Unavailable)?;
    if bytes.len() > MAX_ANALYTICS_EXPORT_BYTES { return Err(AnalyticsRouteError::PayloadTooLarge); }
    Ok(bytes)
}

/// Produce a privacy-scrubbed, 100% CWE-1236 safe RFC 4180 CSV export of the fleet scorecard.
pub fn export_scorecard_csv(
    store: &AnalyticsStore, query: &ScorecardQuery, home_dir: Option<&str>,
) -> Result<Vec<u8>, AnalyticsRouteError> {
    let sc = store.query_scorecard(query)?;
    let mut lines = Vec::with_capacity(2 + sc.breakdown.len());
    lines.push(
        concat!(
            "scope,group,window,start_day,end_day,merged_prs,abandoned_prs,reviews_total,",
            "first_pass_accept_rate,rework_ratio,tokens_per_merged_pr,usd_per_merged_pr,",
            "priced_usd_per_merged_pr,cache_net_savings_usd,cache_hit_pct,ci_flake_rate,",
            "ci_flake_delay_ms_total,ci_flake_delay_ms_p50,ci_flake_delay_ms_p95,",
            "load_balance_jain_index,guard_breach_asymmetry_pct"
        )
        .to_owned(),
    );
    lines.push(format!(
        "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
        sanitize_csv_text_cell("fleet", home_dir), sanitize_csv_text_cell("all", home_dir),
        sanitize_csv_text_cell(&sc.window_label, home_dir), sc.start_day, sc.end_day,
        sc.data_completeness.merged_prs, sc.data_completeness.abandoned_prs, sc.data_completeness.reviews_total,
        csv_f64(sc.kpis.first_pass_accept_rate), csv_f64(sc.kpis.rework_ratio),
        csv_f64(sc.kpis.tokens_per_merged_pr), csv_f64(sc.kpis.usd_per_merged_pr),
        csv_f64(sc.kpis.priced_usd_per_merged_pr), csv_f64(sc.kpis.cache_net_savings_usd),
        csv_f64(sc.kpis.cache_hit_pct), csv_f64(sc.kpis.ci_flake_rate),
        csv_i64(sc.kpis.ci_flake_delay_ms_total), csv_u64(sc.kpis.ci_flake_delay_ms_p50),
        csv_u64(sc.kpis.ci_flake_delay_ms_p95), csv_f64(sc.kpis.load_balance_jain_index),
        csv_f64(sc.kpis.guard_breach_asymmetry_pct),
    ));
    for row in &sc.breakdown { lines.push(format_breakdown_csv_row(&sc, row, home_dir)); }
    let body = format!("{}\r\n", lines.join("\r\n")).into_bytes();
    if body.len() > MAX_ANALYTICS_EXPORT_BYTES { return Err(AnalyticsRouteError::PayloadTooLarge); }
    Ok(body)
}

fn format_breakdown_csv_row(sc: &FleetScorecard, row: &BreakdownRow, home_dir: Option<&str>) -> String {
    format!(
        "{},{},{},{},{},{},,{},{},{},{},{},,{},,{},,,,,",
        sanitize_csv_text_cell("breakdown", home_dir), sanitize_csv_text_cell(&row.group, home_dir),
        sanitize_csv_text_cell(&sc.window_label, home_dir), sc.start_day, sc.end_day,
        row.merged_prs, row.reviews_total, csv_f64(row.first_pass_accept_rate),
        csv_f64(row.rework_ratio), csv_f64(row.tokens_per_merged_pr),
        csv_f64(row.usd_per_merged_pr), csv_f64(row.cache_net_savings_usd), csv_f64(row.ci_flake_rate),
    )
}

/// Deterministic, zero-LLM weekly fleet digest in JST (`UTC+9`).
pub fn render_weekly_digest_jst(
    store: &AnalyticsStore, end_day_jst: Option<i32>, home_dir: Option<&str>, now: DateTime<Utc>,
) -> Result<String, AnalyticsRouteError> {
    let jst = FixedOffset::east_opt(JST_OFFSET_SECS).ok_or(AnalyticsRouteError::Unavailable)?;
    let end_day = match end_day_jst {
        Some(d) => { yyyymmdd_to_naive_date(d).ok_or(AnalyticsRouteError::BadRequest("invalid_end_day"))?; d }
        None => naive_date_to_yyyymmdd(now.with_timezone(&jst).date_naive()),
    };
    let start_day = shift_day(end_day, -6).ok_or(AnalyticsRouteError::BadRequest("invalid_end_day"))?;
    let prev_end = shift_day(start_day, -1).ok_or(AnalyticsRouteError::BadRequest("invalid_end_day"))?;
    let prev_start = shift_day(prev_end, -6).ok_or(AnalyticsRouteError::BadRequest("invalid_end_day"))?;
    let cur = store.query_scorecard(&ScorecardQuery {
        window_label: "7d".into(), start_day, end_day, repo: None, group_by: GroupBy::Model,
    })?;
    let prev = store.query_scorecard(&ScorecardQuery {
        window_label: "7d".into(), start_day: prev_start, end_day: prev_end, repo: None, group_by: GroupBy::None,
    })?;
    let bottlenecks = query_bottlenecks(store, start_day, end_day)?;
    let mut out = vec![
        "# Orbis Weekly Fleet Digest (JST)".to_owned(),
        format!(
            "Window: {}..{} (JST, UTC+9) | Merged PRs: {} | Abandoned PRs: {} | Cost complete: {} | Unpriced tokens: {} | Hosts sampled: {}",
            fmt_day(start_day), fmt_day(end_day), cur.data_completeness.merged_prs,
            cur.data_completeness.abandoned_prs, cur.data_completeness.cost_complete,
            cur.data_completeness.unpriced_tokens, cur.data_completeness.hosts_sampled,
        ),
        String::new(),
        "| KPI | This Week | Prior Week | Delta | Status |".to_owned(),
        "| --- | --- | --- | --- | --- |".to_owned(),
    ];
    push_kpi_row(&mut out, "First-Pass ACCEPT", cur.kpis.first_pass_accept_rate, prev.kpis.first_pass_accept_rate, KpiFmt::Pct, 0.70, true);
    push_kpi_row(&mut out, "Rework Ratio", cur.kpis.rework_ratio, prev.kpis.rework_ratio, KpiFmt::Ratio, 0.50, false);
    push_kpi_row(&mut out, "Tokens / Merged PR", cur.kpis.tokens_per_merged_pr, prev.kpis.tokens_per_merged_pr, KpiFmt::Int, 1_000_000.0, false);
    push_kpi_row(&mut out, "USD / Merged PR", cur.kpis.usd_per_merged_pr, prev.kpis.usd_per_merged_pr, KpiFmt::Usd, 5.0, false);
    push_kpi_row(&mut out, "Net Cache Savings", cur.kpis.cache_net_savings_usd, prev.kpis.cache_net_savings_usd, KpiFmt::Usd, 0.0, true);
    push_kpi_row(&mut out, "CI Flake Rate", cur.kpis.ci_flake_rate, prev.kpis.ci_flake_rate, KpiFmt::Pct, 0.10, false);
    push_kpi_row(&mut out, "Jain Fairness", cur.kpis.load_balance_jain_index, prev.kpis.load_balance_jain_index, KpiFmt::Ratio, 0.80, true);
    out.push(String::new());
    out.push("## Top Model Routing".to_owned());
    let mut models = cur.breakdown.clone();
    models.sort_by(|a, b| b.first_pass_accept_rate.unwrap_or(-1.0).total_cmp(&a.first_pass_accept_rate.unwrap_or(-1.0)).then_with(|| a.group.cmp(&b.group)));
    if models.is_empty() {
        out.push("- No model routing samples recorded.".to_owned());
    } else {
        for m in models.iter().take(5) {
            let label = md_escape(&scrub_analytics_text(&m.group, home_dir));
            let rate = if m.reviews_total < MIN_ROUTING_SAMPLES {
                format!("insufficient_n (n={})", m.reviews_total)
            } else {
                m.first_pass_accept_rate.map_or_else(|| "unknown".into(), |r| format!("{:.1}% (n={})", r * 100.0, m.reviews_total))
            };
            out.push(format!("- `{label}`: first-pass ACCEPT {rate}, merged {}", m.merged_prs));
        }
    }
    out.push(String::new());
    out.push("## Top Bottlenecks".to_owned());
    if bottlenecks.is_empty() {
        out.push("- None observed in window.".to_owned());
    } else {
        for b in bottlenecks.iter().take(3) {
            let target = md_escape(&scrub_analytics_text(&b.target, home_dir));
            let detail = md_escape(&scrub_analytics_text(&b.detail, home_dir));
            out.push(format!("- **{}** (`{target}`): {detail}", b.kind));
        }
    }
    let gaps: Vec<&str> = [
        (cur.kpis.first_pass_accept_rate.is_none(), "first_pass_accept_rate"),
        (cur.kpis.rework_ratio.is_none(), "rework_ratio"),
        (cur.kpis.usd_per_merged_pr.is_none(), "usd_per_merged_pr"),
        (cur.kpis.cache_net_savings_usd.is_none(), "cache_net_savings_usd"),
        (cur.kpis.ci_flake_rate.is_none(), "ci_flake_rate"),
        (cur.kpis.load_balance_jain_index.is_none(), "load_balance_jain_index"),
    ].into_iter().filter_map(|(missing, name)| missing.then_some(name)).collect();
    out.push(String::new());
    out.push(if gaps.is_empty() { "Data gaps: none.".into() } else { format!("Data gaps (reported as unknown): {}.", gaps.join(", ")) });
    Ok(format!("{}\n", out.join("\n")))
}

#[derive(Clone, Copy)]
enum KpiFmt { Pct, Ratio, Int, Usd }

fn fmt_kpi(val: Option<f64>, kind: KpiFmt) -> String {
    let Some(v) = val.filter(|x| x.is_finite()) else { return "unknown".to_owned() };
    match kind {
        KpiFmt::Pct => format!("{:.1}%", v * 100.0),
        KpiFmt::Ratio => format!("{v:.2}"),
        KpiFmt::Int => format!("{v:.0}"),
        KpiFmt::Usd => format!("${v:.2}"),
    }
}

fn push_kpi_row(out: &mut Vec<String>, name: &str, cur: Option<f64>, prev: Option<f64>, kind: KpiFmt, thr: f64, higher_better: bool) {
    let delta = match (cur, prev) {
        (Some(c), Some(p)) => match kind {
            KpiFmt::Pct => format!("{:+.1}pp", (c - p) * 100.0),
            KpiFmt::Ratio => format!("{:+.2}", c - p),
            KpiFmt::Int => format!("{:+.0}", c - p),
            KpiFmt::Usd => format!("{:+.2}", c - p),
        },
        _ => "unknown".to_owned(),
    };
    let status = match cur {
        None => "UNKNOWN",
        Some(v) if (higher_better && v >= thr) || (!higher_better && v <= thr) => "OK",
        Some(_) => "WARN",
    };
    out.push(format!("| {name} | {} | {} | {delta} | {status} |", fmt_kpi(cur, kind), fmt_kpi(prev, kind)));
}

fn fmt_day(d: i32) -> String { format!("{:04}-{:02}-{:02}", d / 10_000, (d / 100) % 100, d % 100) }
fn md_escape(s: &str) -> String { s.replace(['|', '`', '\r', '\n'], " ") }

struct BottleneckItem { kind: &'static str, target: String, detail: String }

fn query_bottlenecks(store: &AnalyticsStore, start_day: i32, end_day: i32) -> Result<Vec<BottleneckItem>, AnalyticsError> {
    let (s_ms, e_ms) = day_range_to_utc_ms(start_day, end_day).ok_or(AnalyticsError::InvalidInput)?;
    Ok(store.with_ro(|conn| {
        let (repos, nodes) = (load_dim_kind(conn, DimKind::Repo)?, load_dim_kind(conn, DimKind::Node)?);
        let mut out = Vec::new();
        if let Some((id, d)) = conn.query_row(
            "SELECT repo_id,SUM(ci_flake_delay_ms) AS d FROM rollup_1d \
             WHERE day_utc BETWEEN ?1 AND ?2 GROUP BY repo_id HAVING d>0 ORDER BY d DESC LIMIT 1",
            params![start_day, end_day], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        ).optional()? {
            let target = repos.get(&id).cloned().unwrap_or_else(|| format!("repo_{id}"));
            out.push(BottleneckItem { kind: "ci_flake_delay", target, detail: format!("{d} ms total flake delay") });
        }
        if let Some((id, t, m)) = conn.query_row(
            "SELECT repo_id,SUM(tokens_in+tokens_cached+tokens_write+tokens_out+tokens_reason) AS t, \
             SUM(pr_merged) AS m FROM rollup_1d WHERE day_utc BETWEEN ?1 AND ?2 \
             GROUP BY repo_id HAVING m>0 ORDER BY (t*1.0/m) DESC LIMIT 1",
            params![start_day, end_day], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)),
        ).optional()? {
            let target = repos.get(&id).cloned().unwrap_or_else(|| format!("repo_{id}"));
            out.push(BottleneckItem { kind: "tokens_per_merged_pr", target, detail: format!("{} tok/PR ({m} merged)", t / m.max(1)) });
        }
        if let Some((id, s)) = conn.query_row(
            "SELECT node_id,SUM(peer_idle_s) AS s FROM host_balance_1h \
             WHERE hour_ms BETWEEN ?1 AND ?2 GROUP BY node_id HAVING s>0 ORDER BY s DESC LIMIT 1",
            params![s_ms, e_ms], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        ).optional()? {
            let target = nodes.get(&id).cloned().unwrap_or_else(|| format!("node_{id}"));
            out.push(BottleneckItem { kind: "host_imbalance", target, detail: format!("{s} s guard-breach while peer <50%") });
        }
        Ok(out)
    })?.unwrap_or_default())
}

/// HTTP handler for `GET /v1/analytics/fleet-scorecard`.
#[allow(dead_code)]
pub(crate) fn respond_fleet_scorecard(head: &Head<'_>, store: Option<&AnalyticsStore>, home_dir: Option<&str>, now: DateTime<Utc>) -> Response {
    let Some(store) = store else { return error(503, "analytics_unavailable") };
    let (query, _) = match parse_scorecard_query(head.query, now) { Ok(p) => p, Err(e) => return route_err(e) };
    match fleet_scorecard(store, &query, home_dir) { Ok(val) => json_response(200, &val), Err(e) => route_err(e) }
}

/// HTTP handler for `GET /v1/analytics/export?format=json|csv&window=7d|30d|90d&gzip=0|1`.
#[allow(dead_code)]
pub(crate) fn respond_analytics_export(head: &Head<'_>, store: Option<&AnalyticsStore>, home_dir: Option<&str>, now: DateTime<Utc>) -> Response {
    let Some(store) = store else { return error(503, "analytics_unavailable") };
    let (query, opts) = match parse_scorecard_query(head.query, now) { Ok(p) => p, Err(e) => return route_err(e) };
    let (raw, ct) = match opts.format {
        ExportFormat::Json => match export_scorecard_json(store, &query, home_dir) { Ok(b) => (b, "application/json"), Err(e) => return route_err(e) },
        ExportFormat::Csv => match export_scorecard_csv(store, &query, home_dir) { Ok(b) => (b, "text/csv; charset=utf-8"), Err(e) => return route_err(e) },
    };
    let (body, gzipped) = if opts.gzip {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        if enc.write_all(&raw).is_err() { return error(503, "analytics_unavailable"); }
        match enc.finish() { Ok(b) => (b, true), Err(_) => return error(503, "analytics_unavailable") }
    } else { (raw, false) };
    let mut headers = vec![
        ("Cache-Control", "no-store".into()), ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()), ("Content-Type", ct.into()),
        ("Content-Length", body.len().to_string()), ("X-Content-SHA256", hex::encode(Sha256::digest(&body))),
    ];
    if gzipped { headers.push(("Content-Encoding", "gzip".into())); }
    Response { status: 200, headers, body }
}

/// HTTP handler for `GET /v1/analytics/digest/weekly?end_day=YYYYMMDD`.
#[allow(dead_code)]
pub(crate) fn respond_weekly_digest(head: &Head<'_>, store: Option<&AnalyticsStore>, home_dir: Option<&str>, now: DateTime<Utc>) -> Response {
    let Some(store) = store else { return error(503, "analytics_unavailable") };
    let mut end_day: Option<i32> = None;
    if let Some(q) = head.query && !q.is_empty() {
        for pair in q.split('&').filter(|p| !p.is_empty()) {
            let Some((k, v)) = pair.split_once('=') else { return error(400, "invalid_query_param") };
            if k == "end_day" {
                let Ok(d) = v.parse::<i32>() else { return error(400, "invalid_end_day") };
                end_day = Some(d);
            } else { return error(400, "unknown_query_param"); }
        }
    }
    match render_weekly_digest_jst(store, end_day, home_dir, now) {
        Ok(md) => {
            let body = md.into_bytes();
            Response {
                status: 200,
                headers: vec![
                    ("Cache-Control", "no-store".into()), ("X-Content-Type-Options", "nosniff".into()),
                    ("Connection", "close".into()), ("Content-Type", "text/markdown; charset=utf-8".into()),
                    ("Content-Length", body.len().to_string()),
                ],
                body,
            }
        }
        Err(e) => route_err(e),
    }
}

fn route_err(err: AnalyticsRouteError) -> Response {
    match err {
        AnalyticsRouteError::BadRequest(code) => error(400, code),
        AnalyticsRouteError::PayloadTooLarge => error(413, "export_too_large"),
        AnalyticsRouteError::Unavailable => error(503, "analytics_unavailable"),
    }
}

#[cfg(test)]
mod tests {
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
            method: "GET", path, query, if_match: None, if_none_match: None,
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
            opened_ms: day_ms - 1_800_000, ready_ms: Some(day_ms - 1_200_000), first_review_ms: Some(day_ms - 600_000),
            closed_ms: day_ms, review_rounds: 1, first_pass_accept: true, rework_commits_72h: 0,
            ci_runs_total: 2, ci_reruns_passed: 1, ci_flake_delay_ms: 12_000, repair_attempts: 0,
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
            weight_bp: 100, heavy_jobs_cnt: 2, guard_breached: true, peer_idle: true,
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
}
