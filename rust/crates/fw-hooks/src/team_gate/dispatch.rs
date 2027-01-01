use super::*;

// ---------------------------------------------------------------- roster, labels, step-down, admission

pub fn pool_labels(
    pools: &BTreeMap<String, PoolConfig>,
    policy: &GateSettings,
    include_pool_names: bool,
) -> Vec<(String, Vec<String>)> {
    let recipient_names: HashSet<String> = policy.pace_exempt_agents.iter().cloned().collect();
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for (name, pool) in pools {
        let dispatchers: HashSet<String> = pool.dispatchers.iter().map(|d| casefold(d)).collect();
        let mut pool_labs: Vec<String> = Vec::new();
        for a in &pool.agents {
            let cf = casefold(a);
            if (!dispatchers.contains(&cf) || recipient_names.contains(&cf))
                && !pool_labs.contains(&cf)
            {
                pool_labs.push(cf);
            }
        }
        if include_pool_names {
            let ncf = casefold(name);
            if !pool_labs.contains(&ncf) {
                pool_labs.push(ncf);
            }
        }
        for label in pool_labs {
            if let Some((_, existing)) = out.iter_mut().find(|(k, _)| *k == label) {
                existing.push(name.clone());
            } else {
                out.push((label, vec![name.clone()]));
            }
        }
    }
    out
}

pub fn match_label<'a, I>(text: &str, labels: I, delims: &[String]) -> Option<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let t = casefold(
        text.chars()
            .take(HOOK_TEXT_MAX_CHARS)
            .collect::<String>()
            .trim(),
    );
    if t.is_empty() {
        return None;
    }
    let delims_cf: Vec<String> = delims.iter().map(|d| casefold(d)).collect();
    let mut best: Option<(usize, String)> = None;
    for raw_lab in labels {
        let trimmed = raw_lab.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lab = casefold(trimmed);
        let matched = t == lab
            || delims_cf.iter().any(|d| {
                t.strip_prefix(lab.as_str())
                    .is_some_and(|rest| rest.starts_with(d.as_str()))
            });
        if matched {
            let len = lab.chars().count();
            if best.as_ref().is_none_or(|(bl, _)| len > *bl) {
                best = Some((len, lab));
            }
        }
    }
    best.map(|(_, s)| s)
}

pub fn agent_pools(pools: &BTreeMap<String, PoolConfig>, agent: &str) -> Vec<String> {
    let name = casefold(agent.trim());
    pools
        .iter()
        .filter(|(n, p)| name == casefold(n) || p.agents.iter().any(|a| name == casefold(a)))
        .map(|(n, _)| n.clone())
        .collect()
}

/// The role a dispatch title names. A title can only ever lose authority: one
/// that names an orchestrator, even as a prefix such as "Neon - worker", is
/// refused as a dispatch target and gets no worker identity or exemption. The
/// orchestrator's own pacing exemption is decided by the daemon from the run's
/// verified execution role, never from a title, seat name or model.
pub fn execution_role(text: &str, policy: &GateSettings) -> ExecutionRole {
    let named = match_label(
        text,
        policy.orchestrators.iter().map(String::as_str),
        &policy.hook.title_delims,
    );
    if named.is_some() {
        ExecutionRole::Orchestrator
    } else {
        ExecutionRole::Worker
    }
}

pub fn is_orchestrator(text: &str, policy: &GateSettings) -> bool {
    execution_role(text, policy).is_orchestrator()
}

pub fn pace_exempt(agent: Option<&str>, policy: &GateSettings) -> bool {
    if !policy.pace_exemptions {
        return false;
    }
    let Some(a) = agent else {
        return false;
    };
    let cf = casefold(a.trim());
    policy.pace_exempt_agents.iter().any(|x| x == &cf)
}

pub fn is_step_down_model(
    row: &PoolDecision,
    driver: Option<&str>,
    model: Option<&str>,
    policy: &GateSettings,
) -> bool {
    if !policy.step_down || row.state != HOLD || !PACE_HOLDS.contains(&row.reason.as_str()) {
        return false;
    }
    let Some(drv) = driver else {
        return false;
    };
    let Some(mdl) = model else {
        return false;
    };
    let Some(provider) = policy.worker_drivers.get(drv) else {
        return false;
    };
    if row.step_down.as_deref() != Some(provider.as_str()) {
        return false;
    }
    let Some(tiers) = policy.worker_tiers.get(provider) else {
        return false;
    };
    tiers.len() >= 2 && tiers[1..].iter().any(|m| m == mdl)
}

