use super::*;

pub fn burn_providers(config: &Map<String, Value>) -> BTreeSet<String> {
    let modes = config.get("burn_mode").and_then(Value::as_object);
    let global_burn = config.get("burn");
    let mut out = BTreeSet::new();
    for provider in ["anthropic", "openai", "gemini", "antigravity_claude"] {
        let effective = modes.and_then(|m| m.get(provider)).or(global_burn);
        if effective == Some(&Value::Bool(true)) {
            out.insert(provider.to_owned());
        }
    }
    out
}

fn dispatch_block(config: &Map<String, Value>) -> (Option<&Map<String, Value>>, Vec<String>) {
    match config.get(CONFIG_KEY) {
        None | Some(Value::Null) => (None, Vec::new()),
        Some(Value::Object(m)) => (Some(m), Vec::new()),
        Some(_) => (None, vec![format!("{UNREADABLE}:block_invalid")]),
    }
}

fn parse_hook_settings(raw: Option<&Value>, errors: &mut Vec<String>) -> HookSettings {
    let mut out = HookSettings::defaults();
    let Some(raw) = raw else {
        return out;
    };
    if raw.is_null() {
        return out;
    }
    let Some(obj) = raw.as_object() else {
        errors.push("setting_invalid:hook".to_owned());
        return out;
    };

    let parse_str_map = |key: &str, target: &mut Vec<(String, String)>, errs: &mut Vec<String>| {
        if let Some(v) = obj.get(key) {
            if let Some(m) = v.as_object() {
                if m.values().all(Value::is_string) {
                    *target = m
                        .iter()
                        .map(|(k, val)| (k.clone(), val.as_str().unwrap().to_owned()))
                        .collect();
                    return;
                }
            }
            errs.push(format!("setting_invalid:hook.{key}"));
        }
    };

    let parse_str_list = |key: &str, target: &mut Vec<String>, errs: &mut Vec<String>| {
        if let Some(v) = obj.get(key) {
            if let Some(arr) = v.as_array() {
                if arr.iter().all(Value::is_string) {
                    *target = arr
                        .iter()
                        .map(|item| item.as_str().unwrap().to_owned())
                        .collect();
                    return;
                }
            }
            errs.push(format!("setting_invalid:hook.{key}"));
        }
    };

    parse_str_map("tools", &mut out.tools, errors);
    parse_str_list("shell_tools", &mut out.shell_tools, errors);
    parse_str_list("scripts", &mut out.scripts, errors);
    parse_str_list("title_delims", &mut out.title_delims, errors);
    parse_str_map("threads", &mut out.threads, errors);
    parse_str_map("targets", &mut out.targets, errors);

    out
}

fn validate_policy_list(v: &Value, re: &Regex) -> Option<Vec<String>> {
    let arr = v.as_array()?;
    if arr.len() > MAX_LABELS {
        return None;
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str()?;
        if !re.is_match(s) {
            return None;
        }
        let cf = casefold(s);
        if !seen.insert(cf.clone()) {
            return None;
        }
        out.push(cf);
    }
    Some(out)
}

fn validate_worker_tiers(v: &Value) -> Option<BTreeMap<String, Vec<String>>> {
    let obj = v.as_object()?;
    if obj.len() > MAX_PROVIDERS {
        return None;
    }
    let mut out = BTreeMap::new();
    for (prov, tiers_v) in obj {
        if !provider_re().is_match(prov) {
            return None;
        }
        let arr = tiers_v.as_array()?;
        if arr.len() < 2 || arr.len() > MAX_LABELS {
            return None;
        }
        let mut seen = HashSet::new();
        let mut tiers = Vec::with_capacity(arr.len());
        for item in arr {
            let s = item.as_str()?;
            if !model_re().is_match(s) || !seen.insert(casefold(s)) {
                return None;
            }
            tiers.push(s.to_owned());
        }
        out.insert(prov.clone(), tiers);
    }
    Some(out)
}

