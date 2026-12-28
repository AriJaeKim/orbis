//! Audited schedules have a closed routing domain. No generic executor receives a packet.
use super::*;
use crate::schedules::{DueScheduleRun, ExecutionMode, ScheduleCategory};
use crate::storage;
use serde::Deserialize;
use std::time::Instant;

mod bridge;
mod packet;
#[cfg(test)]
mod tests;

const LOCAL_MODEL: &str = "qwen4-35b-a3b-colibri";
const LIMIT: Duration = Duration::from_secs(240);
const NO_INPUT: &str = "bounded_skip:no_input";
const BUSY: &str = "bounded_skip:busy";
const HELD: &str = "bounded_skip:held";
const INVALID: &str = "bounded_invalid_packet";
type Checked<T> = Result<T, &'static str>;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Task {
    Canary,
    Rag,
    Quest,
    Coach,
    Sweep,
}

#[derive(Deserialize)]
struct Definition {
    task: Task,
    name: String,
    prompt: String,
}

fn definitions() -> &'static [Definition] {
    static TASKS: std::sync::OnceLock<Vec<Definition>> = std::sync::OnceLock::new();
    TASKS.get_or_init(|| serde_json::from_str(include_str!("tasks.json")).expect("compiled tasks"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Endpoint {
    Local,
    T4,
}

impl Task {
    fn endpoint(self) -> Endpoint {
        match self {
            Self::Coach | Self::Sweep => Endpoint::Local,
            Self::Canary | Self::Rag | Self::Quest => Endpoint::T4,
        }
    }
}

impl Endpoint {
    fn pin(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Local => ("qwen4", LOCAL_MODEL, DEFAULT_QWEN4_ABLITERATED_BASE_URL),
            Self::T4 => (
                "colab",
                DEFAULT_QWEN4_COLAB_T4_MODEL,
                DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL,
            ),
        }
    }
}

/// Fixed-prompt local jobs are matched by their exact prompt, so it must not change.
pub(crate) fn claims(run: &DueScheduleRun) -> bool {
    resolve(run).is_some()
}

pub(crate) fn is_skip(run: &DueScheduleRun, detail: &str) -> bool {
    matches!(detail, HELD | BUSY | NO_INPUT) && matches!(resolve(run), Some(Ok(_)))
}

fn resolve(run: &DueScheduleRun) -> Option<Checked<Task>> {
    let def = definitions()
        .iter()
        .find(|d| d.name.eq_ignore_ascii_case(run.name.trim()) || d.prompt == run.prompt.trim());
    let Some(def) = def else {
        // Never let a detached Colibri pin or a custom bounded-loop pin reach Auto.
        return run
            .model
            .as_deref()
            .is_some_and(|m| {
                m.trim().eq_ignore_ascii_case(LOCAL_MODEL)
                    || (run.category == ScheduleCategory::CustomLoopAutopilot
                        && m.trim().eq_ignore_ascii_case(DEFAULT_QWEN4_COLAB_T4_MODEL))
            })
            .then_some(Err("bounded_unclassified"));
    };
    let (provider, model, _) = def.task.endpoint().pin();
    Some(
        if run.name == def.name
            && run.prompt == def.prompt
            && run.category == ScheduleCategory::CustomLoopAutopilot
            && run.provider.as_deref() == Some(provider)
            && run.model.as_deref() == Some(model)
            && run.execution_mode == ExecutionMode::Direct
            && run.routing.is_default()
            && run.compute.is_none()
            && run.core_id.is_none()
            && run.reasoning_effort.is_none()
            // The store materializes this default even for direct runs. It is never dispatched.
            && run.target_thread_id.as_deref().is_none_or(|id| id == crate::threads::MAIN_CONSOLE_THREAD_ID)
            && !run.legacy_target
        {
            Ok(def.task)
        } else {
            Err("bounded_pin_mismatch")
        },
    )
}

pub(crate) fn dispatch(
    dispatcher: &PromptExecutorScheduleDispatcher,
    run: &DueScheduleRun,
) -> Option<Result<String, String>> {
    let task = resolve(run)?;
    Some(
        task.and_then(|task| execute(dispatcher, run, task))
            .or_else(|code| {
                if code.starts_with("bounded_skip:") {
                    Ok(code.to_owned())
                } else {
                    Err(code.to_owned())
                }
            }),
    )
}

fn check_host(
    dispatcher: &PromptExecutorScheduleDispatcher,
    endpoint: Endpoint,
) -> Checked<ToggleState> {
    let store = dispatcher.toggles.as_ref().ok_or(HELD)?;
    let state = store.load().map_err(|_| HELD)?;
    let (provider, _, _) = endpoint.pin();
    let (status, providers) = dispatcher
        .cloud_snapshot
        .as_ref()
        .and_then(|f| f())
        .ok_or(HELD)?;
    let status = admission::overlay_pacing_status(&status, Some(&state), false).unwrap_or(status);
    let age = std::fs::metadata(store.state_dir().join("status.json"))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .ok_or(HELD)?;
    let memory =
        admission::safe_memory(&status, &providers, (dispatcher.memory_fn)()).map_err(|_| HELD)?;
    if age > Duration::from_secs(300)
        || endpoint_is_held(&status, &providers, Some(&state), provider)
        || !admission::scheduled_available(&status, &providers, Some(&state), false, provider, false)
        || (endpoint == Endpoint::Local
            && memory.is_none_or(|m| !(0.0..85.0).contains(&m.used_percent)))
    {
        return Err(HELD);
    }
    Ok(state)
}

fn check_capacity(endpoint: Endpoint, jobs: Option<usize>) -> Checked<()> {
    if endpoint == Endpoint::Local {
        let count = jobs.ok_or(HELD)?;
        if count >= crate::workload_balancer::DEFAULT_MAX_HEAVY_JOBS_PER_NODE {
            return Err(BUSY);
        }
    }
    Ok(())
}

fn execute(
    dispatcher: &PromptExecutorScheduleDispatcher,
    run: &DueScheduleRun,
    task: Task,
) -> Checked<String> {
    let start = Instant::now();
    let endpoint = task.endpoint();
    let (provider, model, url) = endpoint.pin();
    let SchedulePromptExecutor::Harness(exec) = &dispatcher.executor else {
        return Err(HELD);
    };
    let root = exec.fw_dir.as_deref().ok_or(HELD)?;
    let dir = dispatcher.toggles.as_ref().ok_or(HELD)?.state_dir();
    check_host(dispatcher, endpoint)?;
    let _slot = match endpoint {
        Endpoint::Local => exec
            .local_concurrency
            .try_acquire_with_limit(url, exec.local_concurrency.max_concurrent().min(1)),
        Endpoint::T4 => exec
            .local_concurrency
            .try_acquire_colab_with_limit(exec.local_concurrency.max_concurrent_colab().min(1)),
    }
    .ok_or(BUSY)?;
    storage::verify_dir_no_reparse(root).map_err(|_| HELD)?;
    let _lease = storage::lock(&root.join(format!("bounded-{provider}.lock")))
        .map_err(|_| HELD)?
        .ok_or(BUSY)?;
    if endpoint == Endpoint::T4 && exec.colab_checker.as_ref().is_some_and(|c| !c.endpoint_available(url)) {
        return Err(HELD);
    }
    let packet = packet::load(dir, run, task)?;
    let mut bridge = bridge::Managed::open(endpoint, root, start + LIMIT)?;
    let ready = bridge.receive()?;
    let probed_at = Instant::now();
    let state = check_host(dispatcher, endpoint)?;
    let pacing = if endpoint == Endpoint::T4 {
        manager_pacing(
            &ready,
            crate::colab_routes::colab_settings(&state).1,
            (dispatcher.now_fn)(),
        )
        .map(|mut report| {
            report["per_runtime_cu_cap"] = json!(
                state
                    .provider_pacing
                    .get("colab")
                    .and_then(|p| p.per_runtime_cu_cap)
            );
            report
        })
    } else {
        None
    };
    if probed_at.elapsed() > Duration::from_secs(10) {
        return Err(HELD);
    }
    admit(endpoint, &ready, pacing.as_ref())?;
    // The managed local cold start may have taken minutes. Re-read the
    // approval before disclosing evidence and refuse a revoked/replaced case.
    if !packet.still_current(dir, run, task)? {
        return Err(NO_INPUT);
    }
    let request = packet.request(run, model)?;
    let sent = Instant::now();
    let reply = bridge.complete(&request)?;
    let metrics = packet.score(task, &reply, model, sent.elapsed())?;
    packet.remember()?;
    Ok(run
        .routing
        .provider_reply(provider, model, &format!("{url} {metrics}")))
}

// The exclusive manager validates every daily ledger and the active lease twice.
// Its "spent" is lifetime spend. Use the provider balance measured at acquisition
// for monthly pacing. The reservation counts toward the monthly cap here, while
// admit charges it exactly once against the reported headroom.
fn manager_pacing(ready: &Value, cap: f64, now: chrono::DateTime<chrono::Utc>) -> Option<Value> {
    use crate::colab_pacing::{
        ColabPacingConfig, evaluate_colab_pacing, monthly_cap_reached, period_id_utc,
    };
    if ready["lease_verified"] != true || ready["period_id"] != period_id_utc(now) {
        return None;
    }
    let balance = ready["balance_before_cu"]
        .as_f64()
        .filter(|b| b.is_finite() && *b > 0.0)?;
    let committed = ready["committed_cu"]
        .as_f64()
        .filter(|c| c.is_finite() && *c >= 0.0)?;
    let mut config = ColabPacingConfig::default();
    config.monthly_banked_cu = config.monthly_banked_cu.max(balance);
    let used = config.monthly_banked_cu - balance;
    let mut report = evaluate_colab_pacing(used, 1, &config, now);
    report.dispatch_recommended &= !monthly_cap_reached(used, committed, config.monthly_banked_cu);
    let mut value = serde_json::to_value(report).ok()?;
    value["daily_cu_cap"] = json!(cap);
    Some(value)
}

// Readiness comes from this occurrence's authenticated challenge, never a cached meter.
// The manager enforces the session lease and reports its unsettled CU plus teardown reserve.
fn admit(endpoint: Endpoint, ready: &Value, pacing: Option<&Value>) -> Checked<()> {
    let (provider, model, url) = endpoint.pin();
    if ready["busy"] == true {
        return Err(BUSY);
    }
    if ready["provider"] != provider
        || ready["model"] != model
        || ready["url"] != url
        || ready["ready"] != true
        || ready["busy"] != false
    {
        return Err(HELD);
    }
    if endpoint == Endpoint::Local {
        check_capacity(
            endpoint,
            ready["heavy_jobs"].as_u64().and_then(|n| n.try_into().ok()),
        )?;
        return (ready["profile"] == "colibri"
            && ready["slot"] == 0
            && ready["owner_verified"] == true
            && ready["resources_ok"] == true)
            .then_some(())
            .ok_or(HELD);
    }
    let p = pacing.ok_or(HELD)?;
    let cu = |v: &Value| {
        v.as_f64()
            .filter(|x| x.is_finite() && *x >= 0.0)
            .ok_or(HELD)
    };
    let committed = cu(&ready["committed_cu"])?;
    let daily_cap = cu(&p["daily_cu_cap"])?;
    let session_cap = if p["per_runtime_cu_cap"].is_null() {
        crate::colab_pacing::ColabPacingConfig::default().per_session_cap_cu
    } else {
        cu(&p["per_runtime_cu_cap"])?
    };
    if ready["profile"] != "t4-qwen4-abliterated"
        || ready["gpu"] != "Tesla T4"
        || ready["lease_verified"] != true
        || p["active_runtimes"] != 1
        || p["coverage_complete"] != true
        || p["commitment_coverage_complete"] != true
        || p["dispatch_recommended"] != true
        || committed <= 0.0
        || committed >= session_cap
        || cu(&ready["cap_cu"])? != daily_cap
        || cu(&ready["daily_cu"])? + committed >= daily_cap
        || cu(&p["available_headroom_cu"])? <= committed
    {
        return Err(HELD);
    }
    Ok(())
}
