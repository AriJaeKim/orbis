//! Analytics HTTP handlers, privacy-scrubbed CSV/JSON exports (CWE-1236 safe),
//! and deterministic zero-LLM JST (UTC+9) weekly Markdown digest.
#![forbid(unsafe_code)]

use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, json_response};
use crate::{
    analytics_sqlite::{
        AnalyticsError, AnalyticsStore, DimKind, HOST_SAMPLE_INTERVAL_SECS, day_range_to_utc_ms,
        INCOMPLETE_COST, METRICS, MISSING_DELAY, MISSING_FLAKES, MISSING_REWORK,
        day_utc_from_ms, load_dim_kind, merge_blob_into, naive_date_to_yyyymmdd,
        sanitize_dim_label, shift_day, yyyymmdd_to_naive_date,
    },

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

pub use crate::ports::scorecard::*;

pub(crate) fn empty_scorecard(q: &ScorecardQuery) -> FleetScorecard {
    FleetScorecard {
        window_label: q.window_label.clone(), start_day: q.start_day, end_day: q.end_day,
        data_completeness: DataCompleteness { pr_outcomes_coverage: "none".into(), ..DataCompleteness::default() },
        kpis: FleetKpis::default(), cycle_time_minutes: QuantileSummary::default(),
        review_turnaround_minutes: QuantileSummary::default(), breakdown: Vec::new(),
    }
}

mod window;
use window::Window;

fn cost_complete(v: &[i64; METRICS]) -> bool {
    v[INCOMPLETE_COST] == 0 && v[9] == 0 && (v[7] > 0 || (v[0] + v[1] > 0 && v[2..=6].iter().all(|&n| n == 0)))
}

pub(crate) fn build_kpis(
    v: &[i64; METRICS], flk: &QuantileSketch, jain: Option<f64>, asym: Option<f64>, cost_ok: bool,
) -> FleetKpis {
    let (merged, tok, c_den) = (v[0], v[2] + v[3] + v[4] + v[5] + v[6], v[2] + v[3]);
    let priced_usd = (merged > 0 && v[7] > 0).then_some((v[7] as f64) / 1_000_000.0 / (merged as f64));
    FleetKpis {
        first_pass_accept_rate: (v[10] > 0).then_some((v[11] as f64) / (v[10] as f64)),
        rework_ratio: (merged > 0 && v[MISSING_REWORK] == 0).then_some(((v[12] as f64) + (v[13] as f64)) / (merged as f64)),
        tokens_per_merged_pr: (merged > 0 && tok > 0).then_some((tok as f64) / (merged as f64)),
        usd_per_merged_pr: if cost_ok { priced_usd } else { None },
        priced_usd_per_merged_pr: priced_usd,
        cache_net_savings_usd: (c_den + v[4] > 0 || v[8] != 0).then_some((v[8] as f64) / 1_000_000.0),
        cache_hit_pct: (c_den > 0).then_some(100.0 * (v[3] as f64) / (c_den as f64)),
        ci_flake_delay_ms_total: (v[14] > 0 && v[MISSING_DELAY] == 0).then_some(v[16]),
        ci_flake_delay_ms_p50: flk.p50(), ci_flake_delay_ms_p95: flk.p95(),
        ci_flake_rate: (v[14] > 0 && v[MISSING_FLAKES] == 0).then_some((v[15] as f64) / (v[14] as f64)),
        load_balance_jain_index: jain, guard_breach_asymmetry_pct: asym,
    }
}

impl AnalyticsStore {
    pub fn query_scorecard(&self, query: &ScorecardQuery) -> Result<FleetScorecard, AnalyticsError> {
        self.scorecard_for_window(query, Window::Utc)
    }

    fn scorecard_for_window(&self, query: &ScorecardQuery, window: Window) -> Result<FleetScorecard, AnalyticsError> {
        let (start_ms, end_ms) = window.bounds(query.start_day, query.end_day)?;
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
            let (mut agg, mut groups) = ([0i64; METRICS], BTreeMap::<i64, [i64; METRICS]>::new());
            let (mut flk, mut cyc, mut rev) = (
                QuantileSketch::with_scale(SketchScale::WideLatencyMs),
                QuantileSketch::with_scale(SketchScale::CycleMinutes),
                QuantileSketch::with_scale(SketchScale::CycleMinutes),
            );
            let (sql, bounds) = window.metrics(conn, query, [start_ms, end_ms])?;
            let mut stmt = conn.prepare_cached(&sql)?;
            let mut rows = stmt.query(bounds)?;
            while let Some(r) = rows.next()? {
                let repo_id: i64 = r.get(0)?;
                if repo_id_filter.is_some_and(|want| want != repo_id) { continue; }
                let mut row = [0i64; METRICS];
                for (i, slot) in row.iter_mut().enumerate() { *slot = r.get(4 + i)?; }
                for (a, b) in agg.iter_mut().zip(row.iter()) { *a += *b; }
                merge_blob_into(&mut flk, r.get(4 + METRICS)?);
                merge_blob_into(&mut cyc, r.get(5 + METRICS)?);
                merge_blob_into(&mut rev, r.get(6 + METRICS)?);
                let gk = match query.group_by {
                    GroupBy::None => None, GroupBy::Wave => r.get(1).ok(),
                    GroupBy::Model => r.get(2).ok(), GroupBy::TaskClass => r.get(3).ok(),
                    GroupBy::Repo => Some(repo_id),
                };
                if let Some(id) = gk {
                    let entry = groups.entry(id).or_insert([0i64; METRICS]);
                    for (a, b) in entry.iter_mut().zip(row.iter()) { *a += *b; }
                }
            }
            let (hosts, jain, asym) = query_host_fairness(conn, start_ms, end_ms)?;
            let cost_ok = cost_complete(&agg);
            let cov = if agg[0] + agg[1] == 0 { "none" } else if cost_ok { "complete" } else { "partial" };
            let empty_f = QuantileSketch::with_scale(SketchScale::WideLatencyMs);
            let mut breakdown: Vec<BreakdownRow> = groups.into_iter().map(|(id, g)| {
                let gk = build_kpis(&g, &empty_f, None, None, cost_complete(&g));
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
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let coverage = if version >= 2 { "SUM(peer_idle_samples)" } else { "0" };
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT node_id,SUM(samples),SUM(sum_ram_bp),SUM(sum_cpu_bp),AVG(weight_bp),SUM(peer_idle_s),{coverage} \
         FROM host_balance_1h WHERE hour_ms BETWEEN ?1 AND ?2 GROUP BY node_id",
    ))?;
    let mut idle_complete = true;
    let mut rows = stmt.query(params![start_ms, end_ms])?;
    let (mut loads, mut tot_s, mut tot_idle) = (Vec::new(), 0i64, 0i64);
    while let Some(r) = rows.next()? {
        let s: i64 = r.get(1).unwrap_or(0);
        if s <= 0 { continue; }
        let avg = ((r.get::<_, i64>(2).unwrap_or(0) + r.get::<_, i64>(3).unwrap_or(0)) as f64) / (2.0 * (s as f64));
        loads.push(avg / r.get::<_, f64>(4).unwrap_or(100.0).max(1.0));
        tot_s += s; tot_idle += r.get::<_, i64>(5)?;
        idle_complete &= r.get::<_, i64>(6)? == s;
    }
    let n = loads.len() as u64;
    if n == 0 { return Ok((0, None, None)); }
    let (su, su2): (f64, f64) = (loads.iter().sum(), loads.iter().map(|u| u * u).sum());
    let jain = (n >= 2 && su2 > 0.0).then_some((su * su) / ((n as f64) * su2));
    let secs = (tot_s * HOST_SAMPLE_INTERVAL_SECS) as f64;
    Ok((n, jain, (idle_complete && secs > 0.0).then_some((100.0 * (tot_idle as f64) / secs).min(100.0))))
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
                    let v = crate::ports::query::percent_decode(v)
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

#[cfg(test)]
mod tests;

include!("analytics_routes/digest.rs");
