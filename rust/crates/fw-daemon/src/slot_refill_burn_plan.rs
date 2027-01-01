//! Adapt canonical dispatch readings to the deterministic refill controller.
use super::*;
use crate::dispatch_eval::{self as eval, MeterReading, ProviderKind, QuotaWindow};
use crate::runner::SessionService;
use crate::slot_refill_concurrency::burn_deadline;
use chrono::{DateTime, Utc};
use routing::PollClock;
use fw_core::pacing::burn_plan::{
    BurnPlan, Demand, History, Host, MAX_HEAVY, RAM_START_PCT, RAM_STOP_PCT, Reading, ShortWindow, cpu_ceiling_pct,
    State, Task, Window, same_reset,
};

#[path = "slot_refill_attribution.rs"]
mod attribution;
use attribution::AccountHistory;

type Plans = BTreeMap<String, BurnPlan>;
const CLOUD: [ProviderKind; 3] = [
    ProviderKind::Codex,
    ProviderKind::Claude,
    ProviderKind::Antigravity,
];

fn date(seconds: f64) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis((seconds * 1000.0).round() as i64)
}

pub(super) fn reading(
    status: &Value,
    providers: &Value,
    modes: &Value,
    t: &ToggleState,
    kind: ProviderKind,
    now: DateTime<Utc>,
) -> Option<Reading> {
    let key = kind.as_str();
    if crate::demo::is_demo_snapshot(status)
        || eval::provider_is_disabled(providers, kind)
        || pacing_gate_with_toggles(status, modes, Some(t), key) != ProviderGateDecision::Allow
        || crate::web_host_routes::endpoint_is_held(status, providers, Some(t), key)
    {
        return None;
    }
    let meter = eval::cloud_meter(status, kind)?;
    let MeterReading::Known {
        session,
        weekly: Some(weekly),
        limit_reached: false,
    } = eval::burn_goals::read_burn_meter(status, kind, now)
    else {
        return None;
    };
    let now_s = now.timestamp_millis() as f64 / 1000.0;
    let observed_s = eval::meter_observation_s(status, kind, now_s)?;
    let observed_at = date(observed_s)?;
    let aliases = crate::web_host_routes::provider_name_aliases(key);
    let settings = aliases
        .iter()
        .filter_map(|&name| t.provider_pacing.get(name));
    let deadline = burn_deadline(status, providers, Some(t), key, now);
    let cap = settings
        .clone()
        .filter_map(|p| p.hard_cap_pct)
        .reduce(f64::min)
        .unwrap_or(eval::WORKER_CAP_PCT)
        .min(
            eval::burn_goals::active_goal_target_cap(t, status, providers, key, now)
                .unwrap_or(eval::WORKER_CAP_PCT),
        );
    let reserve = settings
        .filter_map(|p| p.reserve_5h_pct)
        .fold(0.0, f64::max);
    let authorized_cap = pacing::WORKER_HARD_CAP_PCT;
    let (short_cap, weekly_cap) = eval::provider_caps(providers, kind);
    let window = |q: QuotaWindow, configured: Option<f64>, reserved: &str| {
        Some(Window {
            used_pct: q.pct,
            reset_at: date(now_s + q.reset_in_s?)?,
            reserved_pct: match meter.get(reserved) {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.as_f64()?),
            },
            configured_cap: configured.unwrap_or(100.0).min(cap),
        })
    };
    let weekly = window(weekly, weekly_cap, "reserved_weekly_pct")?;
    let five_hour = match session {
        None if meter["five_hour_applicable"] == false => ShortWindow::WeeklyOnly,
        Some(q) if meter["five_hour_applicable"] != false => ShortWindow::Active {
            window: window(q, short_cap, "outstanding_5h_reservations")?,
            reserve_pct: reserve,
            k: match meter.get("five_hour_per_weekly_pct") {
                Some(v) => Some(v.as_f64()?),
                None => None,
            },
        },
        _ => return None,
    };
    // Dispatch accepts legacy flattened readings. Burn requires one unambiguous
    // identity, duration, usage and reset across every populated alias.
    for &name in aliases {
        let m = &status["meters"][name];
        if m.is_null() {
            continue;
        }
        if m != meter
            && ["as_of", "account", "account_id", "plan_type", "limit_id"]
                .iter()
                .any(|&field| m[field] != meter[field])
        {
            return None;
        }
        for field in ["weekly", "seven_day", "primary", "secondary", "five_hour"] {
            let w = &m[field];
            if w.is_null() {
                continue;
            }
            let short = match field {
                "five_hour" => true,
                "primary" | "secondary" => w["window_min"].as_u64()? == 300,
                _ => false,
            };
            let expected = if short {
                let ShortWindow::Active { window, .. } = five_hour else {
                    return None;
                };
                window
            } else {
                weekly
            };
            let reset_s = eval::window_reset_s(w)?;
            let span = if short { crate::pace::WINDOW_S } else { crate::pace::WEEK_S };
            if !fw_core::pacing::observation_in_window(observed_s, now_s, reset_s, span)
                || w.get("window_min")
                    .is_some_and(|v| v.as_u64() != Some(if short { 300 } else { 10_080 }))
                || w["pct"].as_f64()? != expected.used_pct
                || !same_reset(date(reset_s)?, expected.reset_at)
                || w["stale"] == true
                || w["reset_passed"] == true
                || ["account", "account_id", "provider"]
                    .iter()
                    .any(|&f| !w[f].is_null() && w[f] != m[f])
            {
                return None;
            }
        }
    }
    Some(Reading {
        weekly,
        five_hour,
        authorized_cap,
        observed_at,
        burn_deadline_at: deadline,
    })
}

