/// Deterministic, zero-LLM weekly fleet digest in JST (`UTC+9`).
pub fn render_weekly_digest_jst(
    store: &AnalyticsStore,
    end_day_jst: Option<i32>,
    home_dir: Option<&str>,
    now: DateTime<Utc>,
) -> Result<String, AnalyticsRouteError> {
    let jst = FixedOffset::east_opt(JST_OFFSET_SECS).ok_or(AnalyticsRouteError::Unavailable)?;
    let end_day = match end_day_jst {
        Some(d) => {
            yyyymmdd_to_naive_date(d).ok_or(AnalyticsRouteError::BadRequest("invalid_end_day"))?;
            d
        }
        None => naive_date_to_yyyymmdd(now.with_timezone(&jst).date_naive()),
    };
    let start_day =
        shift_day(end_day, -6).ok_or(AnalyticsRouteError::BadRequest("invalid_end_day"))?;
    let prev_end =
        shift_day(start_day, -1).ok_or(AnalyticsRouteError::BadRequest("invalid_end_day"))?;
    let prev_start =
        shift_day(prev_end, -6).ok_or(AnalyticsRouteError::BadRequest("invalid_end_day"))?;
    let cur = store.scorecard_for_window(
        &ScorecardQuery {
            window_label: "7d".into(),
            start_day,
            end_day,
            repo: None,
            group_by: GroupBy::Model,
        },
        Window::Jst,
    )?;
    let prev = store.scorecard_for_window(
        &ScorecardQuery {
            window_label: "7d".into(),
            start_day: prev_start,
            end_day: prev_end,
            repo: None,
            group_by: GroupBy::None,
        },
        Window::Jst,
    )?;
    let bottlenecks = query_bottlenecks(store, start_day, end_day)?;
    let mut out = vec![
        "# Orbis Weekly Fleet Digest (JST)".to_owned(),
        format!(
            "Window: {}..{} (JST, UTC+9) | Merged PRs: {} | Abandoned PRs: {} | Cost complete: {} | Unpriced tokens: {} | Hosts sampled: {}",
            fmt_day(start_day),
            fmt_day(end_day),
            cur.data_completeness.merged_prs,
            cur.data_completeness.abandoned_prs,
            cur.data_completeness.cost_complete,
            cur.data_completeness.unpriced_tokens,
            cur.data_completeness.hosts_sampled,
        ),
        String::new(),
        "| KPI | This Week | Prior Week | Delta | Status |".to_owned(),
        "| --- | --- | --- | --- | --- |".to_owned(),
    ];
    push_kpi_row(
        &mut out,
        "First-Pass ACCEPT",
        cur.kpis.first_pass_accept_rate,
        prev.kpis.first_pass_accept_rate,
        KpiFmt::Pct,
        0.70,
        true,
    );
    push_kpi_row(
        &mut out,
        "Rework Ratio",
        cur.kpis.rework_ratio,
        prev.kpis.rework_ratio,
        KpiFmt::Ratio,
        0.50,
        false,
    );
    push_kpi_row(
        &mut out,
        "Tokens / Merged PR",
        cur.kpis.tokens_per_merged_pr,
        prev.kpis.tokens_per_merged_pr,
        KpiFmt::Int,
        1_000_000.0,
        false,
    );
    push_kpi_row(
        &mut out,
        "USD / Merged PR",
        cur.kpis.usd_per_merged_pr,
        prev.kpis.usd_per_merged_pr,
        KpiFmt::Usd,
        5.0,
        false,
    );
    push_kpi_row(
        &mut out,
        "Net Cache Savings",
        cur.kpis.cache_net_savings_usd,
        prev.kpis.cache_net_savings_usd,
        KpiFmt::Usd,
        0.0,
        true,
    );
    push_kpi_row(
        &mut out,
        "CI Flake Rate",
        cur.kpis.ci_flake_rate,
        prev.kpis.ci_flake_rate,
        KpiFmt::Pct,
        0.10,
        false,
    );
    push_kpi_row(
        &mut out,
        "Jain Fairness",
        cur.kpis.load_balance_jain_index,
        prev.kpis.load_balance_jain_index,
        KpiFmt::Ratio,
        0.80,
        true,
    );
    out.push(String::new());
    out.push("## Top Model Routing".to_owned());
    let mut models = cur.breakdown.clone();
    models.sort_by(|a, b| {
        b.first_pass_accept_rate
            .unwrap_or(-1.0)
            .total_cmp(&a.first_pass_accept_rate.unwrap_or(-1.0))
            .then_with(|| a.group.cmp(&b.group))
    });
    if models.is_empty() {
        out.push("- No model routing samples recorded.".to_owned());
    } else {
        for m in models.iter().take(5) {
            let label = md_escape(&scrub_analytics_text(&m.group, home_dir));
            let rate = if m.reviews_total < MIN_ROUTING_SAMPLES {
                format!("insufficient_n (n={})", m.reviews_total)
            } else {
                m.first_pass_accept_rate.map_or_else(
                    || "unknown".into(),
                    |r| format!("{:.1}% (n={})", r * 100.0, m.reviews_total),
                )
            };
            out.push(format!(
                "- `{label}`: first-pass ACCEPT {rate}, merged {}",
                m.merged_prs
            ));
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
        (
            cur.kpis.first_pass_accept_rate.is_none(),
            "first_pass_accept_rate",
        ),
        (cur.kpis.rework_ratio.is_none(), "rework_ratio"),
        (cur.kpis.usd_per_merged_pr.is_none(), "usd_per_merged_pr"),
        (
            cur.kpis.cache_net_savings_usd.is_none(),
            "cache_net_savings_usd",
        ),
        (cur.kpis.ci_flake_rate.is_none(), "ci_flake_rate"),
        (
            cur.kpis.load_balance_jain_index.is_none(),
            "load_balance_jain_index",
        ),
    ]
    .into_iter()
    .filter_map(|(missing, name)| missing.then_some(name))
    .collect();
    out.push(String::new());
    out.push(if gaps.is_empty() {
        "Data gaps: none.".into()
    } else {
        format!("Data gaps (reported as unknown): {}.", gaps.join(", "))
    });
    Ok(format!("{}\n", out.join("\n")))
}

#[derive(Clone, Copy)]
enum KpiFmt {
    Pct,
    Ratio,
    Int,
    Usd,
}

fn fmt_kpi(val: Option<f64>, kind: KpiFmt) -> String {
    let Some(v) = val.filter(|x| x.is_finite()) else {
        return "unknown".to_owned();
    };
    match kind {
        KpiFmt::Pct => format!("{:.1}%", v * 100.0),
        KpiFmt::Ratio => format!("{v:.2}"),
        KpiFmt::Int => format!("{v:.0}"),
        KpiFmt::Usd => format!("${v:.2}"),
    }
}

fn push_kpi_row(
    out: &mut Vec<String>,
    name: &str,
    cur: Option<f64>,
    prev: Option<f64>,
    kind: KpiFmt,
    thr: f64,
    higher_better: bool,
) {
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
    out.push(format!(
        "| {name} | {} | {} | {delta} | {status} |",
        fmt_kpi(cur, kind),
        fmt_kpi(prev, kind)
    ));
}

fn fmt_day(d: i32) -> String {
    format!("{:04}-{:02}-{:02}", d / 10_000, (d / 100) % 100, d % 100)
}
fn md_escape(s: &str) -> String {
    s.replace(['|', '`', '\r', '\n'], " ")
}

struct BottleneckItem {
    kind: &'static str,
    target: String,
    detail: String,
}

fn query_bottlenecks(
    store: &AnalyticsStore,
    start_day: i32,
    end_day: i32,
) -> Result<Vec<BottleneckItem>, AnalyticsError> {
    let (s_ms, e_ms) = Window::Jst.bounds(start_day, end_day)?;
    Ok(store
        .with_ro(|conn| {
            let (repos, nodes) = (
                load_dim_kind(conn, DimKind::Repo)?,
                load_dim_kind(conn, DimKind::Node)?,
            );
            let mut out = Vec::new();
            if let Some((id, d)) = conn
                .query_row(
                    "SELECT repo_id,SUM(ci_flake_delay_ms) AS d FROM pr_outcomes \
             WHERE closed_ms BETWEEN ?1 AND ?2 GROUP BY repo_id HAVING d>0 ORDER BY d DESC LIMIT 1",
                    params![s_ms, e_ms],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                )
                .optional()?
            {
                let target = repos
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| format!("repo_{id}"));
                out.push(BottleneckItem {
                    kind: "ci_flake_delay",
                    target,
                    detail: format!("{d} ms total flake delay"),
                });
            }
            if let Some((id, t, m)) = conn
                .query_row(
                    "SELECT repo_id, SUM(tokens) AS t, SUM(merged) AS m FROM (
                SELECT repo_id, tokens_processed AS tokens, outcome=1 AS merged
                FROM pr_outcomes WHERE closed_ms BETWEEN ?1 AND ?2
                UNION ALL
                SELECT repo_id, tokens_in+tokens_cached+tokens_write+tokens_out, 0
                FROM rollup_1h WHERE bucket_ms BETWEEN ?1 AND ?2 AND op_kind=?3
             ) GROUP BY repo_id HAVING m>0 AND t>0 ORDER BY (t*1.0/m) DESC LIMIT 1",
                    params![
                        s_ms,
                        e_ms,
                        crate::analytics_sqlite::OpKind::ModelCall as i64
                    ],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                        ))
                    },
                )
                .optional()?
            {
                let target = repos
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| format!("repo_{id}"));
                out.push(BottleneckItem {
                    kind: "tokens_per_merged_pr",
                    target,
                    detail: format!("{} tok/PR ({m} merged)", t / m.max(1)),
                });
            }
            if let Some((id, s)) = conn
                .query_row(
                    "SELECT node_id,SUM(peer_idle_s) AS s FROM host_balance_1h \
             WHERE hour_ms BETWEEN ?1 AND ?2 GROUP BY node_id HAVING s>0 ORDER BY s DESC LIMIT 1",
                    params![s_ms, e_ms],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                )
                .optional()?
            {
                let target = nodes
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| format!("node_{id}"));
                out.push(BottleneckItem {
                    kind: "host_imbalance",
                    target,
                    detail: format!("{s} s guard-breach while peer <50%"),
                });
            }
            Ok(out)
        })?
        .unwrap_or_default())
}