pub fn apply_pace_exemption(
    row: &PoolDecision,
    agent: Option<&str>,
    policy: &GateSettings,
) -> PoolDecision {
    if pace_exempt(agent, policy)
        && row.pace_only
        && row.state == HOLD
        && PACE_HOLDS.contains(&row.reason.as_str())
    {
        let mut out = row.clone();
        out.state = OPEN.to_owned();
        out.reason = "pace_exempt".to_owned();
        out.latched = false;
        out.step_down = None;
        out.pace_only = false;
        return out;
    }
    row.clone()
}

fn parse_notify_bindings(config: &Map<String, Value>) -> Vec<(String, String)> {
    let Some(block) = config.get("collab_t3_notify").and_then(Value::as_object) else {
        return Vec::new();
    };
    const VALID_KEYS: [&str; 6] = [
        "mode",
        "bindings",
        "send_timeout_s",
        "event_window_s",
        "max_candidates_per_cycle",
        "max_claims",
    ];
    if block.keys().any(|k| !VALID_KEYS.contains(&k.as_str())) {
        return Vec::new();
    }
    if let Some(mode) = block.get("mode") {
        if !matches!(mode.as_str(), Some("off" | "shadow" | "on")) {
            return Vec::new();
        }
    }
    for (k, max_v) in [
        ("send_timeout_s", 15u64),
        ("event_window_s", 3600),
        ("max_candidates_per_cycle", 16),
        ("max_claims", 100_000),
    ] {
        if let Some(v) = block.get(k) {
            if !strict_u64(v).is_some_and(|n| n > 0 && n <= max_v) {
                return Vec::new();
            }
        }
    }
    let Some(rows) = block.get("bindings").and_then(Value::as_array) else {
        return Vec::new();
    };
    if rows.len() > 16 {
        return Vec::new();
    }
    let mut threads = HashSet::new();
    let mut out = Vec::new();
    for row_v in rows {
        let Some(row) = row_v.as_object() else {
            return Vec::new();
        };
        const ROW_KEYS: [&str; 5] = [
            "channel",
            "recipient",
            "thread_id",
            "approved",
            "thresholds",
        ];
        if row.keys().any(|k| !ROW_KEYS.contains(&k.as_str())) {
            return Vec::new();
        }
        let Some(approved) = row.get("approved").and_then(Value::as_bool) else {
            return Vec::new();
        };
        let Some(channel) = row.get("channel").and_then(Value::as_str) else {
            return Vec::new();
        };
        if channel.contains('\0') || !expand_user(channel).is_absolute() {
            return Vec::new();
        }
        let Some(recipient) = row.get("recipient").and_then(Value::as_str) else {
            return Vec::new();
        };
        let rc_lower = recipient.to_ascii_lowercase();
        let is_bare_q =
            rc_lower.starts_with('q') && rc_lower[1..].bytes().all(|b| b.is_ascii_digit());
        if is_bare_q || !notify_prefix_re().is_match(recipient) {
            return Vec::new();
        }
        let Some(thread) = row.get("thread_id").and_then(Value::as_str) else {
            return Vec::new();
        };
        if !notify_id_re().is_match(thread) || !threads.insert(thread.to_owned()) {
            return Vec::new();
        }
        if let Some(th) = row.get("thresholds") {
            let Some(th_obj) = th.as_object() else {
                return Vec::new();
            };
            for (k, v) in th_obj {
                if k != "weekly_pct" && k != "session_pct" {
                    return Vec::new();
                }
                let Some(n) = finite_number(v) else {
                    return Vec::new();
                };
                if n <= 0.0 || n > 100.0 {
                    return Vec::new();
                }
            }
        }
        if approved {
            out.push((casefold(recipient), thread.to_owned()));
        }
    }
    out
}

