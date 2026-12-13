//! Primary daemon only. Enable observation with slot_refill.enabled and isolated
//! local work with slot_refill.auto_dispatch. The automatic route uses the
//! configured parent_thread_id (default main-console) and managed Orbis worktrees.
//! A stable delegate ID keeps a To-Do from running again after daemon restart.
use super::{BalanceContext, DelegatePlacement, LoopbackServer, Snapshot, place_delegate};
use crate::{
    auto_policy::AutoPolicy,
    auto_router::{AutoDelegateResources, evaluate_auto_delegate},
    runner::{ServiceError, SessionService},
    slot_refill_publisher as publisher,
    storage::{atomic, read},
};
use chrono::{DateTime, Utc};
use fw_core::slot_refill::{
    ProviderGateDecision, RefillCandidate, SlotRefillPolicy, SlotSnapshot, plan_refills,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

const STATUS: &str = "slot_refill_status.json";
const STATUS_LIMIT: usize = 4096;
const TASK_DIGEST_CHARS: usize = 32;
const BYTES_PER_GIB: f64 = (1_u64 << 30) as f64;
const COOLDOWN_S: i64 = 60;
const RETRY_S: i64 = 300;
// Queue titles contain no complete write set. Serialize across the whole repo.
const KEY: &str = "repo:arijaekim/orbis";
const POOL: &str = "local";
const PROVIDER: &str = "auto";

pub(crate) fn projection(dir: Option<&Path>) -> Value {
    let mut result = json!({
        "schema_version":1,"enabled":false, "auto_dispatch":false, "last_tick_at":null,
        "active_lanes":null, "available_slots":null, "last_decision":"held",
        "blocked_reason":"observation_unavailable", "task_id":null,
        "last_dispatch_at":null, "retry_at":null, "open_prs":null, "disk_free_gb":null
    });
    if let Some(dir) = dir {
        let corrupt = || {
            let mut held = result.clone();
            held["blocked_reason"] = json!("receipt_corrupt");
            held["available_slots"] = json!(0);
            held
        };
        let bytes = match read(&dir.join(STATUS), STATUS_LIMIT) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return result,
            Err(_) => return corrupt(),
        };
        let Ok(Value::Object(fields)) = serde_json::from_slice(&bytes) else {
            return corrupt();
        };
        if fields.get("schema_version") != Some(&json!(1))
            || result
                .as_object()
                .unwrap()
                .keys()
                .any(|key| !fields.contains_key(key))
            || !fields["enabled"].is_boolean()
            || !fields["auto_dispatch"].is_boolean()
            || !fields["last_tick_at"].is_string()
            || !matches!(
                fields["last_decision"].as_str(),
                Some("held" | "pending" | "dispatched")
            )
            || ["task_id", "blocked_reason"]
                .iter()
                .any(|k| !fields[*k].is_null() && !fields[*k].is_string())
            || [
                "active_lanes",
                "available_slots",
                "last_dispatch_at",
                "open_prs",
            ]
            .iter()
            .any(|k| !fields[*k].is_null() && !fields[*k].is_u64())
            || !(fields["disk_free_gb"].is_null() || fields["disk_free_gb"].is_number())
        {
            return corrupt();
        }
        match fields.get("retry_at") {
            Some(Value::Null)
                if fields.get("last_decision").and_then(Value::as_str) == Some("held")
                    && fields.get("last_dispatch_at").is_none_or(Value::is_null) => {}
            Some(n) if n.as_i64().is_some_and(|v| v >= 0) => {}
            _ => return corrupt(),
        }
        for (key, value) in fields {
            if result.get(&key).is_some() && !value.is_object() && !value.is_array() {
                result[key] = value;
            }
        }
    }
    result
}

fn save(dir: &Path, status: &Value) -> std::io::Result<()> {
    atomic(&dir.join(STATUS), &serde_json::to_vec(status)?, None)
}

fn candidate(title: &str) -> RefillCandidate {
    let hash = format!("{:x}", Sha256::digest(title.trim().to_lowercase()));
    RefillCandidate {
        task_id: format!("refill-{}", &hash[..TASK_DIGEST_CHARS]),
        priority: 0,
        required_pool: POOL.into(),
        provider: PROVIDER.into(),
        is_heavy_local: true,
        remote_eligible: false,
        conflict_key: Some(KEY.into()),
    }
}