/// HTTP handler for `GET /v1/analytics/fleet-scorecard`.
pub(crate) fn respond_fleet_scorecard(
    head: &Head<'_>,
    store: Option<&AnalyticsStore>,
    home_dir: Option<&str>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "analytics_unavailable");
    };
    let (query, _) = match parse_scorecard_query(head.query, now) {
        Ok(p) => p,
        Err(e) => return route_err(e),
    };
    match fleet_scorecard(store, &query, home_dir) {
        Ok(val) => json_response(200, &val),
        Err(e) => route_err(e),
    }
}

/// HTTP handler for `GET /v1/analytics/export?format=json|csv&window=7d|30d|90d&gzip=0|1`.
pub(crate) fn respond_analytics_export(
    head: &Head<'_>,
    store: Option<&AnalyticsStore>,
    home_dir: Option<&str>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "analytics_unavailable");
    };
    let (query, opts) = match parse_scorecard_query(head.query, now) {
        Ok(p) => p,
        Err(e) => return route_err(e),
    };
    let (raw, ct) = match opts.format {
        ExportFormat::Json => match export_scorecard_json(store, &query, home_dir) {
            Ok(b) => (b, "application/json"),
            Err(e) => return route_err(e),
        },
        ExportFormat::Csv => match export_scorecard_csv(store, &query, home_dir) {
            Ok(b) => (b, "text/csv; charset=utf-8"),
            Err(e) => return route_err(e),
        },
    };
    let (body, gzipped) = if opts.gzip {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        if enc.write_all(&raw).is_err() {
            return error(503, "analytics_unavailable");
        }
        match enc.finish() {
            Ok(b) => (b, true),
            Err(_) => return error(503, "analytics_unavailable"),
        }
    } else {
        (raw, false)
    };
    let mut headers = vec![
        ("Cache-Control", "no-store".into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
        ("Content-Type", ct.into()),
        ("Content-Length", body.len().to_string()),
        ("X-Content-SHA256", hex::encode(Sha256::digest(&body))),
    ];
    if gzipped {
        headers.push(("Content-Encoding", "gzip".into()));
    }
    Response {
        status: 200,
        headers,
        body,
    }
}

/// HTTP handler for `GET /v1/analytics/digest/weekly?end_day=YYYYMMDD`.
pub(crate) fn respond_weekly_digest(
    head: &Head<'_>,
    store: Option<&AnalyticsStore>,
    home_dir: Option<&str>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "analytics_unavailable");
    };
    let mut end_day: Option<i32> = None;
    if let Some(q) = head.query
        && !q.is_empty()
    {
        for pair in q.split('&').filter(|p| !p.is_empty()) {
            let Some((k, v)) = pair.split_once('=') else {
                return error(400, "invalid_query_param");
            };
            if k == "end_day" {
                let Ok(d) = v.parse::<i32>() else {
                    return error(400, "invalid_end_day");
                };
                end_day = Some(d);
            } else {
                return error(400, "unknown_query_param");
            }
        }
    }
    match render_weekly_digest_jst(store, end_day, home_dir, now) {
        Ok(md) => {
            let body = md.into_bytes();
            Response {
                status: 200,
                headers: vec![
                    ("Cache-Control", "no-store".into()),
                    ("X-Content-Type-Options", "nosniff".into()),
                    ("Connection", "close".into()),
                    ("Content-Type", "text/markdown; charset=utf-8".into()),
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