#[derive(Default)]
pub(super) struct Controller {
    history: BTreeMap<String, AccountHistory>,
    ceilings: BTreeMap<String, crate::slot_refill_concurrency::AdaptiveCeiling>,
    spent: BTreeMap<String, DateTime<Utc>>,
}

#[derive(Default)]
struct Work {
    active: usize,
    intervals: Vec<(DateTime<Utc>, Option<DateTime<Utc>>)>,
    unknown: bool,
}

impl Work {
    fn hours(&self, since: Option<DateTime<Utc>>, end: DateTime<Utc>) -> Option<f64> {
        let since = since?;
        if self.unknown || end <= since {
            return None;
        }
        let ms = self.intervals.iter().map(|&(start, stop)| {
            (end.min(stop.unwrap_or(end)) - since.max(start))
                .num_milliseconds()
                .max(0) as f64
        });
        Some(ms.sum::<f64>() / 3_600_000.0)
    }
}

fn scan_workers(
    svc: &SessionService,
    within_budget: impl FnMut() -> bool,
    accept: impl FnMut(crate::threads::DelegateRun) -> bool,
) -> Option<bool> {
    svc.read_store().ok()?.all_delegates(within_budget, accept).ok()
}

fn workers(dir: &Path, svc: &SessionService) -> Option<(BTreeMap<String, Work>, Vec<String>)> {
    // Only the owning ledger can identify a managed build. A matching id
    // prefix or a read-only checkout alone is never authority to cancel.
    let mut managed = std::collections::BTreeSet::new();
    if let Some(db) = open_backlog(dir)? {
        let mut query = db
            .prepare(
                "SELECT run_id,title FROM refill_claims JOIN backlog_items
            ON item_id=id WHERE status='in_progress' AND owner_pid=?",
            )
            .ok()?;
        let rows = query
            .query_map([std::process::id()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .ok()?;
        for row in rows {
            let (id, title) = row.ok()?;
            if light_task(&title).is_none() {
                managed.insert(id);
            }
        }
    }
    let mut work = BTreeMap::<String, Work>::new();
    let mut builds = vec![];
    let complete = scan_workers(
        svc,
        || true,
        |run| {
            let key = super::routing::canonical_burn_provider(&run.provider);
            let load = work.entry(key.to_owned()).or_default();
            let terminal = run.state.is_terminal();
            if !terminal {
                load.active += 1;
                if managed.contains(&run.id) && run.worktree.is_some() {
                    builds.push(run.id.clone());
                }
            }
            let parse = |stamp: &str| {
                DateTime::parse_from_rfc3339(stamp)
                    .ok()
                    .map(|t| t.with_timezone(&Utc))
            };
            if let Some(start) = run.started_at.as_deref().and_then(parse) {
                let stop = if terminal {
                    parse(&run.updated_at)
                } else {
                    None
                };
                if !terminal || stop.is_some() {
                    load.intervals.push((start, stop));
                }
            } else if !terminal {
                load.unknown = true;
            }
            true
        },
    )?;
    complete.then_some((work, builds))
}

pub(super) fn stop_overloaded(dir: &Path, sessions: Option<&SessionService>, ram: Option<f64>) {
    if ram.is_some_and(|v| v > RAM_STOP_PCT)
        && let Some(svc) = sessions
        && let Some((_, builds)) = workers(dir, svc)
    {
        for id in builds {
            // The next tick finds a run that is still active and tries again.
            if let Err(error) = svc.cancel_delegate(&id, Some("host RAM stop".into()), Utc::now())
                && !svc.get_delegate(&id).is_ok_and(|run| run.state.is_terminal())
            {
                eprintln!("host RAM stop did not cancel {id}: {error}");
            }
        }
    }
}

pub(super) fn enabled(t: &ToggleState, key: &str) -> bool {
    crate::web_host_routes::provider_name_aliases(key)
        .iter().any(|name| t.is_model_burn_enabled(name, ""))
}

fn provider_wide_burn_active(
    status: &Value,
    modes: &Value,
    providers: &Value,
    t: &ToggleState,
    kind: ProviderKind,
    now: DateTime<Utc>,
) -> bool {
    let key = kind.as_str();
    crate::slot_refill_concurrency::provider_pacing_burn_deadline(status, Some(t), key, now)
        .is_some_and(|at| at > now)
        || eval::burn_goals::has_active_provider_burn_goal(&t.burn_goals, status, providers, key, now)
        || eval::usage::catch_up_burn_active(status, modes, providers, Some(t), key, now)
        || (enabled(t, key)
            && eval::pre_reset_burn_active_with_toggles(
                status,
                Some(t),
                kind,
                &eval::read_cloud_meter(status, kind, now),
                now,
            ) == Some(true))
}

fn burn_active(
    status: &Value,
    modes: &Value,
    providers: &Value,
    t: &ToggleState,
    kind: ProviderKind,
    now: DateTime<Utc>,
) -> bool {
    let key = kind.as_str();
    burn_deadline(status, providers, Some(t), key, now).is_some_and(|at| at > now)
        || eval::burn_goals::has_active_burn_goal(&t.burn_goals, status, providers, key, None, now)
        || eval::usage::catch_up_burn_active(status, modes, providers, Some(t), key, now)
        || (enabled(t, key) && eval::pre_reset_burn_active_with_toggles(
            status, Some(t), kind, &eval::read_cloud_meter(status, kind, now), now,
        ) == Some(true))
}

pub(super) fn auto(
    status: &Value,
    modes: &Value,
    providers: &Value,
    t: &ToggleState,
    key: &str,
    now: DateTime<Utc>,
) -> bool {
    let aliases = crate::web_host_routes::provider_name_aliases(key);
    enabled(t, key)
        || burn_deadline(status, providers, Some(t), key, now).is_some()
        || eval::burn_goals::has_active_burn_goal(
            &t.burn_goals,
            status,
            providers,
            key,
            None,
            now,
        )
        || aliases.iter().all(|&n| {
            matches!(
                modes["provider_pacing_modes"][n].as_str(),
                None | Some("auto" | "catch_up")
            )
        })
}

#[derive(Default)]
pub(super) struct Batch {
    pub plans: Plans,
    // A refused peer cannot spend the provider's sole admission or hide later local tasks.
    pub local_alternatives: Plans,
    pub controlled: std::collections::BTreeSet<String>,
    pub heavy: usize,
    remaining: BTreeMap<String, usize>,
    // Keep the tick's actual admission for telemetry, independently of
    // the mutable budget used to authorize the next claim.
    admitted: Plans,
}

pub(super) fn filter_models(
    t: &ToggleState, status: &Value, config: &Value, providers: &Value,
) -> impl Fn(&str, &str) -> bool + use<> {
    let modes = pacing_modes(status, config, t);
    let now = Utc::now();
    let overrides = eval::model_burn_modes(t);
    // None = provider-wide burn active (all burn-allowed models permitted);
    // Some(models) = burn triggered solely by model-specific burn goal(s).
    let controlled: BTreeMap<&'static str, Option<Vec<String>>> = CLOUD
        .into_iter()
        .filter(|&kind| burn_active(status, &modes, providers, t, kind, now))
        .map(|kind| {
            let key = kind.as_str();
            let restriction = if provider_wide_burn_active(status, &modes, providers, t, kind, now) {
                None
            } else {
                Some(eval::burn_goals::active_goal_models(
                    &t.burn_goals,
                    status,
                    providers,
                    key,
                    now,
                ))
            };
            (key, restriction)
        })
        .collect();
    move |key, model| {
        let Some(goal_models) = controlled.get(key) else {
            return true;
        };
        if !eval::burn_model_allowed(model)
            || eval::model_burn_override(&overrides, model) == Some(false)
        {
            return false;
        }
        match goal_models {
            None => true,
            Some(models) => models
                .iter()
                .any(|goal_model| eval::burn_goals::model_matches(goal_model, model)),
        }
    }
}

impl Batch {
    pub fn checked_status<'a>(
        &self, key: &str, old: &'a Value, latest: Option<&'a Value>,
    ) -> Result<&'a Value, &'static str> {
        let latest = latest.unwrap_or(old);
        if self.controlled.contains(key) && !self.plans.get(key).is_some_and(|p| p.fresh(Utc::now())) {
            return Err("provider_held");
        }
        if self.controlled.contains(key) && crate::web_host_routes::provider_name_aliases(key)
            .iter().any(|&name| old["meters"][name] != latest["meters"][name])
        {
            return Err("provider_held");
        }
        Ok(latest)
    }

    pub fn permits(&self, c: &RefillCandidate) -> bool {
        if self.remaining.get(routing::canonical_burn_provider(&c.provider)) == Some(&0) {
            return false;
        }
        if c.is_heavy_local && self.heavy >= MAX_HEAVY {
            return false;
        }
        if !self.controlled.contains(&c.provider) {
            return true;
        }
        self.plans.get(&c.provider).is_some_and(|p| {
            matches!(p.state, State::Calibrating | State::Burn)
                && p.new_admissions > 0
                && if c.is_heavy_local {
                    p.heavy_build_slots > 0
                } else {
                    p.hosts.iter().any(|h| {
                        h.light_swarm_slots > 0 && (h.host_id == LOCAL_POOL || c.remote_eligible)
                    })
                }
        })
    }

    /// Keep unselected alternatives available if a higher-priority claim fails.
    pub fn available(&self, candidates: &[RefillCandidate]) -> usize {
        let mut seen = std::collections::BTreeSet::new();
        let mut builds = self.heavy;
        let mut remaining = self.remaining.clone();
        candidates
            .iter()
            .filter(|c| {
                if c.is_heavy_local && builds >= MAX_HEAVY {
                    return false;
                }
                if self.controlled.contains(&c.provider) && !seen.insert(&c.provider) {
                    return false;
                }
                if let Some(left) = remaining.get_mut(routing::canonical_burn_provider(&c.provider)) {
                    if *left == 0 {
                        return false;
                    }
                    *left -= 1;
                }
                if c.is_heavy_local {
                    builds += 1;
                }
                true
            })
            .count()
    }

    pub fn effort(
        &self,
        key: &str,
        routed: Option<eval::EffortLevel>,
    ) -> Option<eval::EffortLevel> {
        if self.controlled.contains(key)
            && self
                .plans
                .get(key)
                .is_some_and(|p| p.state == State::Calibrating)
        {
            routed.map(|_| eval::EffortLevel::Low)
        } else {
            routed
        }
    }

    pub fn published_plans(mut self) -> Plans {
        for plan in self.plans.values_mut() {
            if plan.new_admissions > 0 {
                *plan = BurnPlan::hold("not_launched");
            }
        }
        self.plans.append(&mut self.admitted);
        self.plans
    }

    pub fn consume(&mut self, c: &RefillCandidate, controller: &mut Controller) {
        if let Some(left) = self.remaining.get_mut(routing::canonical_burn_provider(&c.provider)) {
            *left = left.saturating_sub(1);
        }
        if c.is_heavy_local {
            self.heavy += 1;
        }
        if self.controlled.contains(&c.provider)
            && let Some(plan) = self.plans.remove(&c.provider)
            && let Some(at) = plan.observed_at
        {
            controller.spent.insert(c.provider.clone(), at);
            self.admitted.insert(c.provider.clone(), plan);
        }
    }
}

/// The settings, readings and candidates that one refill tick plans with.
pub(super) struct PlanContext<'a> {
    pub dir: &'a Path,
    pub controller: &'a mut Controller,
    pub t: &'a ToggleState,
    pub config: &'a Value,
    pub policy: &'a SlotRefillPolicy,
    pub status: &'a Value,
    pub providers: &'a Value,
    pub snapshot: &'a SlotSnapshot,
    pub candidates: &'a [RefillCandidate],
    pub sessions: Option<&'a SessionService>,
    pub active: Option<usize>,
    pub additional_hosts: &'a BTreeMap<String, Vec<Host>>,
    pub pending: &'a peer::Pending,
    pub clock: PollClock,
}