fn snapshot(active: usize, ram: Option<f64>) -> SlotSnapshot {
    SlotSnapshot {
        active_slots_per_pool: [(POOL.into(), active)].into(),
        active_slots_per_host: [(POOL.into(), active)].into(),
        current_ram_pct: ram,
        active_heavy_local: active,
        provider_gates: Default::default(),
        burn_mode_providers: Default::default(),
        active_conflict_keys: if active > 0 {
            [KEY.into()].into()
        } else {
            Default::default()
        },
    }
}

struct Admission<'a> {
    policy: Option<&'a AutoPolicy>,
    resources: AutoDelegateResources,
    slots: SlotSnapshot,
}

impl Admission<'_> {
    fn check(&self, item: &RefillCandidate, prompt: &str) -> Result<(), String> {
        let policy = self.policy.ok_or("policy_unavailable")?;
        // Local placement only. No peer can receive a task through this path.
        let decision = evaluate_auto_delegate(
            policy,
            &self.resources,
            &policy.classify_prompt(prompt, &[]),
            &[],
        );
        if !decision.allow_delegate
            || !decision.target_local_host
            || decision.requires_action_confirmation
        {
            return Err(decision.reason);
        }
        if self.slots.active_heavy_local
            >= policy.resource_guards.max_concurrent_local_requests as usize
        {
            return Err("local_capacity".into());
        }
        let key = item.conflict_key.as_ref().ok_or("missing_conflict_key")?;
        if self.slots.active_conflict_keys.contains(key) {
            return Err("conflict".into());
        }
        Ok(())
    }
}

fn publish(
    dir: &Path,
    slots: &SlotSnapshot,
    items: &[RefillCandidate],
    now: i64,
) -> std::io::Result<()> {
    let doc = json!({"observed_at":now,"snapshot":slots,"candidates":items});
    atomic(
        &dir.join(publisher::OUTPUT_FILE),
        &serde_json::to_vec(&doc)?,
        None,
    )
}

fn slot_refill_dispatcher(
    dir: &Path,
    status: &mut Value,
    now: i64,
    item: &RefillCandidate,
    check: Result<(), String>,
    spawn: impl FnOnce() -> bool,
) -> Result<(), String> {
    if status["auto_dispatch"] != true {
        return Err("dispatch_disabled".into());
    }
    check?;
    if status["retry_at"].as_i64().unwrap_or_default() > now {
        return Err("cooldown".into());
    }
    status["retry_at"] = json!(now.saturating_add(RETRY_S));
    status["task_id"] = json!(item.task_id);
    status["last_decision"] = json!("pending");
    save(dir, status).map_err(|_| "receipt_unavailable")?;
    if !spawn() {
        return Err("runner_rejected".into());
    }
    status["retry_at"] = json!(now.saturating_add(COOLDOWN_S));
    status["last_dispatch_at"] = json!(now);
    status["last_decision"] = json!("dispatched");
    status["available_slots"] = json!(0);
    Ok(())
}

