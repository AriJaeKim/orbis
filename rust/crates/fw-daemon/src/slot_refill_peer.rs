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
    /// The refill run, then every fresh run its work was handed to. The last one is followed.
    chain: Vec<String>,
    /// When the peer last proved that the work is alive.
    confirmed: Instant,
    provider: String,
    started_at: chrono::DateTime<chrono::Utc>,
}

/// One reading of a peer run, already checked against its link.
enum Seen {
    Alive,
    /// The peer cannot be reached, or its answer proves nothing about this run.
    Unknown,
    HandedTo(String),
    Ended(DelegateState),
}

impl Running {
    fn current(&self) -> &str {
        self.chain.last().map_or("", String::as_str)
    }

    fn read(&self, b: Option<&WorkloadBalancer>, id: &str) -> (Seen, Value) {
        let Some((b, row)) = b.and_then(|b| Some((b, b.remote_status(&self.node, self.current()).ok()?)))
        else {
            return (Seen::Unknown, Value::Null);
        };
        // The peer derives the parent of every run in the chain from the first one.
        if !b.matches_parent(&self.node, id, &self.parent, row["parent_thread_id"].as_str()) {
            return (Seen::Unknown, Value::Null);
        }
        let seen = match serde_json::from_value(row["state"].clone()) {
            Ok(DelegateState::Continued) => self
                .successor(&row, &b.peer_delegates())
                .map_or(Seen::Unknown, Seen::HandedTo),
            Ok(state) if state.is_terminal() => Seen::Ended(state),
            Ok(_) => Seen::Alive,
            Err(_) => Seen::Unknown,
        };
        (seen, row)
    }

    /// The newest run on the same peer and parent that was not followed before.
    fn successor(&self, row: &Value, agents: &[Value]) -> Option<String> {
        agents
            .iter()
            .filter(|a| {
                a["target_node"] == self.node.as_str()
                    && a["parent_thread_id"] == row["parent_thread_id"]
                    && a["remote_id"]
                        .as_str()
                        .is_some_and(|id| !self.chain.iter().any(|old| old == id))
            })
            .max_by_key(|a| {
                a["updated_at"]
                    .as_str()
                    .and_then(|at| at.parse::<chrono::DateTime<chrono::Utc>>().ok())
            })
            .and_then(|a| a["remote_id"].as_str())
            .map(str::to_owned)
    }

    /// `None` while the run may still be working. A run has no time limit as long as its peer
    /// answers. Only silence for the whole timeout makes the outcome unknown.
    fn settle(&mut self, seen: Seen, now: Instant) -> Option<PeerEnd> {
        match seen {
            Seen::Ended(state) => return Some(PeerEnd::State(state)),
            Seen::Alive => self.confirmed = now,
            Seen::HandedTo(next) => {
                self.chain.push(next);
                self.confirmed = now;
            }
            Seen::Unknown => {
                return (now.saturating_duration_since(self.confirmed)
                    >= crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT)
                    .then_some(PeerEnd::Lost);
            }
        }
        None
    }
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
        for (id, run) in self.0.get_mut().iter_mut() {
            let (seen, row) = run.read(b, id);
            let finished = match run.settle(seen, Instant::now()) {
                Some(PeerEnd::State(state)) => {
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
                    Some(if saved { PeerEnd::State(state) } else { PeerEnd::Lost })
                }
                lost_or_running => lost_or_running,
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
    /// `reserve` must run after every check that can refuse, just before the peer is called.
    fn start(
        &self,
        b: &WorkloadBalancer,
        svc: &SessionService,
        body: Value,
        reserve: crate::runner::LaunchReservation<'_>,
    ) -> Result<(), crate::runner::ServiceError>;
}

impl PeerLaunch for Launch<'_> {
    fn start(
        &self,
        b: &WorkloadBalancer,
        svc: &SessionService,
        body: Value,
        reserve: crate::runner::LaunchReservation<'_>,
    ) -> Result<(), crate::runner::ServiceError> {
        let snap = fw_http_proto::Snapshot {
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
            reserve,
        )
        .map_err(|_| denied())?;
        self.runtime.peers.0.borrow_mut().insert(
            id.into(),
            Running {
                node: self.node.into(),
                parent: parent.into(),
                chain: vec![id.into()],
                confirmed: Instant::now(),
                provider: routing::canonical_burn_provider(provider).into(),
                started_at: chrono::Utc::now(),
            },
        );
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
            chain: vec!["first".into()],
            confirmed: Instant::now(),
            provider: "codex".into(),
            started_at: chrono::Utc::now(),
        }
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
        for state in [DelegateState::Completed, DelegateState::Blocked, DelegateState::Failed] {
            assert!(matches!(running().settle(Seen::Ended(state), now),
                Some(PeerEnd::State(s)) if s == state));
        }
    }

    #[test]
    fn a_handed_over_peer_run_is_followed_and_never_goes_back() {
        let agent = |id: &str, node: &str, parent: &str, minute: u8| json!({
            "remote_id": id, "target_node": node, "parent_thread_id": parent,
            "updated_at": format!("2026-12-01T00:{minute:02}:00Z")});
        let node = "linked.example.org";
        let mut run = running();
        let row = agent("first", node, "hash", 1);
        let mut agents = vec![row.clone(), agent("x", node, "other", 9), agent("y", "other.example.org", "hash", 9)];
        assert_eq!(run.successor(&row, &agents), None);
        agents.push(agent("second", node, "hash", 2));
        let next = run.successor(&row, &agents).unwrap();
        assert_eq!(next, "second");
        assert!(run.settle(Seen::HandedTo(next), run.confirmed + TIMEOUT).is_none());
        assert_eq!(run.current(), "second");
        assert_eq!(run.successor(&row, &agents), None, "the first run is not a successor");
    }
}