pub(super) fn prepare(context: PlanContext<'_>) -> Batch {
    let PlanContext { dir, controller, t, config, policy, status, providers, snapshot, candidates, sessions, active, additional_hosts, pending, clock } = context;
    let now = Utc::now();
    let modes = pacing_modes(status, config, t);
    let mut occupancy = sessions.and_then(|svc| workers(dir, svc));
    if let Some((all, _)) = &mut occupancy {
        for provider in pending.active() {
            all.entry(provider).or_default().active += 1;
        }
    }
    let mut batch = Batch::default();
    let reserved = match (&occupancy, sessions) {
        (Some((_, builds)), Some(svc)) => svc
            .active_write_count()
            .unwrap_or(MAX_HEAVY)
            .max(builds.len()),
        (None, Some(_)) => MAX_HEAVY,
        _ => 0,
    };
    // Launch reservations can exist before the first compiler process.
    // Without a reliable PID association, never assume two jobs are the same.
    batch.heavy = snapshot.active_heavy_local.saturating_add(reserved);
    let ram = snapshot.current_ram_pct;
    let cpu = snapshot.current_cpu_pct;
    let capacity = crate::engine_limits_gate::refill_capacity(t, policy, true, ram, cpu);
    let local = Host {
        id: LOCAL_POOL.into(),
        ram_pct: ram,
        cpu_pct: cpu,
        cpu_limit_pct: policy.effective_max_cpu_pct().min(cpu_ceiling_pct(crate::host::name())),
        streams: capacity.saturating_sub(active.unwrap_or(capacity)),
        active_heavy: batch.heavy,
        max_heavy: policy
            .effective_max_heavy_local(ram, cpu)
            .effective_slots
            .min(policy.max_heavy_local),
    };
    let now_s = now.timestamp_millis() as f64 / 1000.0;
    for kind in CLOUD {
        let key = kind.as_str();
        let controlled = burn_active(status, &modes, providers, t, kind, now);
        if controlled {
            batch.controlled.insert(key.into());
        } else if pending.dirty(key)
            && eval::meter_is_fresh_ok(status, kind, now)
            && let Some(at) = eval::meter_observation_s(status, kind, now_s).and_then(date)
        {
            pending.acknowledge_baseline(key, at);
            if !pending.dirty(key) && let Some(account) = controller.history.get_mut(key) {
                account.note_peer_settlement(at);
            }
        }
        let provider_active = occupancy.as_ref().map(|(all, _)| all.get(key).map_or(0, |w| w.active));
        let used = (!pending.dirty(key)).then_some(provider_active).flatten();
        let ceiling = controller.ceilings.entry(key.into()).or_default().observe(status, kind, used, now);
        if let Some(limit) = ceiling {
            let left = used.map_or_else(
                || limit.min(1).saturating_sub(provider_active.or(active).unwrap_or(1)),
                |n| limit.saturating_sub(n),
            );
            batch.remaining.insert(key.into(), left);
        }
        let mut evaluate = || -> Option<BurnPlan> {
            if !controlled {
                return Some(BurnPlan::hold("burn_inactive"));
            }
            let r = reading(status, providers, &modes, t, kind, now)?;
            let meter = eval::cloud_meter(status, kind)?;
            let identity = crate::slot_refill_concurrency::account_identity(meter);
            let account = controller.history.entry(key.into()).or_default();
            account.select(identity);
            let (all, _) = occupancy.as_ref()?;
            let idle = Work::default();
            let work = all.get(key).unwrap_or(&idle);
            let matched = all.values().map(|v| v.active).sum::<usize>() == active?;
            let shared = pending.dirty(key);
            let previous = account.history.observed_at();
            let worker_hours = if matched && !shared { work.hours(previous, r.observed_at) } else { None };
            let tasks: Vec<_> = candidates
                .iter()
                .filter(|c| c.provider == key)
                .map(|c| {
                    if c.is_heavy_local {
                        Task::Heavy
                    } else if c.remote_eligible {
                        Task::PortableLight
                    } else {
                        Task::LocalLight
                    }
                })
                .collect();
            let mut streams = capacity.saturating_sub(active?.saturating_sub(work.active));
            for p in crate::web_host_routes::provider_name_aliases(key)
                .iter()
                .filter_map(|&k| t.provider_pacing.get(k))
            {
                if let Some(n) = p.max_streams {
                    streams = streams.min(n as usize);
                }
                if let Some(n) = p.max_concurrent_runtimes {
                    streams = streams.min(n as usize);
                }
            }
            let mut hosts = additional_hosts.get(key).cloned().unwrap_or_default();
            hosts.push(local.clone());
            let inputs = Demand {
                active: work.active,
                tasks: &tasks,
                stream_capacity: streams.min(ceiling.unwrap_or(usize::MAX)),
                hosts: &hosts,
                worker_hours,
            };
            if hosts.len() > 1
                && let Some(index) = tasks.iter().position(|t| *t == Task::PortableLight)
                && index + 1 < tasks.len()
            {
                // Use the same sample without teaching the controller a second time.
                let local_plan = account.clone().plan(now, r, Demand {
                    hosts: std::slice::from_ref(&local),
                    tasks: &tasks[index + 1..],
                    ..inputs
                }, clock, shared);
                batch.local_alternatives.insert(key.into(), local_plan);
            }
            let mut p = account.plan(now, r, inputs, clock, shared);
            if shared && previous < p.observed_at && account.has_baseline() {
                pending.acknowledge_baseline(key, r.observed_at);
            }
            if controller.spent.get(key) == Some(&r.observed_at) && p.new_admissions > 0 {
                p = BurnPlan::hold("awaiting_fresh_usage");
            }
            Some(p)
        };
        let p = evaluate().unwrap_or_else(|| BurnPlan::hold("meter_or_admission_unavailable"));
        batch.plans.insert(key.into(), p);
    }
    batch
}

