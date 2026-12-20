use super::*;
use crate::{
    live_routes::LiveServices,
    t3_chat::transfer,
    toggles::{FleetCapability, FleetSharingConfig, ToggleStore},
    workload_balancer::WorkloadBalancer,
};
use serde_json::{Value, json};
use std::{sync::Weak, time::Duration};

const NO_LINK: &str = "t3_link_unavailable";
const NO_T3: &str = "t3_unavailable";

fn local(live: &LiveServices) -> Result<String> {
    let peers = live.fleet_peers.as_ref().ok_or(NO_LINK)?.list_peers();
    let mut nodes = peers.iter().filter(|p| p.is_self);
    let node = nodes.next().ok_or(NO_LINK)?;
    let name = node
        .dns_name
        .as_ref()
        .or(node.dns.as_ref())
        .ok_or(NO_LINK)?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    (nodes.next().is_none() && host(&name))
        .then_some(name)
        .ok_or(NO_LINK)
}

fn root(live: &LiveServices) -> Result<&Path> {
    live.daemon_dir.as_deref().ok_or(UNAVAILABLE)
}

fn linked(b: &WorkloadBalancer, root: &Path, name: &str, healthy: bool) -> bool {
    host(name)
        && b.transfer_link(name, healthy).is_some_and(|e| {
            FleetSharingConfig::from_store(Some(&ToggleStore::new(root)))
                .effective(&[name, &e.ip], FleetCapability::Services)
        })
}

pub(crate) fn view(live: &LiveServices) -> Result<Value> {
    let node = local(live)?;
    let rows = load(root(live)?)?;
    let threads = live.bridge_userdata.as_deref().and_then(transfer::discover);
    Ok(json!({"local_node":node,"checkpoints":rows,"threads":threads}))
}