impl LoopbackServer {
    pub(crate) fn tick_slot_refill(
        &self,
        dir: &Path,
        svc: &SessionService,
        worktrees: Option<&crate::worktrees::WorktreeService>,
        snap: &Snapshot<'_>,
    ) {
        let now = Utc::now();
        self.refill_at(
            dir,
            svc,
            snap,
            now,
            || worktrees.and_then(|w| w.orbis_repo()),
            || {
                let ram = crate::host::sample_memory()
                    .map(|m| m.used_percent)
                    .filter(|p| (0.0..=100.0).contains(p));
                let disk = worktrees
                    .map(|w| w.worktree_root())
                    .and_then(crate::host::sample_disk)
                    .map(|d| d.free_bytes as f64 / BYTES_PER_GIB);
                let prs = self
                    .live_services
                    .as_ref()
                    .and_then(|l| l.pr_snapshot.as_ref())
                    .and_then(|backend| {
                        let open = backend.pr_snapshot(None, now, false).open_prs;
                        let age = (now
                            - DateTime::parse_from_rfc3339(open.fetched_at.as_deref()?)
                                .ok()?
                                .with_timezone(&Utc))
                        .to_std()
                        .ok()?;
                        if !open.ok || age > crate::live_routes::PR_CACHE_TTL {
                            return None;
                        }
                        u32::try_from(open.count?).ok()
                    });
                AutoDelegateResources {
                    ram_pct: ram,
                    disk_free_gb: disk,
                    open_prs_in_repo: prs,
                }
            },
        )
    }
    pub(super) fn refill_at<'a>(
        &self,
        dir: &Path,
        svc: &SessionService,
        snap: &Snapshot<'_>,
        now: DateTime<Utc>,
        resolve_repo: impl FnOnce() -> Option<&'a Path>,
        observe: impl FnOnce() -> AutoDelegateResources,
    ) {
        let Ok(_tick) = svc.refill_tick.try_lock() else {
            return;
        };
        let Some(skill) = dir.parent() else { return };
        let config = publisher::load_config(skill);
        let enabled = publisher::enabled_in_config(&config);
        let settings = &config["slot_refill"];
        let auto = enabled && settings["auto_dispatch"] == true;

        let previous = projection(Some(dir));
        if previous["blocked_reason"] == "receipt_corrupt" {
            let _ = publisher::clear(dir);
            return;
        }
        if !enabled && previous["blocked_reason"] == "disabled" {
            let _ = publisher::clear(dir);
            return;
        }
        let mut status = json!({
            "schema_version":1,"open_prs":null,"disk_free_gb":null,"enabled":enabled, "auto_dispatch":auto, "last_tick_at":now.to_rfc3339(),
            "active_lanes":null, "available_slots":null, "last_decision":"held",
            "blocked_reason":null, "retry_at":previous["retry_at"],
            "last_dispatch_at":previous["last_dispatch_at"], "task_id":previous["task_id"]
        });
        let result = (|| -> Result<(), String> {
            if !enabled {
                let _ = publisher::clear(dir);
                return Err("disabled".into());
            }
            let Some(active) = svc.active_delegate_count() else {
                let _ = publisher::clear(dir);
                return Err("runner_unavailable".into());
            };
            status["active_lanes"] = json!(active);
            let policy = self
                .auto_policy
                .as_ref()
                .and_then(|store| store.load().ok());
            status["available_slots"] = json!(0);
            let resources = observe();
            let ram = resources.ram_pct;
            let disk = resources.disk_free_gb;
            let prs = resources.open_prs_in_repo;
            status["disk_free_gb"] = json!(disk);
            status["open_prs"] = json!(prs);
            let mut admission = Admission {
                policy: policy.as_ref(),
                resources,
                slots: snapshot(active, ram),
            };
            let mut items = Vec::new();
            let mut first = None;
            let queue = self
                .live_services
                .as_ref()
                .and_then(|l| l.skill_dir.as_deref())
                .unwrap_or(skill);
            for row in crate::live_routes::read_backlog_summary(Some(queue)).todo_items {
                if row.status != "To-Do" {
                    continue;
                }
                let item = candidate(&row.title);
                match svc.get_delegate(&item.task_id) {
                    Ok(_) => continue,
                    Err(ServiceError::NotFound(_)) => {}
                    Err(_) => {
                        let _ = publisher::clear(dir);
                        return Err("delegate_store_unavailable".into());
                    }
                }
                if first.is_none() {
                    first = Some(row.title)
                }
                items.push(item);
                if items.len() == publisher::MAX_CANDIDATES {
                    break;
                }
            }
            let prompt = first.map(|title|format!(
 "Work on the Orbis queue item: {title}. Verify the full item is still To-Do \
 in the active queue before starting. Stop if ambiguous or unavailable."
 )).unwrap_or_default();
            let check = items
                .first()
                .ok_or_else(|| "empty_queue".to_owned())
                .and_then(|item| admission.check(item, &prompt));
            admission.slots.provider_gates.insert(
                PROVIDER.into(),
                if check.is_ok() {
                    ProviderGateDecision::Allow
                } else {
                    ProviderGateDecision::Hold
                },
            );
            let check = check.and_then(|()| {
                let policy: SlotRefillPolicy = serde_json::from_value(settings.clone())
                    .map_err(|_| "invalid_refill_policy")?;
                if plan_refills(&policy, &admission.slots, &items[..1])
                    .assignments
                    .is_empty()
                {
                    return Err("refill_policy".into());
                }
                resolve_repo()
                    .and_then(Path::to_str)
                    .ok_or_else(|| "repo_unresolved".to_owned())
            });
            if check.is_err() {
                admission
                    .slots
                    .provider_gates
                    .insert(PROVIDER.into(), ProviderGateDecision::Hold);
            } else {
                // All queued work shares a single exclusive repository key.
                status["available_slots"] = json!(1);
            }
            publish(dir, &admission.slots, &items, now.timestamp())
                .map_err(|_| "publish_failed")?;
            let item = items.first().ok_or("empty_queue")?;
            let parent = settings["parent_thread_id"]
                .as_str()
                .unwrap_or("main-console");
            if !auto {
                return Err("dispatch_disabled".into());
            }
            let repo = check?;
            let dispatch = slot_refill_dispatcher(
                dir,
                &mut status,
                now.timestamp(),
                item,
                Ok(()),
                || {
                    if svc.active_delegate_count() != Some(active)
                        || self
                            .auto_policy
                            .as_ref()
                            .and_then(|store| store.load().ok())
                            != policy
                        || publisher::load_config(skill) != config
                    {
                        return false;
                    }
                    let body = json!({"id":item.task_id,"parent_thread_id":parent,"provider":"auto","prompt":prompt,"isolation":"worktree","repo_path":repo});
                    let result = place_delegate(
                        body.to_string().as_bytes(),
                        svc,
                        snap,
                        self.toggles.as_ref(),
                        self.auto_policy.as_ref(),
                        BalanceContext {
                            refill: true,
                            ..Default::default()
                        },
                        now,
                    );
                    matches!(result,Ok(DelegatePlacement::Local(r)) if (200..300).contains(&r.status))
                },
            );
            let remaining = if dispatch.is_ok() {
                &items[1..]
            } else {
                &items[..]
            };
            refresh_after_attempt(
                dir,
                &mut status,
                svc.active_delegate_count(),
                ram,
                remaining,
                now.timestamp(),
            );
            dispatch
        })();
        if let Err(reason) = result {
            status["last_decision"] = json!("held");
            status["blocked_reason"] = json!(reason)
        }
        let _ = save(dir, &status);
        if let Some(live) = &self.live_services {
            live.invalidate_live_cache()
        }
    }
}