pub(crate) fn published(
    dir: &Path,
    status: &Value,
    providers: &Value,
    t: &ToggleState,
    now: DateTime<Utc>,
) -> Value {
    let summary = super::summary(dir);
    let config = read_config(dir).unwrap_or_default();
    let modes = pacing_modes(status, &config, t);
    let mut result = json!({});
    let stopped = crate::estop::active(dir);
    for kind in CLOUD {
        let key = kind.as_str();
        if stopped || !burn_active(status, &modes, providers, t, kind, now) {
            result[key] = json!(BurnPlan::hold(if stopped { crate::estop::BLOCKED } else { "burn_inactive" }));
            continue;
        }
        // Even with refill disabled, show the live budgets. A read-only
        // request never advances learning or grants an admission.
        let Some(r) = reading(status, providers, &modes, t, kind, now) else {
            result[key] = json!(BurnPlan::hold("meter_or_admission_unavailable"));
            continue;
        };
        let budget = History::default().plan(
            now,
            r,
            Demand {
                active: 0,
                tasks: &[],
                stream_capacity: 0,
                hosts: &[],
                worker_hours: None,
            },
        );
        let saved = serde_json::from_value::<BurnPlan>(summary["burn_plan"][key].clone()).ok();
        let plan = match saved {
            Some(p) if p.state == State::Hold => p,
            Some(p)
                if p.fresh(now)
                    && p.observed_at == budget.observed_at
                    && p.meter_reset_at == budget.meter_reset_at
                    && p.effective_reset_at == budget.effective_reset_at
                    && p.effective_cap == budget.effective_cap
                    && p.weekly_used_pct == budget.weekly_used_pct
                    && p.reserved_weekly_pct == budget.reserved_weekly_pct
                    && p.five_hour_used_pct == budget.five_hour_used_pct
                    && p.five_hour_budget_pct == budget.five_hour_budget_pct
                    && p.five_hour_reset_at == budget.five_hour_reset_at =>
            {
                p
            }
            Some(_) => BurnPlan::hold("awaiting_current_plan"),
            None => budget,
        };
        result[key] = json!(plan);
    }
    result
}

