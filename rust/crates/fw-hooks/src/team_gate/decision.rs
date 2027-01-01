use super::*;

// ---------------------------------------------------------------- decision (pure)

pub fn meter_state(row: Option<&ProjectedWindow>, hold_at: f64, burn_mode: bool) -> MeterDecision {
    meter_state_with_burn(row, hold_at, burn_mode, false)
}

fn meter_state_with_burn(
    row: Option<&ProjectedWindow>,
    hold_at: f64,
    burn: bool,
    auto_burn: bool,
) -> MeterDecision {
    let row = row.filter(|r| r.freshness == "fresh" && r.pace.level != "unknown");
    let decision = fw_core::pacing::team_gate::evaluate_meter(
        row.and_then(|r| r.usage_percent),
        row.and_then(|r| r.pace.gap_pts),
        row.and_then(|r| r.pace.elapsed_pct),
        hold_at,
        burn,
        auto_burn,
    );
    let known = row.filter(|_| decision.usage_percent.is_some());
    MeterDecision {
        state: decision.state.to_owned(),
        reason: decision.reason.to_owned(),
        gap_pts: decision.gap_pts,
        usage_percent: decision.usage_percent,
        elapsed_pct: decision.elapsed_pct,
        observed_at: known.and_then(|r| r.observed_at).filter(|x| x.is_finite()),
        reset_at: known.and_then(|r| r.reset_at).filter(|x| x.is_finite()),
        burn_mode: decision.burn_mode,
    }
}

#[derive(Debug, Clone)]
struct ProviderThrottle {
    cooldown_until: Option<f64>,
    events: Vec<(f64, u64)>,
    trimmed_at: Option<f64>,
}

fn parse_throttle_state(
    doc: Option<&Map<String, Value>>,
    now: f64,
    settings: &GateSettings,
) -> HashMap<String, ProviderThrottle> {
    let mut out = HashMap::new();
    let Some(doc) = doc else {
        return out;
    };
    if doc.get("schema").and_then(Value::as_str) != Some(THROTTLE_SCHEMA) {
        return out;
    }
    let Some(provs) = doc.get("providers").and_then(Value::as_object) else {
        return out;
    };
    let skew = settings.clock_skew_s as f64;
    let oldest = now - HOUR_S as f64;
    let latest = now + settings.retry_after_max_s as f64 + skew;

    for (prov, raw_v) in provs.iter().take(MAX_PROVIDERS) {
        if !provider_re().is_match(prov) {
            continue;
        }
        let Some(raw) = raw_v.as_object() else {
            continue;
        };
        let until = raw
            .get("cooldown_until")
            .and_then(finite_number)
            .filter(|&u| u > now && u <= latest);
        let mut events = Vec::new();
        if let Some(arr) = raw.get("events").and_then(Value::as_array) {
            for e in arr {
                if let Some(pair) = e.as_array() {
                    if pair.len() == 2 {
                        if let (Some(t), Some(n)) = (finite_number(&pair[0]), strict_u64(&pair[1]))
                        {
                            if t > oldest && t <= now + skew {
                                events.push((t, n));
                            }
                        }
                    }
                }
            }
        }
        if events.len() > MAX_THROTTLE_EVENTS {
            let cut = events.len() - MAX_THROTTLE_EVENTS;
            events.drain(0..cut);
        }
        let trimmed = raw
            .get("trimmed_at")
            .and_then(finite_number)
            .filter(|&t| t > oldest && t <= now + skew);
        out.insert(
            prov.clone(),
            ProviderThrottle {
                cooldown_until: until,
                events,
                trimmed_at: trimmed,
            },
        );
    }
    out
}