pub(crate) fn receive(
    live: &LiveServices,
    b: &WorkloadBalancer,
    sender: &str,
    record: Record,
) -> Result<()> {
    let node = local(live)?;
    let root = root(live)?;
    let endpoint = b.transfer_link(sender, false).ok_or(NO_LINK)?;
    let peers = live.fleet_peers.as_ref().ok_or(NO_LINK)?.list_peers();
    let mut matches = peers
        .iter()
        .filter(|p| p.tailscale_ips.contains(&endpoint.ip));
    let peer = matches.next().ok_or(NO_LINK)?;
    if peer.is_self
        || matches.next().is_some()
        || peer
            .dns_name
            .as_deref()
            .is_none_or(|dns| !dns.trim_end_matches('.').eq_ignore_ascii_case(sender))
        || !linked(b, root, sender, false)
    {
        return Err(NO_LINK);
    }
    update(root, |rows| accept(rows, &node, sender, record))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Action {
    source_thread_id: String,
    source_node: String,
    epoch: u64,
    standby: Option<String>,
    auto_failover: Option<bool>,
    project_id: Option<String>,
}

pub(crate) fn action(
    live: &LiveServices,
    b: &WorkloadBalancer,
    scope: &str,
    a: Action,
) -> Result<Value> {
    let node = local(live)?;
    let root = root(live)?;
    let dir = live.bridge_userdata.as_deref().ok_or(NO_T3)?;
    let id = &a.source_thread_id;
    if scope == "scope=t3_mirror" {
        let standby = a.standby.ok_or(INVALID)?;
        if node != a.source_node
            || a.epoch != 0
            || standby == node
            || !linked(b, root, &standby, true)
        {
            return Err(NO_LINK);
        }
        let checkpoint = transfer::checkpoint(dir, &node, id).ok_or(INVALID)?;
        let record = Record {
            checkpoint,
            standby,
            originated_here: true,
            stopping: false,
            pending_project: None,
        };
        update(root, |rows| {
            if rows.iter().any(|r| r.checkpoint.source_thread_id == *id) {
                return Err(STALE);
            }
            rows.push(record.clone());
            Ok(())
        })?;
        push(b, root, &record);
        return Ok(json!({"mirroring":true}));
    }
    let mut rows = load(root)?;
    let r = find(&mut rows, &a.source_node, id, a.epoch)?;
    let source = &a.source_node;
    let peer = if node == *source { &r.standby } else { source };
    if r.originated_here != (node == *source)
        || (node != *source && node != r.standby)
        || !linked(b, root, peer, false)
    {
        return Err(NO_LINK);
    }
    match scope {
        "scope=t3_auto" => {
            let enabled = a.auto_failover.ok_or(INVALID)?;
            update(root, |rows| {
                let r = find(rows, source, id, a.epoch)?;
                if r.released() && node == *source
                    || r.stopping
                    || r.checkpoint.resumed_thread_id.is_some()
                {
                    return Err(STALE);
                }
                r.checkpoint.auto_failover = enabled;
                Ok(())
            })?;
            Ok(json!({"auto_failover":enabled}))
        }
        "scope=t3_drain" if node == *source && !r.released() => {
            drain(live, b, r, false)?;
            Ok(json!({"draining":true}))
        }
        "scope=t3_resume" if node == r.standby => {
            let resumed = takeover(live, b, r, a.project_id.as_deref(), false)?;
            Ok(json!({"resumed_thread_id":resumed}))
        }
        _ => Err(INVALID),
    }
}

fn takeover(
    live: &LiveServices,
    b: &WorkloadBalancer,
    r: &Record,
    explicit: Option<&str>,
    auto: bool,
) -> Result<String> {
    let root = root(live)?;
    let c = &r.checkpoint;
    if !r.released()
        || c.resumed_thread_id.is_some()
        || !linked(b, root, &c.source_node, false)
        || local(live)? != r.standby
    {
        return Err("t3_resume_fenced");
    }
    let dir = live.bridge_userdata.as_deref().ok_or(NO_T3)?;
    let project = transfer::project(
        dir,
        &c.repo_remote_url,
        explicit.or(r.pending_project.as_deref()),
    )
    .ok_or("t3_project_required")?;
    resume(root, r, &project, auto, |checkpoint, key| {
        transfer::launch(live, &project, checkpoint, key)
    })
}

fn drain(live: &LiveServices, b: &WorkloadBalancer, r: &Record, auto: bool) -> Result<()> {
    let root = root(live)?;
    let c = &r.checkpoint;
    if !linked(b, root, &r.standby, true)
        || r.released()
        || (auto && !c.auto_failover && !r.stopping)
    {
        return Err(NO_LINK);
    }
    if !r.stopping {
        let dir = live.bridge_userdata.as_deref().ok_or(NO_T3)?;
        let mut last =
            transfer::checkpoint(dir, &c.source_node, &c.source_thread_id).ok_or(INVALID)?;
        last.auto_failover = c.auto_failover;
        last.epoch = c.epoch;
        update(root, |rows| {
            let current = find(rows, &c.source_node, &c.source_thread_id, c.epoch)?;
            if current != r {
                return Err(STALE);
            }
            current.checkpoint = last;
            current.stopping = true;
            Ok(())
        })?;
    }
    transfer::stop(live, &c.source_thread_id).ok_or("t3_stop_unconfirmed")?;
    let release = update(root, |rows| {
        let current = find(rows, &c.source_node, &c.source_thread_id, c.epoch)?;
        if !current.stopping {
            return Err(STALE);
        }
        current.stopping = false;
        current.checkpoint.tombstone_target_node = Some(current.standby.clone());
        current.checkpoint.epoch = c.next()?;
        current.checkpoint.updated_at_secs = chrono::Utc::now().timestamp();
        Ok(current.clone())
    })?;
    push(b, root, &release);
    Ok(())
}

fn push(b: &WorkloadBalancer, root: &Path, r: &Record) {
    let name = if r.checkpoint.resumed_thread_id.is_some() {
        &r.checkpoint.source_node
    } else {
        &r.standby
    };
    if !linked(b, root, name, true) {
        return;
    }
    let Some(endpoint) = b.transfer_link(name, true) else {
        return;
    };
    let store = ToggleStore::new(root);
    let _ = crate::tailnet_dispatch::request(
        &store,
        &endpoint,
        "/v1/peers?scope=t3_checkpoints",
        Some(r),
        || (b.transfer_link(name, true).as_ref() == Some(&endpoint)).then_some(()),
    );
}

fn refresh(live: &LiveServices, r: &Record) -> Result<Record> {
    let c = &r.checkpoint;
    let dir = live.bridge_userdata.as_deref().ok_or(NO_T3)?;
    let mut next = transfer::checkpoint(dir, &c.source_node, &c.source_thread_id).ok_or(INVALID)?;
    next.auto_failover = c.auto_failover;
    next.epoch = c.epoch;
    next.updated_at_secs = c.updated_at_secs;
    if next == *c {
        return Ok(r.clone());
    }
    next.epoch = c.next()?;
    next.updated_at_secs = chrono::Utc::now().timestamp();
    update(root(live)?, |rows| {
        let current = find(rows, &c.source_node, &c.source_thread_id, c.epoch)?;
        if current != r {
            return Err(STALE);
        }
        current.checkpoint = next;
        Ok(current.clone())
    })
}

fn tick(live: &LiveServices, b: &WorkloadBalancer, shutdown: bool) -> Result<()> {
    let root = root(live)?;
    let rows = load(root)?;
    if rows.is_empty() {
        return Ok(());
    }
    let node = local(live)?;
    b.refresh_links();
    for r in rows {
        let c = &r.checkpoint;
        if r.originated_here && node == c.source_node {
            if r.released() {
                // Recheck the actual projection on wake, including after unlink.
                if transfer::stop(live, &c.source_thread_id).is_some()
                    && c.resumed_thread_id.is_none()
                {
                    push(b, root, &r);
                }
            } else if r.stopping || (shutdown && c.auto_failover) {
                let _ = drain(live, b, &r, true);
            } else if !shutdown
                && linked(b, root, &r.standby, true)
                && let Ok(updated) = refresh(live, &r)
            {
                push(b, root, &updated);
            }
        } else if !shutdown && !r.originated_here && node == r.standby && r.released() {
            if c.resumed_thread_id.is_some() {
                push(b, root, &r);
            } else if c.auto_failover && r.pending_project.is_none() {
                let _ = takeover(live, b, &r, None, true);
            }
        }
    }
    Ok(())
}

pub(crate) fn shutdown(live: &LiveServices, b: &WorkloadBalancer) {
    let _ = tick(live, b, true);
}

pub(crate) fn start(weak: Weak<WorkloadBalancer>, live: LiveServices) {
    if live.bridge_userdata.is_none() || live.daemon_dir.is_none() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("fw-t3-checkpoints".into())
        .spawn(move || {
            while let Some(b) = weak.upgrade() {
                let _ = tick(&live, &b, false);
                drop(b);
                std::thread::sleep(Duration::from_secs(15));
            }
        });
}
