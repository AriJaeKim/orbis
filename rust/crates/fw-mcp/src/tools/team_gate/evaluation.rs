use super::*;

#[derive(Debug, Clone)]
struct PriorPool {
    state: String,
    latched: bool,
    since: Option<f64>,
    observed_at: f64,
}

fn load_prior_pools(prior: Option<&Value>, now: f64, skew: f64) -> HashMap<String, PriorPool> {
    let mut out = HashMap::new();
    let Some(obj) = prior.and_then(Value::as_object) else {
        return out;
    };
    if obj.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return out;
    }
    let Some(t) = json_finite(obj.get("updated_at")).filter(|t| *t >= 0.0 && *t <= now + skew) else {
        return out;
    };
    if now - t > DAY_S {
        return out;
    }
    if let Some(deferred) = obj.get("deferred_latches").and_then(Value::as_object) {
        if deferred.len() <= MAX_POOLS {
            for (name, row) in deferred {
                if let Some(obs) = row
                    .as_object()
                    .and_then(|r| json_finite(r.get("observed_at")))
                {
                    if pool_re().is_match(name) && obs >= 0.0 && obs <= t && now - obs <= DAY_S {
                        out.insert(
                            name.clone(),
                            PriorPool {
                                state: HOLD.to_owned(),
                                latched: true,
                                since: row.as_object().and_then(|r| json_finite(r.get("since"))),
                                observed_at: obs,
                            },
                        );
                    }
                }
            }
        }
    }
    if let Some(pools) = obj.get("pools").and_then(Value::as_object) {
        for (name, row) in pools {
            let Some(r) = row.as_object() else {
                continue;
            };
            let Some(st) = r.get("state").and_then(Value::as_str) else {
                continue;
            };
            if pool_re().is_match(name) && (st == OPEN || st == HOLD) {
                let reason = r.get("reason").and_then(Value::as_str).unwrap_or("");
                let latched = st == HOLD
                    && (r.get("latched").and_then(Value::as_bool) == Some(true)
                        || matches!(reason, "over_pace" | "at_cap" | "reopen_wait"));
                out.insert(
                    name.clone(),
                    PriorPool {
                        state: st.to_owned(),
                        latched,
                        since: json_finite(r.get("since")),
                        observed_at: t.min(now),
                    },
                );
            }
        }
    }
    out
}

#[derive(Debug, Clone)]
struct ProviderThrottle {
    cooldown_until: Option<f64>,
    events: Vec<(f64, u64)>,
    trimmed_at: Option<f64>,
}

fn load_throttle_state(
    throttle: Option<&Value>,
    now: f64,
    settings: &GateSettings,
) -> HashMap<String, ProviderThrottle> {
    let mut out = HashMap::new();
    let Some(obj) = throttle.and_then(Value::as_object) else {
        return out;
    };
    if obj.get("schema").and_then(Value::as_str) != Some(THROTTLE_SCHEMA) {
        return out;
    }
    let Some(provs) = obj.get("providers").and_then(Value::as_object) else {
        return out;
    };
    if provs.len() > MAX_PROVIDERS {
        return out;
    }
    let cutoff = now - settings.rate_window_s;
    for (prov, entry) in provs {
        if !provider_re().is_match(prov) {
            continue;
        }
        let Some(e) = entry.as_object() else {
            continue;
        };
        let cooldown = json_finite(e.get("cooldown_until")).filter(|u| *u > now);
        let trimmed = json_finite(e.get("trimmed_at")).filter(|t| *t > cutoff && *t <= now + settings.clock_skew_s);
        let mut events = Vec::new();
        if let Some(arr) = e.get("events").and_then(Value::as_array) {
            for item in arr.iter().take(MAX_THROTTLE_EVENTS) {
                if let Some(pair) = item.as_array() {
                    if pair.len() == 2 {
                        if let (Some(ts), Some(tok)) = (json_finite(pair.first()), pair[1].as_u64()) {
                            if ts > cutoff && ts <= now + settings.clock_skew_s {
                                events.push((ts, tok));
                            }
                        }
                    }
                }
            }
        }
        out.insert(
            prov.clone(),
            ProviderThrottle {
                cooldown_until: cooldown,
                events,
                trimmed_at: trimmed,
            },
        );
    }
    out
}