fn validate_worker_drivers(v: &Value) -> Option<BTreeMap<String, String>> {
    let obj = v.as_object()?;
    if obj.len() > MAX_PROVIDERS {
        return None;
    }
    let mut out = BTreeMap::new();
    for (drv, prov_v) in obj {
        let prov = prov_v.as_str()?;
        if !model_re().is_match(drv) || !provider_re().is_match(prov) {
            return None;
        }
        out.insert(drv.clone(), prov.to_owned());
    }
    Some(out)
}

pub fn settings(config: &Map<String, Value>) -> (GateSettings, Vec<String>) {
    let (block_opt, mut errors) = dispatch_block(config);
    let mut out = GateSettings {
        burn_providers: burn_providers(config),
        ..GateSettings::default()
    };
    let Some(block) = block_opt else {
        return (out, errors);
    };

    let mut parse_bool = |key: &str, dest: &mut bool| {
        if let Some(v) = block.get(key) {
            if let Some(b) = v.as_bool() {
                *dest = b;
            } else {
                errors.push(format!("setting_invalid:{key}"));
            }
        }
    };
    parse_bool("enabled", &mut out.enabled);
    parse_bool("step_down", &mut out.step_down);
    parse_bool("pace_exemptions", &mut out.pace_exemptions);
    parse_bool("daemon_file", &mut out.daemon_file);
    parse_bool("posts", &mut out.posts);
    parse_bool("mcp_tool", &mut out.mcp_tool);
    parse_bool("enforce", &mut out.enforce);
    parse_bool("throttle", &mut out.throttle);
    parse_bool("failover", &mut out.failover);

    if let Some(v) = block.get("pace_exempt_agents") {
        match validate_policy_list(v, label_re()) {
            Some(list) => out.pace_exempt_agents = list,
            None => errors.push("setting_invalid:pace_exempt_agents".to_owned()),
        }
    }
    if let Some(v) = block.get("orchestrators") {
        match validate_policy_list(v, label_re()) {
            Some(list) => out.orchestrators = list,
            None => errors.push("setting_invalid:orchestrators".to_owned()),
        }
    }
    if let Some(v) = block.get("no_step_down_pools") {
        match validate_policy_list(v, pool_re()) {
            Some(list) => out.no_step_down_pools = list,
            None => errors.push("setting_invalid:no_step_down_pools".to_owned()),
        }
    }
    if let Some(v) = block.get("worker_tiers") {
        match validate_worker_tiers(v) {
            Some(tiers) => out.worker_tiers = tiers,
            None => errors.push("setting_invalid:worker_tiers".to_owned()),
        }
    }
    if let Some(v) = block.get("worker_drivers") {
        match validate_worker_drivers(v) {
            Some(drivers) => out.worker_drivers = drivers,
            None => errors.push("setting_invalid:worker_drivers".to_owned()),
        }
    }

    let mut parse_f64 = |key: &str, lo: f64, hi: f64, dest: &mut f64| {
        if let Some(v) = block.get(key) {
            if let Some(n) = finite_number(v) {
                if (lo..=hi).contains(&n) {
                    *dest = n;
                    return;
                }
            }
            errors.push(format!("setting_invalid:{key}"));
        }
    };
    parse_f64(
        "reopen_margin_pts",
        0.0,
        PCT_MAX / 2.0,
        &mut out.reopen_margin_pts,
    );
    parse_f64("hold_at_pct", 1.0, PCT_MAX, &mut out.hold_at_pct);

    let mut parse_i64 = |key: &str, lo: i64, hi: i64, dest: &mut i64| {
        if let Some(v) = block.get(key) {
            if let Some(n) = finite_number(v) {
                if (lo as f64..=hi as f64).contains(&n) {
                    *dest = n as i64;
                    return;
                }
            }
            errors.push(format!("setting_invalid:{key}"));
        }
    };
    parse_i64("prior_max_age_s", MINUTE_S, DAY_S, &mut out.prior_max_age_s);
    parse_i64("post_min_gap_s", 0, DAY_S, &mut out.post_min_gap_s);
    parse_i64("doc_max_age_s", MINUTE_S, DAY_S, &mut out.doc_max_age_s);
    parse_i64("stuck_after_s", MINUTE_S, WEEK_S, &mut out.stuck_after_s);
    parse_i64("clock_skew_s", 0, HOUR_S, &mut out.clock_skew_s);
    parse_i64(
        "team_status_max_age_s",
        MINUTE_S,
        DAY_S,
        &mut out.team_status_max_age_s,
    );
    parse_i64(
        "retry_after_default_s",
        1,
        HOUR_S,
        &mut out.retry_after_default_s,
    );
    parse_i64(
        "retry_after_max_s",
        MINUTE_S,
        DAY_S,
        &mut out.retry_after_max_s,
    );
    parse_i64("rate_window_s", 1, HOUR_S, &mut out.rate_window_s);

    let mut parse_usize = |key: &str, lo: usize, hi: usize, dest: &mut usize| {
        if let Some(v) = block.get(key) {
            if let Some(n) = finite_number(v) {
                if (lo as f64..=hi as f64).contains(&n) {
                    *dest = n as usize;
                    return;
                }
            }
            errors.push(format!("setting_invalid:{key}"));
        }
    };
    parse_usize("max_doc_bytes", KIB, 16 * MIB, &mut out.max_doc_bytes);
    parse_usize(
        "hook_log_max_bytes",
        KIB,
        16 * MIB,
        &mut out.hook_log_max_bytes,
    );

    if let Some(v) = block.get("channel") {
        if v.is_null() {
            out.channel = None;
        } else if let Some(s) = v.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.channel = Some(trimmed.to_owned());
            } else {
                errors.push("setting_invalid:channel".to_owned());
            }
        } else {
            errors.push("setting_invalid:channel".to_owned());
        }
    }

    out.hook = parse_hook_settings(block.get("hook"), &mut errors);
    (out, errors)
}

