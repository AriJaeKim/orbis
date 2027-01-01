use super::*;

/// Project the recorded ledger and the latest meter observation. A stale meter
/// can still place a reset, but its percentages are cleared by the caller.
pub(crate) fn project_status(
    cfg: &Config,
    meter: Option<&Reading>,
    resets: ResetTimes,
    now: f64,
    spend: Option<(f64, &[(f64, f64)])>,
    history: &History,
) -> Map<String, Value> {
    project_status_scoped(
        cfg,
        meter,
        resets,
        now,
        spend,
        history,
        DriftAccountScope::default(),
    )
}

pub(crate) fn project_status_scoped(
    cfg: &Config,
    meter: Option<&Reading>,
    resets: ResetTimes,
    now: f64,
    spend: Option<(f64, &[(f64, f64)])>,
    history: &History,
    account_scope: DriftAccountScope<'_>,
) -> Map<String, Value> {
    let covered_from = spend.map_or(f64::INFINITY, |(cutoff, _)| cutoff);
    let spend = spend.map(|(_, events)| events);
    let zone = &cfg.zone;
    let week = week(cfg, now, resets);
    let start = week.map_or(now, |(start, _, _)| start);
    let count_start = history.count_start(start, now);
    let elapsed = week
        .and_then(|(_, end, _)| work_fraction(cfg, count_start, now, end))
        .map(|share| share * 100.0);

    let live_reading = meter
        .filter(|r| r.seen <= now)
        .map(|r| r.as_ledger(zone, now, count_start));
    let direct_session = || live_reading.as_ref().and_then(|r| Some((r.at, r.session?)));
    let current = history
        .readings
        .iter()
        .filter(|r| r.at >= start)
        .chain(live_reading.iter().filter(|_| cfg.meter_record))
        .filter(|r| r.weekly.is_some_and(|p| p > 0.0))
        .max_by(|a, b| a.at.total_cmp(&b.at));
    let current = current.and_then(|reading| {
        if count_start > start && reading.at >= count_start && reading.weekly? < CAL_MIN_PCT {
            history
                .readings
                .iter()
                .rev()
                .find(|r| start <= r.at && r.at < count_start)
                .or(Some(reading))
        } else {
            Some(reading)
        }
    });
    let calibrate = |reading: &LedgerReading, since: f64| {
        let from = history.count_start(since, reading.at);
        if from < covered_from {
            return None;
        }
        let per_pct = total(spend, from, reading.at)? / reading.weekly?;
        (per_pct.is_finite() && per_pct > 0.0 && (100.0 * per_pct).is_finite()).then_some(per_pct)
    };
    let prior_start = previous_week(cfg, start, resets);
    let previous = if current.is_none_or(|r| r.weekly.is_some_and(|p| p < CAL_MIN_PCT)) {
        prior_start.and_then(|previous| {
            let reading = history.readings.iter().rev().find(|r| {
                previous <= r.at && r.at < start && r.weekly.is_some_and(|p| p >= CAL_MIN_PCT)
            })?;
            Some((
                reading,
                calibrate(reading, previous)?,
                WeeklyCalibrationSource::PriorWeek,
            ))
        })
    } else {
        None
    };
    let calibration = previous.or_else(|| {
        let reading = current?;
        Some((
            reading,
            calibrate(reading, start)?,
            WeeklyCalibrationSource::CurrentWeek,
        ))
    });
    let spent_week = total(spend, count_start, now);
    let projected_week = calibration
        .zip(spent_week)
        .and_then(|((_, per_pct, _), spent)| {
            let pct = spent / per_pct;
            pct.is_finite().then_some(pct)
        });
    let calibration_source = projected_week.and(calibration).map(|(_, _, src)| src);
    // As with the session projection, incomplete attribution must never
    // turn a measured stop into available budget.
    let measured = live_reading.as_ref().and_then(|r| r.weekly);
    let understated = measured.is_some_and(|v| v >= STOP_AT)
        && projected_week.is_some_and(|v| v < STOP_AT);
    let weekly_pct = projected_week.filter(|_| !understated).or(measured);
    let left = calibration.filter(|_| !understated)
        .zip(spent_week)
        .map(|((_, per_pct, _), spent)| 100.0 * per_pct - spent);

    // Reconstruct sessions across the weekly boundary. Starting at the first
    // message of the new week would move an already open window forward.
    let since = prior_start.unwrap_or(start - WINDOW_S);
    let ends = history.ends(since, resets.five_hour.filter(|_| cfg.auto_reset));
    let resets = &history.resets[history.resets.partition_point(|at| *at < since)..];
    let events = spend.unwrap_or_default();
    let events = &events[events.partition_point(|(at, _)| *at < since)..];
    let window_at = |at| {
        let times = events.iter().map(|&(t, _)| t).take_while(|t| *t < at);
        ledger::window_start(times, resets, &ends, at)
    };
    let session = match window_at(now).filter(|win| now < win + WINDOW_S) {
        Some(start) => {
            let end = start + WINDOW_S;
            let source = ends
                .iter()
                .find(|known| known.at == end)
                .map(|known| known.source);
            Session::Open { start, end, source }
        }
        None if spend.is_some() => Session::Closed,
        None => Session::Unknown,
    };
    let readings_since = match session {
        Session::Open { start: opened, .. } => start.min(opened),
        _ => start,
    };
    let session_readings = || {
        history
            .readings
            .iter()
            .filter(|r| r.at >= readings_since)
            .filter_map(|r| r.session.map(|pct| (r.at, pct)))
    };
    let newest = |a: &(f64, f64), b: &(f64, f64)| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1));
    let mut candidates: Vec<_> = session_readings()
        .chain(direct_session().filter(|_| cfg.meter_record))
        .filter(|(_, pct)| *pct > 0.0 && *pct >= cfg.window_min_reading_pct)
        .collect();
    candidates.sort_by(newest);
    let session_cal = candidates.into_iter().rev().find_map(|(at, pct)| {
        let win = window_at(at).filter(|win| at < win + WINDOW_S)?;
        let from = history.count_start(win, at);
        if from < covered_from {
            return None;
        }
        let before = total(spend, from, at)?;
        let budget = before / pct * 100.0;
        (budget.is_finite() && budget > 0.0).then_some((at, budget))
    });

    let mut budget = cfg.window_budget;
    let mut budget_src = CONFIG_BUDGET_SRC.to_owned();
    let mut sized = false;
    let mut session_spent = None;
    let mut session_read = None;
    let mut session_pct = None;
    let mut window_elapsed = None;
    if let Some((at, from_reading)) = session_cal {
        budget = from_reading;
        if let Some(label) = zone.day_hm(at) {
            budget_src = format!("reading {label}");
        }
    }
    if let Session::Open { start, end, .. } = session {
        let since = history.count_start(start, now);
        if since >= covered_from {
            session_spent = total(spend, since, now);
        }
        window_elapsed = Some((now - start) / (end - start) * 100.0);
        let here = session_cal.filter(|(at, _)| *at >= since);
        if let Some((at, _)) = here {
            if let Some(label) = zone.hm(at) {
                budget_src = format!("reading {label}");
            }
        } else if cfg.budget_set {
            budget = cfg.window_budget;
            budget_src = CONFIG_BUDGET_SRC.to_owned();
        }
        session_read = session_readings()
            .chain(direct_session())
            .filter(|(at, _)| since <= *at)
            .max_by(newest);
        if here.is_some() || cfg.budget_set {
            session_pct = session_spent
                .map(|spent| spent / budget * 100.0)
                .filter(|p| p.is_finite());
        }
        // A configured budget or rounding can underestimate a measured stop.
        // In that case report the reading without promising projected headroom.
        let measured_stop = session_read.is_some_and(|(_, pct)| pct >= STOP_AT);
        sized = session_pct.is_some_and(|p| !measured_stop || p >= STOP_AT);
        if !sized {
            session_pct = session_read.map(|(_, pct)| pct);
        }
    } else if session == Session::Unknown {
        // A current percentage can exist even when no reset was advertised.
        session_pct = live_reading.as_ref().and_then(|r| r.session);
    }
    let session_left = match session {
        Session::Open { .. } if sized => session_spent.map(|spent| budget - spent),
        Session::Closed => Some(budget),
        _ => None,
    };
    let level = level(weekly_pct, session_pct);
    let (window_label, window_end, window_src) = match session {
        Session::Open { start, end, source } => {
            let end = zone.hm(end);
            let label = zone
                .hm(start)
                .zip(end.as_ref())
                .map(|(a, b)| format!("{a}-{b}"));
            (label, end, source)
        }
        _ => (None, None, None),
    };
    let known = match window_src {
        Some("meter") => " (end from the meter)",
        Some("recorded") => " (end recorded)",
        _ => "",
    };

    // ---- the one-line summary (`usage_watch.pace_line` and `advice`) ----
    let window_text = match session {
        Session::Unknown => "session (5h) unknown (no session window from the meter)".to_owned(),
        Session::Closed => format!(
            "session (5h) no open window (next message opens one; full = {})",
            fmt_m(budget)
        ),
        Session::Open { .. } => {
            let span = window_label.as_deref().unwrap_or("?");
            let gone = window_elapsed.map_or_else(|| "?".to_owned(), |pct| format!("{pct:.0}%"));
            match (sized, session_pct, session_left) {
                (true, Some(pct), Some(left)) => format!(
                    "session (5h) {span}{known} ~{pct:.0}% of {} ({budget_src}; \
                     window {gone} elapsed) left {}",
                    fmt_m(budget),
                    fmt_m(left)
                ),
                _ => {
                    let got = match session_read
                        .and_then(|(at, pct)| zone.hm(at).map(|label| (pct, label)))
                    {
                        Some((pct, at)) => format!(
                            "{}% at {at} (the last reading, as read: no reading sizes this \
                             window yet",
                            fmt_g(pct)
                        ),
                        _ => "not calibrated (no session reading in this window yet".to_owned(),
                    };
                    let spent = session_spent
                        .map(|spent| format!(" spent {}", fmt_m(spent)))
                        .unwrap_or_default();
                    format!(
                        "session (5h) {span}{known} {got}; window {gone} \
                         elapsed){spent}"
                    )
                }
            }
        }
    };
    let full_windows = match (left, session) {
        (Some(left), Session::Closed) => Some(left / budget),
        (Some(left), Session::Open { .. }) if sized => Some(left / budget),
        _ => None,
    };
    let mark = if cfg.all_days() {
        String::new()
    } else {
        format!(", {}", work_days_label(&cfg.work_days))
    };
    let ceiling = elapsed
        .map(|e| format!("even-pace ceiling {e:.1}%{mark}"))
        .unwrap_or_else(|| "even-pace ceiling unknown".to_owned());
    let previous = if calibration.is_some_and(|(_, _, src)| src.is_prior_week()) {
        " (budget from last week's reading)"
    } else {
        ""
    };
    let mut weekly_text = match weekly_pct {
        Some(pct) => format!("weekly ~{pct:.1}%{previous} ({ceiling})"),
        None => format!("weekly unknown (no current weekly meter reading; {ceiling})"),
    };
    if let Some(left) = left {
        weekly_text.push_str(&format!(" left {}", fmt_m(left)));
        if let Some(n) = full_windows {
            weekly_text.push_str(&format!(" = {n:.1} full windows"));
        }
    }
    let reset_text = match week.and_then(|(_, end, src)| zone.day_hm(end).map(|at| (at, src))) {
        Some((at, "meter")) => format!("reset {at} (from the meter)"),
        Some((at, _)) => format!("reset {at}"),
        None => "reset unknown".to_owned(),
    };

    let end_text = window_end.as_deref().unwrap_or("the window ends");
    let session_advice = match level {
        Some("STOP") if weekly_pct.is_some_and(|p| p >= STOP_AT) => format!(
            "weekly at {STOP_AT}%+: TaskStop every workflow now and launch nothing before the reset"
        ),
        Some("STOP") => format!(
            "session at {STOP_AT}%+: TaskStop running workflows now (resume them from cache \
             after {end_text}); launch nothing; agents die at 100%"
        ),
        Some("HOLD") => format!(
            "session at {HOLD_AT}%+: launch no new workflow before {end_text}; let running ones \
             finish"
        ),
        _ => match session {
            Session::Unknown => "session unknown".to_owned(),
            Session::Open { .. } if !sized && session_pct.is_none() => {
                "session not calibrated".to_owned()
            }
            _ => "session has room".to_owned(),
        },
    };
    let mut weekly_advice = match (weekly_pct, elapsed) {
        (Some(pct), Some(elapsed)) => {
            let gap = elapsed - pct;
            let by = gap.abs();
            if gap < 0.0 {
                format!(
                    "weekly OVER even pace by {by:.1} pts: slow down, 100% before the reset is \
                     a failure"
                )
            } else if gap > UNDER_PACE_GAP_PTS {
                format!(
                    "weekly UNDER pace by {by:.1} pts: room to spend more across the windows left"
                )
            } else {
                format!("weekly on pace (under by {by:.1} pts)")
            }
        }
        _ => "weekly pace unknown".to_owned(),
    };
    if let (Some(left), Some(room)) = (left, session_left)
        && sized
        && matches!(session, Session::Open { .. })
        && left < room
    {
        weekly_advice.push_str(&format!(
            "; the WEEKLY limit runs out before this session window does: stop at {} more",
            fmt_m(left)
        ));
    }
    let pace_line = zone.day_hm(now).map(|at| {
        format!(
            "USAGE PACE {at} | {weekly_text}, {reset_text} | {window_text} | {}: \
             {session_advice}; {weekly_advice}",
            level.unwrap_or("UNKNOWN")
        )
    });

    let reading_text = calibration.map(|(r, _, _)| r.text.as_str()).or_else(|| {
        live_reading
            .as_ref()
            .filter(|r| r.weekly.is_some())
            .map(|r| r.text.as_str())
    });

    let mut out = Map::new();
    out.insert("weekly_pct".into(), weekly_pct.map_or(Value::Null, round1));
    if cfg.prior_week_drift_shadow_enabled {
        let drift = evaluate_prior_week_drift(
            cfg,
            calibration_source,
            projected_week,
            elapsed,
            session_pct,
            week,
            count_start,
            meter,
            now,
            account_scope,
        );
        out.insert(
            "prior_week_calibration".into(),
            json!(drift.prior_week_calibration),
        );
        out.insert(
            "weekly_calibration_src".into(),
            json!(calibration_source.map(WeeklyCalibrationSource::as_str)),
        );
        out.insert("prior_week_drift".into(), drift.to_json());
    }
    out.insert(
        "weekly_left_m".into(),
        left.map_or(Value::Null, |n| round1(n / 1e6)),
    );
    out.insert(
        "weekly_elapsed_pct".into(),
        elapsed.map_or(Value::Null, round1),
    );
    out.insert(
        "session_pct".into(),
        session_pct.map_or(Value::Null, round1),
    );
    out.insert("session_window".into(), json!(window_label));
    out.insert("session_window_src".into(), json!(window_src));
    out.insert(
        "session_left_m".into(),
        session_left.map_or(Value::Null, |n| round1(n / 1e6)),
    );
    out.insert("session_budget_m".into(), round1(budget / 1e6));
    out.insert("session_budget_src".into(), json!(budget_src));
    out.insert(
        "reset".into(),
        json!(week.and_then(|(_, end, _)| zone.iso(end))),
    );
    out.insert("reset_src".into(), json!(week.map(|(_, _, src)| src)));
    out.insert("reading".into(), json!(reading_text));
    out.insert("level".into(), json!(level));
    out.insert("pace_line".into(), json!(pace_line));
    if !cfg.all_days() {
        out.insert("work_days".into(), json!(cfg.work_days));
    }
    out
}