pub fn dispatch_roster(config: &Map<String, Value>, policy: &GateSettings) -> DispatchRoster {
    let mut roster = DispatchRoster::default();
    let block = config.get("dispatch_router").and_then(Value::as_object);
    if let Some(prov_obj) = block
        .and_then(|b| b.get("providers"))
        .and_then(Value::as_object)
    {
        for (k, v) in prov_obj {
            if let Some(m) = v.as_object() {
                roster.providers.insert(k.clone(), m.clone());
            }
        }
    }
    if let Some(tgt_obj) = block
        .and_then(|b| b.get("targets"))
        .and_then(Value::as_object)
    {
        for (k, v) in tgt_obj {
            if let Some(m) = v.as_object() {
                roster.targets.insert(casefold(k.trim()), m.clone());
            }
        }
    }
    for (recipient, thread_id) in parse_notify_bindings(config) {
        roster
            .by_name
            .entry(recipient.clone())
            .or_default()
            .insert(thread_id.clone());
        roster
            .by_thread
            .entry(thread_id)
            .or_default()
            .push(recipient);
    }
    for (name, row) in &roster.targets {
        if let Some(thread) = row.get("thread_id").and_then(Value::as_str) {
            if !thread.is_empty() {
                let mut set = BTreeSet::new();
                set.insert(thread.to_owned());
                roster.by_name.insert(name.clone(), set);
                roster
                    .by_thread
                    .entry(thread.to_owned())
                    .or_default()
                    .push(name.clone());
            }
        }
    }
    for (t, p) in &policy.hook.threads {
        roster.thread_pools.insert(t.clone(), p.clone());
    }
    roster
}

fn selection_scope(
    selection: Option<&Map<String, Value>>,
    providers: &HashMap<String, Map<String, Value>>,
    defaults: &BTreeSet<String>,
) -> (Option<String>, Option<String>, Vec<String>, Option<String>) {
    let mut keys: Vec<String> = Vec::new();
    if let Some(sel) = selection {
        for v in sel.values() {
            if let Some(s) = v.as_str() {
                keys.push(s.to_owned());
            }
        }
    }
    let mut driver = selection
        .and_then(|s| s.get("driverKind").or_else(|| s.get("provider")))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let model = selection
        .and_then(|s| s.get("model"))
        .and_then(Value::as_str)
        .map(str::to_owned);

    let mut instances: BTreeSet<String> = BTreeSet::new();
    if let Some(sel) = selection {
        for k in ["instanceId", "providerInstanceId"] {
            if let Some(s) = sel.get(k).and_then(Value::as_str) {
                if !s.is_empty() {
                    instances.insert(s.to_owned());
                }
            }
        }
    }
    if instances.is_empty() && (driver.is_some() || model.is_some()) {
        let mut all_inst: BTreeSet<String> = providers.keys().cloned().collect();
        all_inst.extend(defaults.iter().cloned());
        for instance in all_inst {
            let row = providers.get(&instance);
            if row.is_none() && !defaults.contains(&instance) {
                continue;
            }
            let kind = row
                .and_then(|r| r.get("driver"))
                .and_then(Value::as_str)
                .unwrap_or(instance.as_str());
            let models = row.and_then(|r| r.get("models")).and_then(Value::as_object);
            let driver_ok = driver.as_deref().is_none_or(|d| d == kind);
            let model_ok = model
                .as_deref()
                .is_none_or(|m| models.is_none_or(|ms| ms.contains_key(m)));
            if driver_ok && model_ok {
                instances.insert(instance);
            }
        }
    }

    let mut issue = if instances.len() > 1 {
        Some("ambiguous_provider".to_owned())
    } else {
        None
    };
    for instance in &instances {
        if let Some(row) = providers.get(instance) {
            let drv = row
                .get("driver")
                .and_then(Value::as_str)
                .unwrap_or(instance.as_str());
            keys.push(drv.to_owned());
        }
    }
    if instances.len() == 1 {
        let instance = instances.iter().next().unwrap();
        let row = providers.get(instance);
        let kind = row
            .and_then(|r| r.get("driver"))
            .and_then(Value::as_str)
            .unwrap_or(instance.as_str());
        if let Some(r) = row {
            if driver.as_deref().is_some_and(|d| d != kind) {
                issue = Some("provider_driver_mismatch".to_owned());
            } else if let Some(models) = r.get("models").and_then(Value::as_object) {
                if model.as_deref().is_some_and(|m| !models.contains_key(m)) {
                    issue = Some("provider_model_mismatch".to_owned());
                }
            }
        }
        if driver.is_none() {
            driver = Some(kind.to_owned());
        }
    }
    if let Some(ref d) = driver {
        keys.push(d.clone());
    }
    if let Some(ref m) = model {
        keys.push(m.clone());
    }
    for inst in instances {
        keys.push(inst);
    }
    (driver, model, keys, issue)
}