fn parse_labels(val: Option<&Value>) -> Option<Vec<String>> {
    let arr = val?.as_array()?;
    if arr.len() > MAX_LABELS {
        return None;
    }
    let mut out = Vec::new();
    for item in arr {
        let s = item.as_str()?.trim();
        if !label_re().is_match(s) {
            return None;
        }
        if !out.iter().any(|x| x == s) {
            out.push(s.to_owned());
        }
    }
    Some(out)
}

fn salvage_labels(val: Option<&Value>, defaults: &[String]) -> Vec<String> {
    let mut configured = Vec::new();
    if let Some(arr) = val.and_then(Value::as_array) {
        for item in arr {
            let label = item.as_str().map(str::trim).unwrap_or("");
            let chars = label.chars().count();
            if chars > 0 && chars <= MAX_NAME_CHARS && !configured.iter().any(|x| x == label) {
                configured.push(label.to_owned());
                if configured.len() == MAX_LABELS {
                    break;
                }
            }
        }
    }
    let mut combined = Vec::new();
    for item in defaults.iter().chain(configured.iter()) {
        if !combined.iter().any(|x| x == item) {
            combined.push(item.clone());
        }
    }
    combined
}

pub fn parse_pool(name: &str, raw: &Value) -> Result<PoolConfig, &'static str> {
    if !pool_re().is_match(name) {
        return Err("pool_name_invalid");
    }
    let Some(obj) = raw.as_object() else {
        return Err("pool_fields_invalid");
    };
    const ALLOWED: [&str; 7] = [
        "agents",
        "dispatchers",
        "meters",
        "note",
        "enabled",
        "rate_limits",
        "failover",
    ];
    if obj.keys().any(|k| !ALLOWED.contains(&k.as_str())) {
        return Err("pool_fields_invalid");
    }
    let agents = parse_labels(obj.get("agents"));
    let dispatchers = if obj.contains_key("dispatchers") {
        parse_labels(obj.get("dispatchers"))
    } else {
        Some(Vec::new())
    };
    let (Some(agents), Some(dispatchers)) = (agents, dispatchers) else {
        return Err("pool_labels_invalid");
    };
    if agents.is_empty() {
        return Err("pool_labels_invalid");
    }
    let Some(meters_arr) = obj.get("meters").and_then(Value::as_array) else {
        return Err("pool_meters_invalid");
    };
    if meters_arr.len() > MAX_METERS {
        return Err("pool_meters_invalid");
    }
    let mut meters = Vec::new();
    for item in meters_arr {
        let Some(m) = item.as_str() else {
            return Err("pool_meters_invalid");
        };
        if !meter_re().is_match(m) {
            return Err("pool_meters_invalid");
        }
        if !meters.iter().any(|x| x == m) {
            meters.push(m.to_owned());
        }
    }
    let note = match obj.get("note") {
        None => String::new(),
        Some(Value::String(s)) if s.chars().count() <= MAX_NOTE_CHARS => s.clone(),
        _ => return Err("pool_note_invalid"),
    };
    let enabled = match obj.get("enabled") {
        None => true,
        Some(Value::Bool(b)) => *b,
        _ => return Err("pool_enabled_invalid"),
    };

    let rate_limits = RateLimits::parse(obj.get("rate_limits"))?;
    let failover = match obj.get("failover") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => Some(String::new()), // triggers pool_failover_invalid in load_pools
    };

    Ok(PoolConfig {
        agents,
        dispatchers,
        meters,
        note,
        enabled,
        rate_limits,
        failover,
        invalid: None,
    })
}

