//! Linked portable work uses the existing placement journal and backlog claim.
//! Local checkout tasks never leave this host.
use super::*;
use crate::{
    runner::SessionService,
    toggles::FleetCapability,
    workload_balancer::{PlacementScope, WorkloadBalancer},
};
use fw_core::pacing::burn_plan::Host;
use std::{cell::RefCell, time::Instant};

pub(super) fn hosts(
    b: Option<&WorkloadBalancer>,
    t: &ToggleState,
    candidates: &mut [RefillCandidate],
    store: &crate::auto_policy::AutoPolicyStore,
    routes: &Routes,
) -> BTreeMap<String, Vec<Host>> {
    let mut hosts = BTreeMap::new();
    let Some(b) = b.filter(|b| b.linked()) else {
        return hosts;
    };
    let Ok(policy) = store.load() else {
        return hosts;
    };
    if policy.auto_delegate_mode != crate::auto_policy::AutoDelegateMode::FullFleet {
        return hosts;
    }
    // Only the selected task has proven model and role support on this link.
    let mut portable: Vec<_> = candidates
        .iter_mut()
        .filter(|c| c.remote_eligible)
        .collect();
    portable.sort_by_key(|c| (std::cmp::Reverse(c.priority), &c.task_id));
    for c in portable {
        c.remote_eligible = false;
        if hosts.contains_key(&c.provider) {
            continue;
        }
        let Some(route) = routes.selected.get(&c.task_id) else {
            continue;
        };
        let Ok(provider) = crate::runner::delegate_provider(&c.provider) else {
            continue;
        };
        let key = provider.as_str();
        let Ok(fleet) = b.filtered_snapshot(
            None,
            None,
            None,
            PlacementScope::Peers,
            &[format!("provider:{key}")],
            |name, r| {
                crate::workload_balancer::linked::permitted(&policy, &route.category, name)
                    && r.results
                    && r.supports(key, &route.model)
                    && t.fleet_sharing
                        .effective(&[name], FleetCapability::Services)
            },
        ) else {
            continue;
        };
        let crate::workload_balancer::BalanceDecision::Selected { node_id, .. } = fleet.decision
        else {
            continue;
        };
        let Some(view) = fleet.views.iter().find(|v| v["node_id"] == node_id) else {
            continue;
        };
        let (_, cpu_limit_pct) = fleet.policy.limits(&node_id);
        c.remote_eligible = true;
        hosts.insert(
            c.provider.clone(),
            vec![Host {
                id: node_id,
                ram_pct: view["ram_pct"].as_f64(),
                cpu_pct: view["cpu_pct"].as_f64(),
                cpu_limit_pct,
                streams: 1,
                active_heavy: 0,
                max_heavy: 0,
            }],
        );
    }
    hosts
}

struct Running {
    node: String,
    parent: String,
    started: Instant,
    provider: String,
    started_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Default)]
pub(crate) struct Pending(RefCell<BTreeMap<String, Running>>);
impl Pending {
    pub fn len(&self) -> usize {
        self.0.borrow().len()
    }

    pub(super) fn active(&self) -> Vec<(String, chrono::DateTime<chrono::Utc>)> {
        self.0
            .borrow()
            .values()
            .map(|r| (r.provider.clone(), r.started_at))
            .collect()
    }

    /// A crash leaves refill_launching durable. Existing reconciliation blocks
    /// ambiguous claims instead of replaying a possibly delivered remote job.
    pub fn refresh(
        &mut self,
        dir: &Path,
        b: Option<&WorkloadBalancer>,
        svc: Option<&SessionService>,
    ) -> io::Result<()> {
        if self.len() == 0 {
            return Ok(());
        }
        let mut ledger =
            crate::backlog::Ledger::open(dir).map_err(|_| io::Error::other("refill ledger"))?;
        let mut done = vec![];
        for (id, run) in self.0.get_mut().iter() {
            let result = b.and_then(|b| {
                let row = b.remote_status(&run.node, id).ok()?;
                if !b.matches_parent(&run.node, id, &run.parent, row["parent_thread_id"].as_str()) {
                    return None;
                }
                let state: crate::threads::DelegateState =
                    serde_json::from_value(row["state"].clone()).ok()?;
                state.is_terminal().then_some((state, row))
            });
            let finished = match result {
                Some((state, row)) => {
                    let reply = row["summary"]
                        .as_str()
                        .or_else(|| row["transcript"].as_str())
                        .unwrap_or("Peer finished without a summary");
                    let saved = svc.is_some_and(|svc| {
                        svc.append_message(
                            &run.parent,
                            crate::threads::NewMessage {
                                id: Some(id.clone()),
                                role: "assistant".into(),
                                content: reply.to_owned(),
                                finish_reason: None,
                                partial: false,
                            },
                            chrono::Utc::now(),
                        )
                        .is_ok()
                    });
                    Some(saved && state.has_reply())
                }
                None if run.started.elapsed()
                    >= crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT =>
                {
                    Some(false)
                }
                None => None,
            };
            if ledger
                .peer_progress(id, finished)
                .map_err(|_| io::Error::other("peer refill claim"))?
            {
                done.push(id.clone());
            }
        }
        for id in done {
            self.0.get_mut().remove(&id);
        }
        Ok(())
    }
}

pub(crate) struct Launch<'a> {
    node: &'a str,
    runtime: &'a SlotRefillRuntime,
    status: &'a Value,
}
impl<'a> Launch<'a> {
    pub(super) fn new(
        batch: &'a burn::Batch,
        c: &RefillCandidate,
        runtime: &'a SlotRefillRuntime,
        status: &'a Value,
    ) -> Option<Self> {
        if !c.remote_eligible || c.is_heavy_local || !batch.controlled.contains(&c.provider) {
            return None;
        }
        let node = &batch
            .plans
            .get(&c.provider)?
            .hosts
            .iter()
            .find(|h| h.host_id != LOCAL_POOL && h.light_swarm_slots > 0)?
            .host_id;
        Some(Self {
            node,
            runtime,
            status,
        })
    }
}

pub(crate) trait PeerLaunch {
    fn start(
        &self,
        b: &WorkloadBalancer,
        svc: &SessionService,
        body: Value,
    ) -> Result<(), crate::runner::ServiceError>;
}

impl PeerLaunch for Launch<'_> {
    fn start(
        &self,
        b: &WorkloadBalancer,
        svc: &SessionService,
        body: Value,
    ) -> Result<(), crate::runner::ServiceError> {
        let snap = crate::http::Snapshot {
            status: self.status,
            providers: &self.runtime.providers,
        };
        let denied = || crate::runner::ServiceError::Unavailable("peer_refill_unavailable");
        let id = body["id"].as_str().ok_or_else(denied)?;
        let parent = body["parent_thread_id"].as_str().ok_or_else(denied)?;
        let provider = body["provider"].as_str().ok_or_else(denied)?;
        crate::http::portable::start_refill(
            &body,
            svc,
            &snap,
            &self.runtime.store,
            b,
            self.runtime.telemetry.as_deref(),
            self.runtime.pr_snapshot.clone(),
            self.node,
        )
        .map_err(|_| denied())?;
        self.runtime.peers.0.borrow_mut().insert(
            id.into(),
            Running {
                node: self.node.into(),
                parent: parent.into(),
                started: Instant::now(),
                provider: routing::canonical_burn_provider(provider).into(),
                started_at: chrono::Utc::now(),
            },
        );
        Ok(())
    }
}
