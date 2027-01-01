use super::*;

pub fn handle_call(
    skill_dir: &Path,
    args: &Map<String, Value>,
    now: f64,
) -> Result<ToolOutput, BadArguments> {
    let (config, cfg_errors) = load_config(skill_dir);
    let (settings, set_errors) = GateSettings::from_config(&config);
    if !settings.mcp_tool {
        return Ok(ToolOutput {
            payload: json!({
                "available": false,
                "state": HOLD,
                "reason": "tool_switched_off"
            }),
            is_error: true,
        });
    }

    let compact = match args.get("compact") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(BadArguments(
                "team_gate compact must be a boolean".to_owned(),
            ))
        }
    };

    let mut selector_count = 0usize;
    let mut pool_arg: Option<&str> = None;
    let mut agent_arg: Option<&str> = None;

    for (k, v) in args {
        if k == "compact" {
            continue;
        }
        if k != "pool" && k != "agent" {
            return Err(BadArguments(
                "team_gate takes one of pool or agent (a short string)".to_owned(),
            ));
        }
        let Some(s) = v.as_str() else {
            return Err(BadArguments(
                "team_gate takes one of pool or agent (a short string)".to_owned(),
            ));
        };
        let len = s.chars().count();
        if len == 0 || len > MAX_NAME_CHARS {
            return Err(BadArguments(
                "team_gate takes one of pool or agent (a short string)".to_owned(),
            ));
        }
        selector_count += 1;
        if k == "pool" {
            pool_arg = Some(s);
        } else {
            agent_arg = Some(s);
        }
    }
    if selector_count > 1 {
        return Err(BadArguments(
            "team_gate takes one of pool or agent (a short string)".to_owned(),
        ));
    }

    let (pools, pool_errors) = load_pools(&config);
    let mut errors: Vec<String> = Vec::new();
    for e in cfg_errors
        .into_iter()
        .chain(set_errors)
        .chain(pool_errors)
    {
        if !errors.contains(&e) {
            errors.push(e);
        }
    }
    let unreadable = errors.iter().any(|e| e.starts_with(UNREADABLE));

    let mut by_key: HashMap<String, Option<Value>> = HashMap::new();
    if settings.enabled && !unreadable {
        let usage = evaluate_usage_status(skill_dir, now);
        if let Some(rows) = usage.get("windows").and_then(Value::as_array) {
            for r in rows {
                if let (Some(prov), Some(win)) = (
                    r.get("provider").and_then(Value::as_str),
                    r.get("window").and_then(Value::as_str),
                ) {
                    if win == "five_hour" || win == "weekly" {
                        let key = format!("{prov}/{win}");
                        by_key
                            .entry(key)
                            .and_modify(|slot| *slot = None)
                            .or_insert(Some(r.clone()));
                    }
                }
            }
        }
    }

    let prior_val = if settings.daemon_file {
        resolve_skill_root(skill_dir)
            .and_then(|root| read_json_object(&root.join("daemon").join(GATE_FILE), Some(&root)).value)
    } else {
        None
    };
    let prior_pools = load_prior_pools(prior_val.as_ref(), now, settings.clock_skew_s);

    let throttle_val = if settings.throttle {
        resolve_skill_root(skill_dir).and_then(|root| {
            read_json_object(&root.join("daemon").join(THROTTLE_FILE), Some(&root)).value
        })
    } else {
        None
    };
    let throttle_state = load_throttle_state(throttle_val.as_ref(), now, &settings);

    let pacing = resolve_skill_root(skill_dir).and_then(|root| {
        let result = read_json_object(&root.join("daemon").join("toggles.json"), Some(&root));
        match result.state {
            SourceState::Ok => result.value.map(|v| v["provider_pacing"].clone()),
            SourceState::Missing => Some(Value::Null),
            _ => None,
        }
    });
    let mut meter_decisions: HashMap<String, MeterDecision> = HashMap::new();
    for spec in pools.values() {
        for m in &spec.meters {
            if !meter_decisions.contains_key(m) {
                let prov = m.split('/').next().unwrap_or("");
                let burn = settings.burn_providers.contains(prov);
                let row = by_key.get(m).and_then(Option::as_ref);
                let auto_burn = pacing.as_ref().is_some_and(|profiles| {
                    fw_core::pacing::gate_pre_reset_burn_active(profiles, prov, |window| {
                        let row = by_key.get(&format!("{prov}/{window}"))?.as_ref()?;
                        if row["freshness"] != "fresh" || row["pace"]["level"] == "unknown" {
                            return None;
                        }
                        Some((
                            row["usage_percent"].as_f64()?,
                            row["observed_at"].as_f64()?,
                            row["reset_at"].as_f64()?,
                        ))
                    }, now)
                });
                let row = row.filter(|r| {
                    r["freshness"] == "fresh"
                        && r["pace"]["level"].as_str().is_some_and(|level| level != "unknown")
                });
                let decision = evaluate_meter(
                    json_finite(row.map(|r| &r["usage_percent"])),
                    json_finite(row.map(|r| &r["pace"]["gap_pts"])),
                    json_finite(row.map(|r| &r["pace"]["elapsed_pct"])),
                    settings.hold_at_pct,
                    burn,
                    auto_burn,
                );
                meter_decisions.insert(m.clone(), decision);
            }
        }
    }

    let hold_rank = |reason: &str| match reason {
        "unknown" => 0usize,
        "at_cap" => 1,
        "over_pace" => 2,
        _ => 3,
    };

    let stopped = resolve_skill_root(skill_dir)
        .is_none_or(|root| fw_core::storage::estop_active(&root, "daemon"));
    let mut evaluated_pools: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for (name, spec) in &pools {
        let was = prior_pools
            .get(name)
            .filter(|w| now - w.observed_at <= settings.prior_max_age_s);
        let was_latched = was.is_some_and(|w| w.latched);

        let mut p = Map::new();
        p.insert("pool".to_owned(), json!(name));
        p.insert("state".to_owned(), json!(HOLD));
        p.insert("reason".to_owned(), json!("config_invalid"));
        p.insert("meter".to_owned(), Value::Null);
        p.insert("gap_pts".to_owned(), Value::Null);
        p.insert("usage_percent".to_owned(), Value::Null);
        p.insert("agents".to_owned(), json!(spec.agents));
        p.insert("dispatchers".to_owned(), json!(spec.dispatchers));
        p.insert("meters".to_owned(), json!(spec.meters));
        p.insert("enabled".to_owned(), Value::Bool(spec.enabled));
        p.insert("latched".to_owned(), Value::Bool(false));

        let mut burning_provs: Vec<String> = spec
            .meters
            .iter()
            .filter(|m| meter_decisions.get(*m).is_some_and(|d| d.burn_mode))
            .filter_map(|m| m.split('/').next().map(ToOwned::to_owned))
            .collect();
        burning_provs.sort();
        burning_provs.dedup();
        if !burning_provs.is_empty() {
            p.insert("burn_providers".to_owned(), json!(burning_provs));
        }

        if unreadable {
            p.insert("reason".to_owned(), json!(UNREADABLE));
            p.insert("latched".to_owned(), Value::Bool(was_latched));
        } else if !settings.enabled {
            p.insert("state".to_owned(), json!(OPEN));
            p.insert("reason".to_owned(), json!("gate_disabled"));
        } else if spec.invalid.is_some() {
            p.insert("latched".to_owned(), Value::Bool(was_latched));
        } else if !spec.enabled {
            p.insert("state".to_owned(), json!(OPEN));
            p.insert("reason".to_owned(), json!("pool_disabled"));
        } else if spec.meters.is_empty() {
            p.insert("state".to_owned(), json!(OPEN));
            p.insert("reason".to_owned(), json!("no_meter"));
        } else {
            let ms: Vec<(&String, &MeterDecision)> = spec
                .meters
                .iter()
                .filter_map(|m| meter_decisions.get(m).map(|d| (m, d)))
                .collect();
            let held: Vec<(&String, &MeterDecision)> =
                ms.iter().copied().filter(|(_, d)| d.state == HOLD).collect();
            if !held.is_empty() {
                let (m, d) = held
                    .into_iter()
                    .min_by(|(m1, d1), (m2, d2)| {
                        hold_rank(d1.reason)
                            .cmp(&hold_rank(d2.reason))
                            .then_with(|| {
                                let g1 = -(d1.gap_pts.unwrap_or(0.0));
                                let g2 = -(d2.gap_pts.unwrap_or(0.0));
                                g1.total_cmp(&g2)
                            })
                            .then_with(|| m1.cmp(m2))
                    })
                    .unwrap();
                let any_latch_reason = ms
                    .iter()
                    .any(|(_, x)| matches!(x.reason, "over_pace" | "at_cap" | "reopen_wait"));
                p.insert("reason".to_owned(), json!(d.reason));
                p.insert("meter".to_owned(), json!(m));
                p.insert("gap_pts".to_owned(), json!(d.gap_pts));
                p.insert("usage_percent".to_owned(), json!(d.usage_percent));
                p.insert(
                    "latched".to_owned(),
                    Value::Bool(any_latch_reason || was_latched),
                );
            } else {
                let paced: Vec<(&String, &MeterDecision)> =
                    ms.iter().copied().filter(|(_, d)| !d.burn_mode).collect();
                let pool_set = if !paced.is_empty() { &paced } else { &ms };
                let (m, d) = pool_set
                    .iter()
                    .copied()
                    .max_by(|(m1, d1), (m2, d2)| {
                        d1.gap_pts
                            .unwrap_or(f64::NEG_INFINITY)
                            .total_cmp(&d2.gap_pts.unwrap_or(f64::NEG_INFINITY))
                            .then_with(|| m1.cmp(m2))
                    })
                    .unwrap();
                p.insert("meter".to_owned(), json!(m));
                p.insert("gap_pts".to_owned(), json!(d.gap_pts));
                p.insert("usage_percent".to_owned(), json!(d.usage_percent));
                if was_latched
                    && !paced.is_empty()
                    && d.gap_pts.is_some_and(|g| g > -settings.reopen_margin_pts)
                {
                    p.insert("reason".to_owned(), json!("reopen_wait"));
                    p.insert("latched".to_owned(), Value::Bool(true));
                } else {
                    p.insert("state".to_owned(), json!(OPEN));
                    p.insert("reason".to_owned(), json!("at_or_under_pace"));
                }
            }

            let cur_state = p.get("state").and_then(Value::as_str).unwrap_or(HOLD);
            let cur_reason = p.get("reason").and_then(Value::as_str).unwrap_or("");
            let soft_hold = matches!(cur_reason, "over_pace" | "reopen_wait");
            let hit = if !throttle_state.is_empty() && (cur_state == OPEN || soft_hold) {
                check_throttled(spec, &throttle_state, &settings, now)
            } else {
                None
            };
            if let Some((why, prov, retry_at)) = hit {
                if cur_state == OPEN {
                    p.insert("state".to_owned(), json!(HOLD));
                    p.insert("reason".to_owned(), json!(why));
                    p.insert("provider".to_owned(), json!(prov));
                    p.insert("retry_at".to_owned(), json!(retry_at));
                }
            } else if soft_hold {
                if settings.pace_exemptions
                    && !spec.agents.is_empty()
                    && spec
                        .agents
                        .iter()
                        .all(|a| settings.pace_exempt_agents.contains(&casefold(a.trim())))
                {
                    p.insert("state".to_owned(), json!(OPEN));
                    p.insert("reason".to_owned(), json!("pace_exempt"));
                    p.insert("latched".to_owned(), Value::Bool(false));
                } else if settings.step_down && !settings.no_step_down_pools.contains(&casefold(name))
                {
                    let unique_provs: HashSet<&str> = spec
                        .meters
                        .iter()
                        .filter_map(|m| m.split('/').next())
                        .collect();
                    if unique_provs.len() == 1 {
                        let prov = *unique_provs.iter().next().unwrap();
                        if settings
                            .worker_tiers
                            .get(prov)
                            .is_some_and(|tiers| tiers.len() >= 2)
                        {
                            p.insert("step_down".to_owned(), json!(prov));
                        }
                    }
                }
            }
        }

        if stopped {
            p.insert("state".to_owned(), json!(HOLD));
            p.insert("reason".to_owned(), json!("estop_active"));
            p.remove("step_down");
        }
        let cur_state = p.get("state").and_then(Value::as_str).unwrap_or(HOLD);
        let since = was
            .filter(|w| w.state == cur_state)
            .and_then(|w| w.since.filter(|s| *s >= 0.0 && *s <= w.observed_at.min(now)))
            .unwrap_or(now);
        p.insert("since".to_owned(), json!(since));
        p.insert(
            "previous".to_owned(),
            was.map(|w| Value::String(w.state.clone()))
                .unwrap_or(Value::Null),
        );
        evaluated_pools.insert(name.clone(), p);
    }

    // Failover resolution (one hop to an open healthy target pool).
    let open_healthy: HashSet<String> = evaluated_pools
        .iter()
        .filter(|(_, p)| {
            p.get("state").and_then(Value::as_str) == Some(OPEN)
                && matches!(
                    p.get("reason").and_then(Value::as_str),
                    Some("at_or_under_pace") | Some("no_meter")
                )
        })
        .map(|(k, _)| k.clone())
        .collect();

    for (name, p) in &mut evaluated_pools {
        let target = pools.get(name).and_then(|s| s.failover.as_ref());
        let state = p.get("state").and_then(Value::as_str).unwrap_or("");
        let reason = p.get("reason").and_then(Value::as_str).unwrap_or("");
        let eligible_reason = matches!(
            reason,
            "cooldown" | "rate_window" | "at_cap" | "over_pace" | "reopen_wait"
        );
        let resolved = if settings.failover && state == HOLD && eligible_reason {
            target
                .filter(|t| open_healthy.contains(*t))
                .cloned()
                .map(Value::String)
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        p.insert("failover".to_owned(), resolved);
    }

    // Query selection (pool, agent, or all pools).
    let selected_names: Vec<String> = if let Some(pool_name) = pool_arg {
        if !evaluated_pools.contains_key(pool_name) {
            return Ok(ToolOutput {
                payload: json!({
                    "available": false,
                    "state": HOLD,
                    "reason": "unknown_pool",
                    "error": "unknown pool"
                }),
                is_error: true,
            });
        }
        vec![pool_name.to_owned()]
    } else if let Some(agent_name) = agent_arg {
        let needle = casefold(agent_name.trim());
        let matches: Vec<String> = pools
            .iter()
            .filter(|(n, spec)| {
                casefold(n) == needle || spec.agents.iter().any(|a| casefold(a) == needle)
            })
            .map(|(n, _)| n.clone())
            .collect();
        if matches.is_empty() {
            return Ok(ToolOutput {
                payload: json!({
                    "available": false,
                    "state": HOLD,
                    "reason": "unknown_pool",
                    "error": "no pool lists agent"
                }),
                is_error: true,
            });
        }
        matches
    } else {
        evaluated_pools.keys().cloned().collect()
    };

    let mut picked: Vec<Map<String, Value>> = selected_names
        .iter()
        .filter_map(|n| evaluated_pools.get(n).cloned())
        .collect();
    for row in &mut picked {
        if row.get("state").and_then(Value::as_str) == Some(HOLD)
            && row.get("step_down").and_then(Value::as_str).is_some()
        {
            let pool_name = row
                .get("pool")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let recipients: Vec<String> = if let Some(agent_name) = agent_arg {
                vec![agent_name.to_owned()]
            } else {
                let pool_agents: Vec<String> = row
                    .get("agents")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                if pool_agents.is_empty() {
                    vec![pool_name.clone()]
                } else {
                    pool_agents
                }
            };
            if !candidate_step_down(
                &evaluated_pools,
                &pools,
                &pool_name,
                &recipients,
                &settings,
            ) {
                row.remove("step_down");
            }
        }
    }
    let held: Vec<&Map<String, Value>> = picked
        .iter()
        .filter(|p| p.get("state").and_then(Value::as_str) == Some(HOLD))
        .collect();
    let hard: Vec<&Map<String, Value>> = held
        .iter()
        .copied()
        .filter(|p| {
            !(p.get("step_down").and_then(Value::as_str).is_some()
                && matches!(
                    p.get("reason").and_then(Value::as_str),
                    Some("over_pace") | Some("reopen_wait")
                ))
        })
        .collect();

    let empty_reason = if settings.enabled {
        "no_pools"
    } else {
        "gate_disabled"
    };
    let first_row = hard.first().or_else(|| held.first()).copied().or_else(|| picked.first());
    let mut reason = first_row
        .and_then(|r| r.get("reason"))
        .and_then(Value::as_str)
        .unwrap_or(empty_reason)
        .to_owned();
    if stopped {
        reason = "estop_active".to_owned();
    } else if unreadable && pool_arg.is_none() && agent_arg.is_none() {
        reason = "input_unreadable".to_owned();
    }
    let state = if stopped || !hard.is_empty() || unreadable {
        HOLD
    } else if !held.is_empty() {
        STEP_DOWN_STATE
    } else {
        OPEN
    };
    let admitted = state == OPEN && !unreadable;
    let failover = if !held.is_empty() {
        first_row.and_then(|r| r.get("failover")).cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };

    let mut answer = Map::new();
    answer.insert("available".to_owned(), Value::Bool(!unreadable));
    answer.insert("state".to_owned(), json!(state));
    answer.insert("reason".to_owned(), json!(reason));
    answer.insert("admitted".to_owned(), Value::Bool(admitted));
    answer.insert("observed_at".to_owned(), json!(format_iso_sec(now)));
    answer.insert(
        "pools".to_owned(),
        Value::Array(picked.into_iter().map(Value::Object).collect()),
    );
    answer.insert("errors".to_owned(), json!(errors));
    answer.insert("input_unreadable".to_owned(), Value::Bool(unreadable));
    answer.insert("enabled".to_owned(), Value::Bool(settings.enabled));
    answer.insert("failover".to_owned(), failover);

    let payload = if compact {
        compact_team_gate(&answer)
    } else {
        Value::Object(answer)
    };

    Ok(ToolOutput {
        payload,
        is_error: unreadable,
    })
}