fn check_throttled(
    pool: &PoolSpec,
    throttle_state: &HashMap<String, ProviderThrottle>,
    settings: &GateSettings,
    now: f64,
) -> Option<(&'static str, String, f64)> {
    let mut provs: Vec<&str> = pool
        .meters
        .iter()
        .filter_map(|m| m.split('/').next())
        .collect();
    provs.sort_unstable();
    provs.dedup();

    // Cooldown takes precedence over rate_window.
    let mut worst_cd: Option<(f64, String)> = None;
    for &p in &provs {
        if let Some(cd) = throttle_state.get(p).and_then(|st| st.cooldown_until) {
            if cd > now && worst_cd.as_ref().is_none_or(|(cur, _)| cd > *cur) {
                worst_cd = Some((cd, p.to_owned()));
            }
        }
    }
    if let Some((until, prov)) = worst_cd {
        return Some(("cooldown", prov, until));
    }

    if pool.rate_limits.is_empty() {
        return None;
    }
    let (req_lim, tok_lim) = (pool.rate_limits.requests, pool.rate_limits.tokens);
    let since = now - settings.rate_window_s;
    if tok_lim.is_some() {
        for &p in &provs {
            if let Some(t) = throttle_state.get(p).and_then(|st| st.trimmed_at) {
                if t > since {
                    return Some(("rate_window", p.to_owned(), t + settings.rate_window_s));
                }
            }
        }
    }
    let mut recent: Vec<(f64, u64, &str)> = Vec::new();
    for &p in &provs {
        if let Some(st) = throttle_state.get(p) {
            for &(t, n) in &st.events {
                if t > since {
                    recent.push((t, n, p));
                }
            }
        }
    }
    recent.sort_by(|a, b| a.0.total_cmp(&b.0));
    if recent.is_empty() {
        return None;
    }
    let req_count = recent.len() as u64;
    let tok_sum: u64 = recent.iter().map(|(_, n, _)| *n).fold(0u64, u64::saturating_add);
    let exceeded = req_lim.is_some_and(|lim| req_count >= lim)
        || tok_lim.is_some_and(|lim| tok_sum >= lim);
    if exceeded {
        return Some((
            "rate_window",
            recent[0].2.to_owned(),
            recent[0].0 + settings.rate_window_s,
        ));
    }
    None
}

fn match_label(text: &str, labels: &HashSet<String>, delims: &[String]) -> Option<String> {
    let trimmed: String = text.chars().take(MAX_HOOK_TEXT_CHARS).collect();
    let t = casefold(trimmed.trim());
    if t.is_empty() {
        return None;
    }
    let folded_delims: Vec<String> = delims.iter().map(|d| casefold(d)).collect();
    labels
        .iter()
        .filter(|lab| !lab.is_empty())
        .filter(|lab| {
            t == **lab
                || folded_delims
                    .iter()
                    .any(|d| t.starts_with(&format!("{lab}{d}")))
        })
        .max_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)))
        .cloned()
}

fn is_orchestrator(text: &str, settings: &GateSettings) -> bool {
    match_label(text, &settings.orchestrators, &settings.title_delims).is_some()
}

fn is_pace_exempt(agent: &str, settings: &GateSettings) -> bool {
    settings.pace_exemptions && settings.pace_exempt_agents.contains(&casefold(agent.trim()))
}

fn pool_labels(
    pools: &BTreeMap<String, PoolSpec>,
    settings: &GateSettings,
    include_pool_names: bool,
) -> HashMap<String, Vec<String>> {
    let mut recipient_names: HashSet<String> = DEFAULT_PACE_EXEMPT_AGENTS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    recipient_names.extend(settings.pace_exempt_agents.iter().cloned());

    let mut labels: HashMap<String, Vec<String>> = HashMap::new();
    for (name, pool) in pools {
        let dispatchers: HashSet<String> = pool.dispatchers.iter().map(|d| casefold(d)).collect();
        let mut agents: HashSet<String> = pool
            .agents
            .iter()
            .map(|a| casefold(a))
            .filter(|a| !dispatchers.contains(a) || recipient_names.contains(a))
            .collect();
        if include_pool_names {
            agents.insert(casefold(name));
        }
        for label in agents {
            labels.entry(label).or_default().push(name.clone());
        }
    }
    labels
}