fn refresh_after_attempt(
    dir: &Path,
    status: &mut Value,
    running: Option<usize>,
    ram: Option<f64>,
    items: &[RefillCandidate],
    now: i64,
) {
    status["available_slots"] = json!(0);
    status["active_lanes"] = json!(running);
    if let Some(count) = running {
        let mut updated = snapshot(count, ram);
        updated
            .provider_gates
            .insert(PROVIDER.into(), ProviderGateDecision::Hold);
        if publish(dir, &updated, items, now).is_err() {
            let _ = publisher::clear(dir);
        }
    } else {
        let _ = publisher::clear(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auto_policy::AutoDelegateMode, storage::tests::temp_root};
    fn healthy() -> AutoDelegateResources {
        AutoDelegateResources {
            ram_pct: Some(20.),
            disk_free_gb: Some(1000.),
            open_prs_in_repo: Some(0),
        }
    }
    fn policy() -> AutoPolicy {
        AutoPolicy {
            auto_delegate_mode: AutoDelegateMode::Smart,
            ..Default::default()
        }
    }
    #[test]
    fn fresh_publication() {
        let dir = temp_root("refill-live");
        let now = Utc::now().timestamp();
        publish(&dir, &snapshot(1, None), &[candidate("check tests")], now).unwrap();
        let doc: Value =
            serde_json::from_slice(&std::fs::read(dir.join(publisher::OUTPUT_FILE)).unwrap())
                .unwrap();
        assert_eq!(doc["observed_at"], now);
        assert_eq!(doc["snapshot"]["active_slots_per_pool"][POOL], 1);
        assert!(doc["snapshot"]["current_ram_pct"].is_null());
        assert_eq!(doc["candidates"][0]["conflict_key"], KEY);
        std::fs::remove_dir_all(dir).unwrap();
    }
    fn denied(
        policy: AutoPolicy,
        resources: AutoDelegateResources,
        slots: SlotSnapshot,
        auto: bool,
    ) {
        let item = candidate("run tests");
        let check = Admission {
            policy: Some(&policy),
            resources,
            slots,
        }
        .check(&item, "run tests");
        let mut status = json!({"auto_dispatch":auto});
        assert!(
            slot_refill_dispatcher(Path::new("."), &mut status, 1, &item, check, || panic!(
                "unexpected worker"
            ))
            .is_err()
        );
        assert!(status["task_id"].is_null());
    }
    #[test]
    fn disabled_and_policy_off() {
        denied(policy(), healthy(), snapshot(0, None), false);
        denied(
            AutoPolicy {
                auto_delegate_mode: AutoDelegateMode::Off,
                ..policy()
            },
            healthy(),
            snapshot(0, None),
            true,
        );
    }
    #[test]
    fn collision_and_capacity() {
        let mut slots = snapshot(0, Some(20.));
        slots.active_conflict_keys.insert(KEY.into());
        denied(policy(), healthy(), slots, true);
        denied(policy(), healthy(), snapshot(usize::MAX, Some(20.)), true);
    }
    #[test]
    fn missing_and_exhausted_resources() {
        for r in [
            AutoDelegateResources {
                ram_pct: None,
                ..healthy()
            },
            AutoDelegateResources {
                ram_pct: Some(100.),
                ..healthy()
            },
            AutoDelegateResources {
                disk_free_gb: None,
                ..healthy()
            },
            AutoDelegateResources {
                disk_free_gb: Some(0.),
                ..healthy()
            },
            AutoDelegateResources {
                open_prs_in_repo: None,
                ..healthy()
            },
            AutoDelegateResources {
                open_prs_in_repo: Some(policy().resource_guards.max_open_prs_per_repo),
                ..healthy()
            },
        ] {
            denied(policy(), r, snapshot(0, None), true)
        }
    }
    #[test]
    fn rejected_start_refreshes_hook() {
        let dir = temp_root("refill-rejected");
        let mut status = json!({"available_slots":1,"auto_dispatch":true});
        let item = candidate("test");
        assert!(slot_refill_dispatcher(&dir, &mut status, 1, &item, Ok(()), || false).is_err());
        refresh_after_attempt(&dir, &mut status, Some(1), Some(20.), &[item], 1);
        assert_eq!(status["available_slots"], 0);
        assert_eq!(status["active_lanes"], 1);
        let doc: Value =
            serde_json::from_slice(&std::fs::read(dir.join(publisher::OUTPUT_FILE)).unwrap())
                .unwrap();
        assert_eq!(doc["snapshot"]["provider_gates"][PROVIDER], "hold");
        assert_eq!(doc["snapshot"]["active_conflict_keys"][0], KEY);
        assert_eq!(doc["candidates"].as_array().unwrap().len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn healthy_dispatch_once_and_receipt() {
        let dir = temp_root("refill-dispatch");
        let mut status = projection(None);
        status["last_tick_at"] = json!("2026-12-13T00:00:00Z");
        status["blocked_reason"] = Value::Null;
        status["auto_dispatch"] = json!(true);
        let mut count = 0;
        let item = candidate("run tests");
        for _ in 0..2 {
            let check = Admission {
                policy: Some(&policy()),
                resources: healthy(),
                slots: snapshot(0, Some(20.)),
            }
            .check(&item, "run tests");
            let _ = slot_refill_dispatcher(&dir, &mut status, 1, &item, check, || {
                count += 1;
                true
            });
        }
        assert_eq!(count, 1);
        save(&dir, &status).unwrap();
        assert_eq!(projection(Some(&dir))["last_decision"], "dispatched");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