/// A title can only remove permissions. No keyword grants write access or lets
/// a read-only request run a build. Only the explicit portable form may leave.
pub(crate) fn portable(title: &str) -> bool {
    title
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("[portable read-only] ")
}

/// The prefix alone decides write access, whatever the task's first word is.
pub(crate) fn read_only(title: &str) -> bool {
    let title = title.trim_start().to_ascii_lowercase();
    title.starts_with("[read-only]") || title.starts_with("[portable read-only]")
}

pub(crate) fn light_task(title: &str) -> Option<&'static str> {
    let title = title.trim_start().to_ascii_lowercase();
    let task = title
        .strip_prefix("[portable read-only] ")
        .or_else(|| title.strip_prefix("[read-only] "))?;
    match task.split_whitespace().next()?.trim_end_matches(':') {
        "review" | "audit" => Some("review"),
        "research" => Some("research"),
        _ => None,
    }
}

impl Batch {
    pub fn recheck(
        &self,
        c: &RefillCandidate,
        old: &ToggleState,
        locked: Option<&ToggleState>,
        ram: Option<f64>,
        cpu: Option<f64>,
        jobs: impl FnOnce() -> Option<usize>,
    ) -> Result<(), &'static str> {
        if locked.is_some_and(|s| {
            s.provider_pacing != old.provider_pacing
                || s.providers != old.providers
                || s.burn_mode_models != old.burn_mode_models
                || s.burn_goals != old.burn_goals
        }) {
            return Err("provider_held");
        }
        if self.controlled.contains(&c.provider)
            && !self
                .plans
                .get(&c.provider)
                .is_some_and(|p| p.fresh(Utc::now()))
        {
            return Err("provider_held");
        }
        let guarded = c.is_heavy_local || self.controlled.contains(&c.provider);
        if ram.is_none_or(|v| guarded && !(0.0..=RAM_START_PCT).contains(&v)) {
            return Err("ram_guard");
        }
        if cpu.map_or(guarded, |v| {
            !(0.0..=cpu_ceiling_pct(crate::host::name())).contains(&v)
        }) {
            return Err("cpu_guard");
        }
        if c.is_heavy_local && (self.heavy >= MAX_HEAVY || jobs().is_none_or(|n| n >= MAX_HEAVY)) {
            return Err("stream_limit");
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "slot_refill_burn_controller_tests.rs"]
mod tests;
