//! Linked portable work uses the existing placement journal and backlog claim.
//! Local checkout tasks never leave this host.
use super::*;
use crate::{
    backlog::PeerEnd,
    runner::SessionService,
    threads::DelegateState,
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
    for c in candidates.iter_mut().filter(|c| c.remote_eligible) {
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
        let demand = if c.is_heavy_local {
            crate::workload_balancer::PlacementDemand::HeavyBuild
        } else {
            route.demand
        };
        let Ok(fleet) = b.filtered_snapshot(
            None,
            None,
            None,
            (PlacementScope::Peers, demand),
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
    /// When the peer last proved that the work is alive.
    confirmed: Instant,
    // Keep a verified result across ledger failures, even if the link disappears.
    finished: Option<PeerEnd>,
    provider: String,
}

/// One reading of a peer run, already checked against its link.
enum Seen {
    Alive,
    /// The peer cannot be reached, or its answer proves nothing about this run.
    Unknown,
    /// Also a run that was handed over: its successor is not reported to this host.
    Ended(DelegateState),
}

impl Running {
    fn read(&self, b: Option<&WorkloadBalancer>, id: &str) -> (Seen, Value) {
        let Some((b, row)) = b.and_then(|b| Some((b, b.remote_status(&self.node, id).ok()?)))
        else {
            return (Seen::Unknown, Value::Null);
        };
        if !b.matches_parent(&self.node, id, &self.parent, row["parent_thread_id"].as_str()) {
            return (Seen::Unknown, Value::Null);
        }
        let seen = match serde_json::from_value::<DelegateState>(row["state"].clone()) {
            Ok(state) if state.is_terminal() => Seen::Ended(state),
            Ok(_) => Seen::Alive,
            Err(_) => Seen::Unknown,
        };
        (seen, row)
    }

    /// `None` while the run may still be working. A run has no time limit as long as its peer
    /// answers. Only silence for the whole timeout makes the outcome unknown.
    fn settle(&mut self, seen: Seen, now: Instant) -> Option<PeerEnd> {
        match seen {
            Seen::Ended(state) => return Some(PeerEnd::State(state)),
            Seen::Alive => self.confirmed = now,
            Seen::Unknown => {
                return (now.saturating_duration_since(self.confirmed)
                    >= crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT)
                    .then_some(PeerEnd::Lost);
            }
        }
        None
    }
}

/// The thread write can survive a failed ledger transaction. A retry must
/// recognize that same assistant message without accepting an unrelated id collision.
pub(super) fn save_receipt(
    svc: Option<&SessionService>, parent: &str, id: &str, reply: &str, state: DelegateState,
) -> PeerEnd {
    let Some(svc) = svc else { return PeerEnd::Lost };
    let message = crate::threads::NewMessage {
        id: Some(id.into()),
        role: "assistant".into(),
        content: reply.into(),
        finish_reason: None,
        partial: false,
    };
    match svc.append_message(parent, message, chrono::Utc::now()) {
        Ok(_) => PeerEnd::State(state),
        Err(crate::runner::ServiceError::Conflict(_))
            if svc.get_thread(parent).is_ok_and(|thread| thread.messages.iter().any(|m| {
                m.id == id && m.role == "assistant" && m.content == reply && !m.partial
                    && m.finish_reason.is_none()
            })) => PeerEnd::State(state),
        _ => PeerEnd::Lost,
    }
}

#[derive(Default)]
pub(crate) struct Pending {
    runs: RefCell<BTreeMap<String, Running>>,
    // Keep the settlement time even for runs that started and ended between polls.
    dirty: RefCell<BTreeMap<String, chrono::DateTime<chrono::Utc>>>,
}
impl Pending {
    pub fn len(&self) -> usize {
        self.runs.borrow().len()
    }

    pub(super) fn track(&self, id: &str, node: &str, parent: &str, provider: &str) {
        let provider = routing::canonical_burn_provider(provider).to_owned();
        self.dirty.borrow_mut().insert(provider.clone(), chrono::Utc::now());
        let replaced = self.runs.borrow_mut().insert(
            id.into(),
            Running {
                node: node.into(),
                parent: parent.into(),
                confirmed: Instant::now(),
                finished: None,
                provider,
            },
        );
        if let Some(old) = replaced {
            self.dirty.borrow_mut().insert(old.provider, chrono::Utc::now());
        }
    }

    pub(super) fn active(&self) -> Vec<String> {
        self.runs.borrow().values().map(|r| r.provider.clone()).collect()
    }

    pub(super) fn dirty(&self, provider: &str) -> bool {
        self.dirty.borrow().contains_key(provider)
    }

    pub(super) fn acknowledge_baseline(&self, provider: &str, observed: chrono::DateTime<chrono::Utc>) {
        if !self.runs.borrow().values().any(|run| run.provider == provider)
            && self.dirty.borrow().get(provider).is_some_and(|settled| observed > *settled)
        {
            self.dirty.borrow_mut().remove(provider);
        }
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
        for (id, run) in self.runs.get_mut().iter_mut() {
            if run.finished.is_none() {
                let (seen, row) = run.read(b, id);
                run.finished = match run.settle(seen, Instant::now()) {
                    Some(PeerEnd::State(state)) => {
                        let reply = row["summary"]
                            .as_str()
                            .or_else(|| row["transcript"].as_str())
                            .unwrap_or("Peer finished without a summary");
                        Some(save_receipt(svc, &run.parent, id, reply, state))
                    }
                    lost_or_running => lost_or_running,
                };
            }
            if ledger
                .peer_progress(id, run.finished)
                .map_err(|_| io::Error::other("peer refill claim"))?
            {
                done.push(id.clone());
            }
        }
        for id in done {
            if let Some(run) = self.runs.get_mut().remove(&id) {
                self.dirty.get_mut().insert(run.provider, chrono::Utc::now());
            }
        }
        Ok(())
    }
}

pub(crate) struct Launch<'a> {
    node: &'a str,
    runtime: &'a SlotRefillRuntime,
    status: &'a std::sync::Arc<Value>,
}
impl<'a> Launch<'a> {
    pub(super) fn new(
        batch: &'a burn::Batch,
        c: &RefillCandidate,
        runtime: &'a SlotRefillRuntime,
        status: &'a std::sync::Arc<Value>,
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

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Phase {
    Reserve,
    BeforeWrite,
}

pub(crate) type Gate<'a> = &'a mut dyn FnMut(Phase) -> Result<(), crate::runner::ServiceError>;

pub(crate) trait PeerLaunch {
    /// Reserve after placement but before dialing, then revalidate on the connected socket.
    fn start(
        &self,
        b: &WorkloadBalancer,
        svc: &SessionService,
        body: Value,
        reserve: Gate<'_>,
    ) -> Result<(), u16>;
}

impl PeerLaunch for Launch<'_> {
    fn start(
        &self,
        b: &WorkloadBalancer,
        svc: &SessionService,
        body: Value,
        reserve: Gate<'_>,
    ) -> Result<(), u16> {
        let snap = fw_http_proto::Snapshot {
            status: self.status,
            providers: &self.runtime.providers,
        };
        let id = body["id"].as_str().ok_or(400u16)?;
        let parent = body["parent_thread_id"].as_str().ok_or(400u16)?;
        let provider = body["provider"].as_str().ok_or(400u16)?;
        crate::http::portable::start_refill(
            &body,
            svc,
            &snap,
            &self.runtime.store,
            b,
            self.runtime.telemetry.as_deref(),
            self.runtime.pr_snapshot.clone(),
            self.node,
            reserve,
        )
        .map_err(|response| response.status)?;
        self.runtime.peers.track(id, self.node, parent, provider);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT as TIMEOUT;

    fn running() -> Running {
        Running {
            node: "linked.example.org".into(),
            parent: "parent".into(),
            confirmed: Instant::now(),
            finished: None,
            provider: "codex".into(),
        }
    }

    #[test]
    fn w18_peer_attribution_dirty_until_a_newer_observation_after_the_last_run() {
        use chrono::{Duration, Utc};
        let root = crate::storage::tests::TempDir::new("peer-attribution");
        let mut pending = Pending::default();
        pending.track("one", "linked", "parent", "openai");
        pending.track("two", "linked", "parent", "codex");
        assert_eq!(pending.active(), ["codex", "codex"]);
        assert!(pending.dirty("codex"));
        assert!(!pending.dirty("claude"));
        let future = Utc::now() + Duration::hours(1);
        pending.acknowledge_baseline("codex", future);
        assert!(pending.dirty("codex"));
        pending.runs.get_mut().get_mut("one").unwrap().finished = Some(PeerEnd::State(DelegateState::Completed));
        pending.runs.get_mut().get_mut("two").unwrap().finished = Some(PeerEnd::Lost);
        let before = Utc::now();
        pending.refresh(root.path(), None, None).unwrap();
        assert_eq!(pending.len(), 0);
        let settled = pending.dirty.borrow()["codex"];
        assert!(settled >= before);
        for stamp in [before, settled] {
            pending.acknowledge_baseline("codex", stamp);
            assert!(pending.dirty("codex"));
        }
        pending.track("three", "linked", "parent", "anthropic");
        pending.acknowledge_baseline("codex", settled + Duration::milliseconds(1));
        assert!(!pending.dirty("codex"));
        assert!(pending.dirty("claude"));
        assert_eq!(pending.active(), ["claude"]);
    }

    #[test]
    fn a_peer_run_that_keeps_answering_has_no_time_limit() {
        let mut run = running();
        let mut now = run.confirmed;
        for _ in 0..5 {
            now += TIMEOUT;
            assert!(run.settle(Seen::Alive, now).is_none());
        }
        // Silence counts from the last answer, not from the start.
        assert!(run.settle(Seen::Unknown, now + TIMEOUT / 2).is_none());
        assert!(matches!(run.settle(Seen::Unknown, now + TIMEOUT), Some(PeerEnd::Lost)));
        for state in [DelegateState::Completed, DelegateState::Blocked, DelegateState::Continued, DelegateState::Failed] {
            assert!(matches!(running().settle(Seen::Ended(state), now),
                Some(PeerEnd::State(s)) if s == state));
        }
    }

    #[test]
    fn slot_refill_peer_hosts_classifies_demand_consistently_with_delegate_placement() {
        use crate::auto_policy::{AutoDelegateMode, AutoPolicy, AutoPolicyStore, PeerRole};
        let root = crate::storage::tests::TempDir::new("slot-refill-peer-demand");
        let store = AutoPolicyStore::new(root.path());
        let mut policy = AutoPolicy {
            auto_delegate_mode: AutoDelegateMode::FullFleet,
            auto_adjust_capabilities: false,
            ..Default::default()
        };
        policy
            .peer_roles
            .insert("linked.example.org".into(), PeerRole::FullWorker);
        store
            .replace(serde_json::from_value(json!(policy)).unwrap(), 1)
            .unwrap();

        // `simulated_link` populates `linked.example.org` with `active_heavy_jobs: 1`.
        // Setting `max_heavy_jobs: 1` saturates heavy slots (`1/1`) while allowing EF1 reviews.
        let balancer = WorkloadBalancer::new(root.path().to_path_buf());
        balancer.simulated_link();
        balancer
            .patch_policy(crate::workload_balancer::BalancePolicyPatch {
                max_heavy_jobs: Some(1),
                ..Default::default()
            })
            .unwrap();

        let toggles = ToggleState::default();
        let now = chrono::Utc::now();
        let status = crate::dispatch_eval::usage::catch_up_burn_tests::raw_snapshot(now, 20.0);
        let snap: SlotSnapshot = serde_json::from_value(json!({
            "active_slots_per_pool": {"local": 0},
            "active_slots_per_host": {"local": 0},
            "active_heavy_local": 1,
            "current_ram_pct": 30,
            "active_conflict_keys": [],
            "provider_gates": {"codex": "allow"},
            "burn_mode_providers": []
        }))
        .unwrap();

        let check = |task_id: &str, prompt: &str, is_heavy_local: bool| {
            let mut routes = Routes::new(root.path(), &toggles, &status, None);
            let provider = routes
                .select(
                    task_id,
                    prompt,
                    String::new(),
                    Default::default(),
                    &snap,
                    fw_core::elastic_pools::RefillMode::Always,
                )
                .expect("route selected");
            let mut candidates = [RefillCandidate {
                task_id: task_id.into(),
                priority: 4,
                required_pool: LOCAL_POOL.into(),
                provider: provider.clone(),
                is_heavy_local,
                remote_eligible: true,
                conflict_key: None,
            }];
            let found = hosts(Some(&balancer), &toggles, &mut candidates, &store, &routes);
            (candidates[0].remote_eligible, found.contains_key(&provider))
        };

        assert_eq!(
            check("ro-review", "[portable read-only] Review API layout", false),
            (true, true)
        );
        assert_eq!(
            check(
                "ro-test",
                "[portable read-only] Review and run cargo test across daemon",
                false
            ),
            (false, false)
        );
        assert_eq!(
            check(
                "ro-clippy",
                "[portable read-only] Review and run cargo clippy across daemon",
                false
            ),
            (false, false)
        );
        assert_eq!(
            check("heavy-local", "[portable read-only] Review API layout", true),
            (false, false)
        );
    }
}