pub fn resolve_destination(
    pools: &BTreeMap<String, PoolConfig>,
    titles: &[String],
    thread_ids: &[String],
    selection: Option<&Map<String, Value>>,
    current_selection: bool,
    roster: &DispatchRoster,
    policy: &GateSettings,
) -> Destination {
    let delims = &policy.hook.title_delims;
    let clean_titles: Vec<String> = titles
        .iter()
        .map(|t| casefold(t.trim()))
        .filter(|t| !t.is_empty())
        .collect();
    let mut names: Vec<String> = Vec::new();
    let labels = pool_labels(pools, policy, true);
    let workers = pool_labels(pools, policy, false);
    let worker_keys: HashSet<String> = workers.iter().map(|(k, _)| k.clone()).collect();
    let pool_names: HashSet<String> = pools.keys().map(|n| casefold(n)).collect();
    let standing: HashSet<String> = policy.pace_exempt_agents.iter().cloned().collect();
    let dispatchers: Vec<String> = pools
        .values()
        .flat_map(|p| p.dispatchers.iter().map(|d| casefold(d)))
        .filter(|d| !standing.contains(d) && !worker_keys.contains(d))
        .collect();

    let explicit_ids: BTreeSet<String> = thread_ids.iter().cloned().collect();
    let mut ids: Vec<String> = explicit_ids.iter().cloned().collect();
    let mut ambiguous_thread = false;
    for title in &clean_titles {
        if let Some(alias) = match_label(title, roster.by_name.keys().map(String::as_str), delims) {
            if let Some(cands) = roster.by_name.get(&alias) {
                if explicit_ids.is_empty() || cands.is_disjoint(&explicit_ids) {
                    for c in cands {
                        if !ids.contains(c) {
                            ids.push(c.clone());
                        }
                    }
                    if !explicit_ids.is_empty() || cands.len() > 1 {
                        ambiguous_thread = true;
                    }
                }
            }
        }
    }

    let mut bound: Vec<String> = Vec::new();
    for thread in &ids {
        if let Some(list) = roster.by_thread.get(thread) {
            for name in list {
                if !bound.contains(name) {
                    bound.push(name.clone());
                }
            }
        }
    }
    for thread in &ids {
        if let Some(pool) = roster.thread_pools.get(thread) {
            names.push(pool.clone());
        }
    }
    let id_set: BTreeSet<String> = ids.iter().cloned().collect();
    let mut defaults: BTreeSet<String> = BTreeSet::new();
    for name in &bound {
        if let Some(row) = roster.targets.get(name) {
            if roster
                .by_name
                .get(name)
                .is_some_and(|s| !s.is_disjoint(&id_set))
            {
                if let Some(p) = row.get("pool").and_then(Value::as_str) {
                    if !p.is_empty() {
                        names.push(p.to_owned());
                    }
                }
                if let Some(prov) = row.get("provider").and_then(Value::as_str) {
                    if !prov.is_empty() {
                        defaults.insert(prov.to_owned());
                    }
                }
            }
        }
    }

    let mut identity: Vec<String> = Vec::new();
    let mut blocked = ambiguous_thread;
    let combined_titles = dedup_ordered(
        clean_titles
            .into_iter()
            .chain(bound.iter().cloned())
            .collect(),
    );
    let mut worker_and_bound: Vec<&str> = workers.iter().map(|(k, _)| k.as_str()).collect();
    for b in &bound {
        worker_and_bound.push(b.as_str());
    }
    for title in &combined_titles {
        let label = match_label(title, labels.iter().map(|(k, _)| k.as_str()), delims);
        names.extend(agent_pools(pools, title));
        if let Some(ref lab) = label {
            if let Some((_, ps)) = labels.iter().find(|(k, _)| k == lab) {
                names.extend(ps.iter().cloned());
            }
        }
        let worker = match_label(title, worker_and_bound.iter().copied(), delims);
        let dispatcher = match_label(title, dispatchers.iter().map(String::as_str), delims);
        if execution_role(title, policy).is_orchestrator()
            || dispatcher.as_ref().is_some_and(|d| {
                worker
                    .as_ref()
                    .is_none_or(|w| d.chars().count() >= w.chars().count())
            })
        {
            blocked = true;
        }
        if let Some(w) = worker {
            if label
                .as_ref()
                .is_none_or(|l| w.chars().count() >= l.chars().count())
            {
                identity.push(w);
            }
        }
    }

    let identified = !names.is_empty() || !bound.is_empty();
    let (driver, model, mut keys, mut issue) =
        selection_scope(selection, &roster.providers, &defaults);
    if current_selection && identified {
        keys = policy.hook.targets.iter().map(|(k, _)| k.clone()).collect();
        issue = None;
    }
    if !bound.is_empty() && names.is_empty() && issue.is_none() {
        issue = Some("gate_missing_pool".to_owned());
    }
    for k in &keys {
        if let Some(p) = policy.hook.target_pool(k) {
            names.push(p.to_owned());
        }
    }
    if !identified && names.is_empty() {
        issue = None;
    }
    let worker = if !blocked {
        identity
            .iter()
            .find(|n| !pool_names.contains(n.as_str()))
            .cloned()
    } else {
        None
    };
    // Only a worker identity can carry a standing pace exemption.
    let exempt = if !blocked {
        identity
            .iter()
            .find(|n| {
                execution_role(n, policy) == ExecutionRole::Worker
                    && pace_exempt(Some(n.as_str()), policy)
            })
            .cloned()
    } else {
        None
    };
    Destination {
        pools: dedup_ordered(names),
        identified,
        worker,
        exempt,
        driver,
        model,
        issue: if ambiguous_thread {
            Some("ambiguous_thread".to_owned())
        } else {
            issue
        },
    }
}