fn is_step_down_model(
    row: &Map<String, Value>,
    driver: &str,
    model: &str,
    settings: &GateSettings,
) -> bool {
    if !settings.step_down || row.get("state").and_then(Value::as_str) != Some(HOLD) {
        return false;
    }
    if !matches!(
        row.get("reason").and_then(Value::as_str),
        Some("over_pace") | Some("reopen_wait")
    ) {
        return false;
    }
    let Some(provider) = settings.worker_drivers.get(driver) else {
        return false;
    };
    if row.get("step_down").and_then(Value::as_str) != Some(provider.as_str()) {
        return false;
    }
    settings
        .worker_tiers
        .get(provider)
        .is_some_and(|tiers| tiers.len() >= 2 && tiers[1..].iter().any(|m| m == model))
}

/// True iff at least one recipient passes authoritative admission via `STEP_DOWN` on `pool_name`
/// using a configured `(worker_driver, cheaper_worker_tier_model)` combination
/// (parity with `usage-ledger/scripts/team_gate.py::_candidate_step_down`).
fn candidate_step_down(
    evaluated_pools: &BTreeMap<String, Map<String, Value>>,
    pools: &BTreeMap<String, PoolSpec>,
    pool_name: &str,
    recipients: &[String],
    settings: &GateSettings,
) -> bool {
    if !settings.step_down || settings.worker_drivers.is_empty() {
        return false;
    }

    let mut pairs: Vec<(&str, &str)> = Vec::new();
    for (drv, prov) in &settings.worker_drivers {
        if let Some(tiers) = settings.worker_tiers.get(prov) {
            if tiers.len() >= 2 {
                for mdl in &tiers[1..] {
                    pairs.push((drv.as_str(), mdl.as_str()));
                }
            }
        }
    }
    if pairs.is_empty() {
        return false;
    }

    let labels = pool_labels(pools, settings, true);
    let workers = pool_labels(pools, settings, false);
    let label_keys: HashSet<String> = labels.keys().cloned().collect();
    let worker_keys: HashSet<String> = workers.keys().cloned().collect();
    let pool_names: HashSet<String> = pools.keys().map(|n| casefold(n)).collect();

    let mut standing: HashSet<String> = DEFAULT_PACE_EXEMPT_AGENTS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    standing.extend(settings.pace_exempt_agents.iter().cloned());

    let mut dispatchers: HashSet<String> = HashSet::new();
    for pool in pools.values() {
        for d in &pool.dispatchers {
            let folded = casefold(d);
            if !standing.contains(&folded) && !worker_keys.contains(&folded) {
                dispatchers.insert(folded);
            }
        }
    }

    for recipient in recipients {
        let title = casefold(recipient.trim());
        if title.is_empty() {
            continue;
        }
        let label = match_label(&title, &label_keys, &settings.title_delims);
        let worker = match_label(&title, &worker_keys, &settings.title_delims);
        let dispatcher = match_label(&title, &dispatchers, &settings.title_delims);
        let blocked = is_orchestrator(&title, settings)
            || dispatcher
                .as_ref()
                .is_some_and(|d| worker.as_ref().is_none_or(|w| d.len() >= w.len()));
        if blocked {
            continue;
        }
        let eligible_worker = worker
            .as_ref()
            .filter(|w| label.as_ref().is_none_or(|l| w.len() >= l.len()) && !pool_names.contains(w.as_str()));
        let Some(worker_name) = eligible_worker else {
            continue;
        };

        let exempt = is_pace_exempt(worker_name, settings);

        // Resolve all pools bound to this recipient + `pool_name`.
        let mut matched_pools: Vec<String> = vec![pool_name.to_owned()];
        for (n, spec) in pools {
            if (casefold(n) == title || spec.agents.iter().any(|a| casefold(a) == title))
                && !matched_pools.contains(n)
            {
                matched_pools.push(n.clone());
            }
        }
        if let Some(ref lab) = label {
            if let Some(lab_pools) = labels.get(lab) {
                for n in lab_pools {
                    if !matched_pools.contains(n) {
                        matched_pools.push(n.clone());
                    }
                }
            }
        }

        for &(drv, mdl) in &pairs {
            let mut all_admitted = true;
            let mut stepped_target = false;
            for m_name in &matched_pools {
                let Some(row) = evaluated_pools.get(m_name) else {
                    all_admitted = false;
                    break;
                };
                let state = row.get("state").and_then(Value::as_str).unwrap_or(HOLD);
                let reason = row.get("reason").and_then(Value::as_str).unwrap_or("");
                if state == OPEN {
                    continue;
                }
                if exempt
                    && matches!(reason, "over_pace" | "reopen_wait")
                    && row.get("retry_at").is_none()
                {
                    // Admitted via pace_exempt, not STEP_DOWN.
                    continue;
                }
                if is_step_down_model(row, drv, mdl, settings) {
                    if m_name == pool_name {
                        stepped_target = true;
                    }
                    continue;
                }
                all_admitted = false;
                break;
            }
            if all_admitted && stepped_target {
                return true;
            }
        }
    }

    false
}