fn check_throttled(
    pool: &PoolConfig,
    state: &HashMap<String, ProviderThrottle>,
    settings: &GateSettings,
    now: f64,
) -> Option<(&'static str, String, f64)> {
    let provs = dedup_ordered(
        pool.meters
            .iter()
            .filter_map(|m| m.split_once('/').map(|(p, _)| p.to_owned()))
            .collect(),
    );
    let mut best_cool: Option<(f64, String)> = None;
    for p in &provs {
        if let Some(st) = state.get(p) {
            if let Some(until) = st.cooldown_until {
                if best_cool
                    .as_ref()
                    .is_none_or(|(bu, bp)| until > *bu || (until == *bu && p > bp))
                {
                    best_cool = Some((until, p.clone()));
                }
            }
        }
    }
    if let Some((until, prov)) = best_cool {
        return Some(("cooldown", prov, until));
    }
    if pool.rate_limits.is_empty() {
        return None;
    }
    let since = now - settings.rate_window_s as f64;
    if pool.rate_limits.tokens.is_some() {
        let mut best_trim: Option<(f64, String)> = None;
        for p in &provs {
            if let Some(st) = state.get(p) {
                if let Some(t) = st.trimmed_at {
                    if t > since
                        && best_trim
                            .as_ref()
                            .is_none_or(|(bt, bp)| t > *bt || (t == *bt && p > bp))
                    {
                        best_trim = Some((t, p.clone()));
                    }
                }
            }
        }
        if let Some((t, prov)) = best_trim {
            return Some(("rate_window", prov, t + settings.rate_window_s as f64));
        }
    }
    let mut recent: Vec<(f64, u64, String)> = Vec::new();
    for p in &provs {
        if let Some(st) = state.get(p) {
            for &(t, n) in &st.events {
                if t > since {
                    recent.push((t, n, p.clone()));
                }
            }
        }
    }
    recent.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let used_reqs = recent.len() as u64;
    let used_toks: u128 = recent.iter().map(|(_, n, _)| *n as u128).sum();
    let req_hit = pool
        .rate_limits
        .requests
        .is_some_and(|lim| used_reqs >= lim);
    let tok_hit = pool
        .rate_limits
        .tokens
        .is_some_and(|lim| used_toks >= lim as u128);
    if !recent.is_empty() && (req_hit || tok_hit) {
        return Some((
            "rate_window",
            recent[0].2.clone(),
            recent[0].0 + settings.rate_window_s as f64,
        ));
    }
    None
}

#[derive(Debug, Clone)]
struct PriorPool {
    state: String,
    latched: bool,
    since: Option<f64>,
    observed_at: f64,
}

fn prior_ok(prior: Option<&Map<String, Value>>, now: f64, skew: i64) -> Option<f64> {
    let p = prior?;
    if p.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return None;
    }
    let t = p.get("updated_at").and_then(finite_number)?;
    (t >= 0.0 && t <= now + skew as f64).then_some(t)
}