pub fn admit_dispatch(
    doc: &GateDoc,
    destination: &Destination,
    allow_step_down: bool,
    policy: &GateSettings,
) -> AdmissionVerdict {
    let matched = destination.pools.clone();
    let hold = |reason: String, pool: Option<String>, row: Option<PoolDecision>| AdmissionVerdict {
        allowed: false,
        state: HOLD.to_owned(),
        reason,
        pool,
        row,
        pools: matched.clone(),
        admissions: Vec::new(),
    };

    if doc.errors.iter().any(|e| e.starts_with(UNREADABLE)) {
        return hold(UNREADABLE.to_owned(), None, None);
    }

    let mut admissions: Vec<(String, String)> = Vec::new();
    let mut denied: Vec<(String, PoolDecision)> = Vec::new();
    for name in &matched {
        let Some(row) = doc.pools.get(name) else {
            return hold("unknown_pool".to_owned(), Some(name.clone()), None);
        };
        let p = apply_pace_exemption(row, destination.exempt.as_deref(), policy);
        if p.state == OPEN {
            if p.reason == "pace_exempt" {
                admissions.push((name.clone(), "pace_exempt".to_owned()));
            }
        } else if allow_step_down
            && destination.worker.is_some()
            && destination.issue.is_none()
            && is_step_down_model(
                &p,
                destination.driver.as_deref(),
                destination.model.as_deref(),
                policy,
            )
        {
            admissions.push((name.clone(), STEP_DOWN.to_owned()));
        } else {
            denied.push((name.clone(), p));
        }
    }

    if let Some((name, row)) = denied
        .iter()
        .find(|(_, r)| !PACE_HOLDS.contains(&r.reason.as_str()))
    {
        return hold(row.reason.clone(), Some(name.clone()), Some(row.clone()));
    }
    if let Some(ref iss) = destination.issue {
        if doc.enabled {
            return hold(iss.clone(), None, None);
        }
    }
    if destination.identified && matched.is_empty() && doc.enabled {
        return hold("gate_missing_pool".to_owned(), None, None);
    }
    if !denied.is_empty() {
        let (name, row) = denied
            .iter()
            .find(|(_, r)| r.step_down.is_none())
            .unwrap_or(&denied[0]);
        return hold(row.reason.clone(), Some(name.clone()), Some(row.clone()));
    }

    if let Some((stepped_pool, _)) = admissions.iter().find(|(_, why)| why == STEP_DOWN) {
        let reason = doc
            .pools
            .get(stepped_pool)
            .map(|r| r.reason.clone())
            .unwrap_or_else(|| "over_pace".to_owned());
        return AdmissionVerdict {
            allowed: true,
            state: STEP_DOWN_STATE.to_owned(),
            reason,
            pool: None,
            row: None,
            pools: matched,
            admissions,
        };
    }

    let reason = if admissions.iter().any(|(_, why)| why == "pace_exempt") {
        "pace_exempt".to_owned()
    } else if let Some(first) = matched.first() {
        doc.pools
            .get(first)
            .map(|r| r.reason.clone())
            .unwrap_or_else(|| OPEN.to_owned())
    } else if doc.enabled {
        "no_pools".to_owned()
    } else {
        "gate_disabled".to_owned()
    };

    AdmissionVerdict {
        allowed: true,
        state: OPEN.to_owned(),
        reason,
        pool: None,
        row: None,
        pools: matched,
        admissions,
    }
}