fn format_iso_sec(now: f64) -> String {
    let ts = Timestamp::from_second(now.trunc() as i64).unwrap_or(Timestamp::UNIX_EPOCH);
    let dt = jiff::tz::Offset::UTC.to_datetime(ts);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

fn compact_gate_pool(pool: &Map<String, Value>) -> Value {
    let mut row = Map::new();
    for k in ["pool", "state", "reason"] {
        if let Some(v) = pool.get(k) {
            row.insert(k.to_owned(), v.clone());
        }
    }
    for k in [
        "meter",
        "usage_percent",
        "gap_pts",
        "step_down",
        "failover",
        "retry_at",
        "provider",
        "burn_providers",
    ] {
        if let Some(v) = pool.get(k) {
            if !v.is_null() && !matches!(v, Value::Array(a) if a.is_empty()) {
                row.insert(k.to_owned(), v.clone());
            }
        }
    }
    if pool.get("latched").and_then(Value::as_bool) == Some(true) {
        row.insert("latched".to_owned(), Value::Bool(true));
    }
    Value::Object(row)
}

fn compact_team_gate(result: &Map<String, Value>) -> Value {
    let pools = result
        .get("pools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut non_open = Vec::new();
    let mut open_n = 0usize;
    let mut step_down_n = 0usize;
    let mut hold_n = 0usize;

    for p in &pools {
        let Some(pm) = p.as_object() else {
            continue;
        };
        if pm.get("state").and_then(Value::as_str) == Some(OPEN) {
            open_n += 1;
        } else {
            if pm.get("step_down").and_then(Value::as_str).is_some() {
                step_down_n += 1;
            } else {
                hold_n += 1;
            }
            non_open.push(compact_gate_pool(pm));
        }
    }

    let mut out = Map::new();
    out.insert(
        "available".to_owned(),
        result.get("available").cloned().unwrap_or(json!(false)),
    );
    out.insert(
        "state".to_owned(),
        result.get("state").cloned().unwrap_or(json!(HOLD)),
    );
    out.insert(
        "reason".to_owned(),
        result.get("reason").cloned().unwrap_or(json!("unknown")),
    );
    out.insert(
        "admitted".to_owned(),
        result.get("admitted").cloned().unwrap_or(json!(false)),
    );
    out.insert(
        "observed_at".to_owned(),
        result.get("observed_at").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "enabled".to_owned(),
        result.get("enabled").cloned().unwrap_or(json!(true)),
    );
    out.insert(
        "input_unreadable".to_owned(),
        result
            .get("input_unreadable")
            .cloned()
            .unwrap_or(json!(false)),
    );
    out.insert(
        "counts".to_owned(),
        json!({
            "total": pools.len(),
            "open": open_n,
            "step_down": step_down_n,
            "hold": hold_n
        }),
    );
    out.insert("pools".to_owned(), Value::Array(non_open));
    if let Some(fo) = result.get("failover").filter(|v| !v.is_null()) {
        out.insert("failover".to_owned(), fo.clone());
    }
    if let Some(errs) = result
        .get("errors")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        out.insert("errors".to_owned(), Value::Array(errs.clone()));
    }
    Value::Object(out)
}

mod call;
pub use call::handle_call;