fn prior_pools(
    prior: Option<&Map<String, Value>>,
    now: f64,
    skew: i64,
) -> HashMap<String, PriorPool> {
    let mut before = HashMap::new();
    let Some(p) = prior else {
        return before;
    };
    let Some(t) = prior_ok(Some(p), now, skew) else {
        return before;
    };
    let max_age = DAY_S as f64;
    if now - t > max_age {
        return before;
    }
    let Some(pools_map) = p.get("pools").and_then(Value::as_object) else {
        return before;
    };

    if let Some(deferred) = p.get("deferred_latches").and_then(Value::as_object) {
        if deferred.len() <= MAX_POOLS {
            for (name, row_val) in deferred {
                if let Some(row) = row_val.as_object() {
                    let observed = row.get("observed_at").and_then(finite_number);
                    if pool_re().is_match(name) {
                        if let Some(obs) = observed {
                            if obs >= 0.0 && obs <= t && now - obs <= max_age {
                                before.insert(
                                    name.clone(),
                                    PriorPool {
                                        state: HOLD.to_owned(),
                                        latched: true,
                                        since: row.get("since").and_then(finite_number),
                                        observed_at: obs,
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    for (name, row_val) in pools_map {
        if !pool_re().is_match(name) {
            continue;
        }
        let Some(row) = row_val.as_object() else {
            continue;
        };
        let Some(state) = row.get("state").and_then(Value::as_str) else {
            continue;
        };
        if state != OPEN && state != HOLD {
            continue;
        }
        let reason = row.get("reason").and_then(Value::as_str).unwrap_or("");
        let latched = state == HOLD
            && (row.get("latched") == Some(&Value::Bool(true)) || LATCH_REASONS.contains(&reason));
        before.insert(
            name.clone(),
            PriorPool {
                state: state.to_owned(),
                latched,
                since: row.get("since").and_then(finite_number),
                observed_at: t.min(now),
            },
        );
    }

    before
}

fn switch_state(
    prior: Option<&Map<String, Value>>,
    enabled: bool,
    now: f64,
    skew: i64,
) -> SwitchState {
    let since = if prior_ok(prior, now, skew).is_some() {
        prior
            .and_then(|p| p.get("switch"))
            .and_then(Value::as_object)
            .filter(|sw| sw.get("enabled") == Some(&Value::Bool(enabled)))
            .and_then(|sw| sw.get("since"))
            .and_then(finite_number)
            .filter(|&s| s >= 0.0 && s <= now + skew as f64)
            .unwrap_or(now)
    } else {
        now
    };
    SwitchState { enabled, since }
}

pub fn decide(
    rows: &[ProjectedWindow],
    pools: &BTreeMap<String, PoolConfig>,
    settings: &GateSettings,
    now: f64,
    prior: Option<&Map<String, Value>>,
    raw_errors: &[String],
) -> GateDoc {
    decide_with_throttle(rows, pools, settings, now, prior, raw_errors, None)
}

pub fn decide_with_throttle(
    rows: &[ProjectedWindow],
    pools: &BTreeMap<String, PoolConfig>,
    settings: &GateSettings,
    now: f64,
    prior: Option<&Map<String, Value>>,
    raw_errors: &[String],
    throttle: Option<&Map<String, Value>>,
) -> GateDoc {
    let mut errors = Vec::new();
    for e in raw_errors {
        if !errors.contains(e) {
            errors.push(e.clone());
        }
    }
    let unreadable = errors.iter().any(|e| e.starts_with(UNREADABLE));
    let enabled = settings.enabled;

    let mut by_key: HashMap<String, Option<&ProjectedWindow>> = HashMap::new();
    for r in rows {
        if WINDOWS.contains(&r.window.as_str()) {
            let key = format!("{}/{}", r.provider, r.window);
            match by_key.entry(key) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    e.insert(None);
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(Some(r));
                }
            }
        }
    }

    let mut meters: BTreeMap<String, MeterDecision> = BTreeMap::new();
    for pool in pools.values() {
        for m in &pool.meters {
            if !meters.contains_key(m) {
                let prov = m.split_once('/').map(|(p, _)| p).unwrap_or("");
                let burn = settings.burn_providers.contains(prov);
                let row = by_key.get(m).and_then(|opt| *opt);
                let auto_burn = settings.pre_reset_burn_available
                    && fw_core::pacing::gate_pre_reset_burn_active(
                        &settings.provider_pacing,
                        prov,
                        |window| {
                            let row = by_key.get(&format!("{prov}/{window}")).copied().flatten()?;
                            if row.freshness != "fresh" || row.pace.level == "unknown" {
                                return None;
                            }
                            Some((row.usage_percent?, row.observed_at?, row.reset_at?))
                        },
                        now,
                    );
                let decision = meter_state_with_burn(row, settings.hold_at_pct, burn, auto_burn);
                meters.insert(m.clone(), decision);
            }
        }
    }

    let before = prior_pools(prior, now, settings.clock_skew_s);
    let throttle_state = if settings.throttle {
        parse_throttle_state(throttle, now, settings)
    } else {
        HashMap::new()
    };
    let mut out: BTreeMap<String, PoolDecision> = BTreeMap::new();

    for (name, pool) in pools {
        let was = before
            .get(name)
            .filter(|w| now - w.observed_at <= settings.prior_max_age_s as f64);
        let was_latched = was.is_some_and(|w| w.latched);

        let burning: Vec<String> = {
            let mut set = BTreeSet::new();
            for m in &pool.meters {
                if meters.get(m).is_some_and(|md| md.burn_mode) {
                    if let Some((prov, _)) = m.split_once('/') {
                        set.insert(prov.to_owned());
                    }
                }
            }
            set.into_iter().collect()
        };

        let mut p = PoolDecision {
            state: HOLD.to_owned(),
            reason: "config_invalid".to_owned(),
            meter: None,
            gap_pts: None,
            usage_percent: None,
            agents: pool.agents.clone(),
            dispatchers: pool.dispatchers.clone(),
            meters: pool.meters.clone(),
            enabled: pool.enabled,
            latched: false,
            since: now,
            previous: was.map(|w| w.state.clone()),
            burn_providers: burning,
            pace_only: false,
            step_down: None,
            provider: None,
            retry_at: None,
            failover: None,
        };

        if unreadable {
            p.reason = UNREADABLE.to_owned();
            p.latched = was_latched;
        } else if !enabled {
            p.state = OPEN.to_owned();
            p.reason = "gate_disabled".to_owned();
        } else if pool.invalid.is_some() {
            p.latched = was_latched;
        } else if !pool.enabled {
            p.state = OPEN.to_owned();
            p.reason = "pool_disabled".to_owned();
        } else if pool.meters.is_empty() {
            p.state = OPEN.to_owned();
            p.reason = "no_meter".to_owned();
        } else {
            let ms: Vec<(&str, &MeterDecision)> = pool
                .meters
                .iter()
                .map(|m| (m.as_str(), &meters[m]))
                .collect();
            let held: Vec<(usize, f64, &str, &MeterDecision)> = ms
                .iter()
                .filter(|(_, s)| s.state == HOLD)
                .map(|&(m, s)| {
                    let prio = HOLD_REASONS
                        .iter()
                        .position(|r| *r == s.reason)
                        .unwrap_or(HOLD_REASONS.len());
                    let neg_gap = -(s.gap_pts.unwrap_or(0.0));
                    (prio, neg_gap, m, s)
                })
                .collect();
            if !held.is_empty() {
                let (_, _, m, s) = held
                    .into_iter()
                    .min_by(|a, b| {
                        a.0.cmp(&b.0)
                            .then_with(|| a.1.total_cmp(&b.1))
                            .then_with(|| a.2.cmp(b.2))
                    })
                    .unwrap();
                let over = ms
                    .iter()
                    .any(|(_, x)| LATCH_REASONS.contains(&x.reason.as_str()));
                p.reason = s.reason.clone();
                p.meter = Some(m.to_owned());
                p.latched = LATCH_REASONS.contains(&s.reason.as_str()) || over || was_latched;
                p.gap_pts = s.gap_pts;
                p.usage_percent = s.usage_percent;
            } else {
                let paced: Vec<(&str, &MeterDecision)> =
                    ms.iter().copied().filter(|(_, s)| !s.burn_mode).collect();
                let pick_from = if !paced.is_empty() { &paced } else { &ms };
                let (m, s) = pick_from
                    .iter()
                    .copied()
                    .max_by(|a, b| {
                        a.1.gap_pts
                            .unwrap_or(f64::NEG_INFINITY)
                            .total_cmp(&b.1.gap_pts.unwrap_or(f64::NEG_INFINITY))
                            .then_with(|| a.0.cmp(b.0))
                    })
                    .unwrap();
                let gap = s.gap_pts.unwrap_or(0.0);
                if was_latched && !paced.is_empty() && gap > -settings.reopen_margin_pts {
                    p.reason = "reopen_wait".to_owned();
                    p.meter = Some(m.to_owned());
                    p.latched = true;
                } else {
                    p.state = OPEN.to_owned();
                    p.reason = "at_or_under_pace".to_owned();
                    p.meter = Some(m.to_owned());
                }
                p.gap_pts = s.gap_pts;
                p.usage_percent = s.usage_percent;
            }

            let soft_hold = PACE_HOLDS.contains(&p.reason.as_str());
            let hit = if !throttle_state.is_empty() && (p.state == OPEN || soft_hold) {
                check_throttled(pool, &throttle_state, settings, now)
            } else {
                None
            };
            if let Some((reason, prov, retry_at)) = hit {
                if p.state == OPEN {
                    p.state = HOLD.to_owned();
                    p.reason = reason.to_owned();
                    p.provider = Some(prov);
                    p.retry_at = Some(retry_at);
                }
            } else if soft_hold {
                if settings.pace_exemptions {
                    p.pace_only = true;
                }
                if !pool.agents.is_empty()
                    && pool
                        .agents
                        .iter()
                        .all(|a| pace_exempt(Some(a.as_str()), settings))
                {
                    p = apply_pace_exemption(&p, Some(&pool.agents[0]), settings);
                } else if settings.step_down && !settings.no_step_down_pools.contains(name) {
                    let provs: BTreeSet<&str> = pool
                        .meters
                        .iter()
                        .filter_map(|m| m.split_once('/').map(|(pr, _)| pr))
                        .collect();
                    if provs.len() == 1 {
                        let prov = *provs.iter().next().unwrap();
                        if settings.worker_tiers.contains_key(prov) {
                            p.step_down = Some(prov.to_owned());
                        }
                    }
                }
            }
        }

        p.since = match was {
            Some(w) if w.state == p.state => match w.since {
                Some(s) if s >= 0.0 && s <= w.observed_at.min(now) => s,
                _ => now,
            },
            _ => now,
        };
        out.insert(name.clone(), p);
    }

    // One-hop failover tagging.
    if settings.failover {
        let states_snapshot: HashMap<String, (String, String)> = out
            .iter()
            .map(|(n, p)| (n.clone(), (p.state.clone(), p.reason.clone())))
            .collect();
        for (name, p) in out.iter_mut() {
            if let Some(ref target) = pools[name].failover {
                let ok = p.state == HOLD && FAILOVER_REASONS.contains(&p.reason.as_str());
                if ok {
                    if let Some((t_state, t_reason)) = states_snapshot.get(target) {
                        if t_state == OPEN && FAILOVER_TARGET_REASONS.contains(&t_reason.as_str()) {
                            p.failover = Some(target.clone());
                        }
                    }
                }
            }
        }
    }

    let deferred_latches = if unreadable {
        let missing: BTreeMap<String, DeferredLatch> = before
            .iter()
            .filter(|(n, row)| !out.contains_key(*n) && row.latched)
            .map(|(n, row)| {
                (
                    n.clone(),
                    DeferredLatch {
                        observed_at: row.observed_at,
                        since: row.since,
                    },
                )
            })
            .collect();
        if !missing.is_empty() && missing.len() <= MAX_POOLS {
            Some(missing)
        } else {
            None
        }
    } else {
        None
    };

    GateDoc {
        schema: SCHEMA.to_owned(),
        updated_at: now,
        observed_at: iso_utc(now),
        enabled,
        switch: switch_state(prior, enabled, now, settings.clock_skew_s),
        meters,
        pools: out,
        errors,
        deferred_latches,
    }
}