/// Load pools from `config.json` `dispatch_gate.pools` (commercial-neutral: no built-in personal pools).
pub fn load_pools(config: &Map<String, Value>) -> (BTreeMap<String, PoolConfig>, Vec<String>) {
    load_pools_over(config, &BTreeMap::new())
}

pub fn load_pools_over(
    config: &Map<String, Value>,
    builtins: &BTreeMap<String, Value>,
) -> (BTreeMap<String, PoolConfig>, Vec<String>) {
    let (block_opt, mut errors) = dispatch_block(config);
    let mut raw: BTreeMap<String, Value> = builtins.clone();
    if let Some(block) = block_opt {
        if let Some(extra_val) = block.get("pools") {
            if let Some(extra) = extra_val.as_object() {
                for (name, pool) in extra {
                    if pool.is_null() {
                        raw.remove(name);
                    } else {
                        raw.insert(name.clone(), pool.clone());
                    }
                }
            } else {
                errors.push(format!("{UNREADABLE}:pools_invalid"));
            }
        }
    }
    if raw.len() > MAX_POOLS {
        errors.push(format!("{UNREADABLE}:too_many_pools"));
        raw = builtins.clone();
    }

    let mut pools = BTreeMap::new();
    for (name, val) in &raw {
        let named = pool_re().is_match(name);
        match parse_pool(name, val) {
            Ok(pool) => {
                pools.insert(name.clone(), pool);
            }
            Err(err) => {
                errors.push(format!("{err}:{}", if named { name.as_str() } else { "?" }));
                if named {
                    let obj = val.as_object();
                    let builtin_obj = builtins.get(name).and_then(Value::as_object);
                    let default_agents = builtin_obj
                        .and_then(|b| b.get("agents"))
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let default_dispatchers = builtin_obj
                        .and_then(|b| b.get("dispatchers"))
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    pools.insert(
                        name.clone(),
                        PoolConfig {
                            agents: salvage_labels(
                                obj.and_then(|o| o.get("agents")),
                                &default_agents,
                            ),
                            dispatchers: salvage_labels(
                                obj.and_then(|o| o.get("dispatchers")),
                                &default_dispatchers,
                            ),
                            meters: Vec::new(),
                            note: String::new(),
                            enabled: true,
                            rate_limits: RateLimits::default(),
                            failover: None,
                            invalid: Some(err.to_owned()),
                        },
                    );
                }
            }
        }
    }

    let existing_names: HashSet<String> = pools.keys().cloned().collect();
    for (name, pool) in pools.iter_mut() {
        if let Some(ref target) = pool.failover {
            if target.is_empty() || target == name || !existing_names.contains(target) {
                errors.push(format!("pool_failover_invalid:{name}"));
                pool.failover = None;
            }
        }
    }
    (pools, errors)
}
