//! In-memory `t3` section of `GET /v1/peers`. The request thread never opens a file or a database:
//! it returns the last snapshot and, when that is old, starts one background refresh.
use super::{
    Message, Record, Result, load,
    runtime::{self, Action, local, root},
};
use crate::{live_routes::LiveServices, t3_chat::transfer, workload_balancer::WorkloadBalancer};
use serde_json::{Value, json};
use std::{
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// A poll starts a refresh once the snapshot is this old.
const POLL_REFRESH: Duration = Duration::from_secs(5);
/// With nobody polling, the checkpoint thread still rescans threads this often.
const IDLE_REFRESH: Duration = Duration::from_secs(60);
/// Scanning a large T3 database may use at most a tenth of one core.
const COST_FACTOR: u32 = 10;

#[derive(Default)]
struct State {
    /// `None` until the first load, and when the checkpoint store is unreadable.
    rows: Option<Vec<Record>>,
    node: Option<String>,
    threads: Option<Value>,
    scanned: Option<(Instant, Duration)>,
    /// Ticket of the scan that produced `threads`.
    published: u64,
}

#[derive(Default)]
pub(crate) struct ViewCache {
    state: Mutex<State>,
    // Held across load and publish so that an older file read never lands last.
    writer: Mutex<()>,
    refreshing: AtomicBool,
    /// Issued when a scan is requested, so an older request cannot publish last.
    scans: AtomicU64,
    /// Set once, when this daemon begins shutting down.
    pub(super) stopping: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ViewCache {
    /// Select only within the local dashboard's t3 section. Never change the cached snapshot.
    pub(crate) fn selected(
        query: Option<&str>,
        snapshot: impl FnOnce() -> Option<Value>,
    ) -> std::result::Result<Option<Value>, crate::http::Response> {
        use crate::http::schedule_dispatch::ReadView;
        let mode = ReadView::parse(query, &["local_node", "checkpoints", "threads"])?;
        Ok(snapshot().map(|mut value| {
            if matches!(mode, ReadView::Summary) {
                return json!({
                    "local_node":value["local_node"],
                    "checkpoint_count":value["checkpoints"].as_array().map(Vec::len),
                    "thread_count":value["threads"].as_array().map(Vec::len),
                });
            }
            mode.project(&mut value, &["local_node", "checkpoints"], &[]);
            value
        }))
    }

    /// Takeovers must not be submitted once this is set.
    pub(crate) fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    fn due(&self, max_age: Duration) -> bool {
        lock(&self.state).scanned.is_none_or(|(at, cost)| {
            at.elapsed() >= max_age.max(cost.saturating_mul(COST_FACTOR))
        })
    }

    fn begin_scan(&self) -> u64 {
        self.scans.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn publish_scan(&self, ticket: u64, threads: Option<Value>, cost: Duration) {
        let mut state = lock(&self.state);
        if ticket > state.published {
            state.published = ticket;
            state.threads = threads;
            state.scanned = Some((Instant::now(), cost));
        }
    }

    fn render(&self, has_links: bool) -> Option<Value> {
        let state = lock(&self.state);
        let rows: Vec<Value> = state
            .rows
            .as_ref()?
            .iter()
            .filter(|r| !r.dismissed)
            .map(|r| {
                let mut row = json!(r);
                if r.unacked {
                    row["acknowledged"] = false.into();
                }
                row
            })
            .collect();
        if !has_links && rows.is_empty() {
            return None;
        }
        let threads = state.threads.as_ref().filter(|_| has_links);
        Some(json!({"local_node":state.node.as_ref()?,"checkpoints":rows,"threads":threads}))
    }
}

/// Serve the snapshot. Unknown is null, exactly as before the first refresh completes.
pub(crate) fn view(live: &LiveServices, has_links: bool) -> Option<Value> {
    let cache = &live.t3_view;
    if live.daemon_dir.is_some()
        && cache.due(POLL_REFRESH)
        && !cache.refreshing.swap(true, Ordering::AcqRel)
    {
        let refresh = scheduled_refresh(live, has_links);
        let _ = std::thread::Builder::new()
            .name("fw-t3-view".into())
            .spawn(refresh);
    }
    cache.render(has_links)
}

struct Refreshing(LiveServices);
impl Drop for Refreshing {
    fn drop(&mut self) {
        self.0.t3_view.refreshing.store(false, Ordering::Release);
    }
}

/// The ticket is taken now, while `has_links` is current, not when the thread runs.
fn scheduled_refresh(live: &LiveServices, has_links: bool) -> impl FnOnce() + Send + 'static {
    let owned = live.clone();
    // A failed spawn drops the closure, and the guard with it.
    let guard = Refreshing(live.clone());
    let ticket = live.t3_view.begin_scan();
    move || {
        let _guard = guard;
        scan(&owned, has_links, ticket);
    }
}

/// Reload the cheap part, so that a mutation is visible to the caller's next read.
fn reload_rows(live: &LiveServices) {
    let cache = &live.t3_view;
    let _writer = lock(&cache.writer);
    let rows = root(live).and_then(load).ok();
    let node = local(live).ok();
    let mut state = lock(&cache.state);
    state.rows = rows;
    state.node = node;
}

/// Reload everything on the calling thread. Never call this from a GET handler.
pub(crate) fn reload(live: &LiveServices, has_links: bool) {
    scan(live, has_links, live.t3_view.begin_scan());
}

fn scan(live: &LiveServices, has_links: bool, ticket: u64) {
    reload_rows(live);
    let started = Instant::now();
    let threads = live
        .bridge_userdata
        .as_deref()
        .filter(|_| has_links)
        .and_then(transfer::discover);
    live.t3_view
        .publish_scan(ticket, threads.map(|threads| json!(threads)), started.elapsed());
}

/// Called by the checkpoint thread after each tick, which may itself have changed rows.
pub(super) fn keep_warm(live: &LiveServices, has_links: bool) {
    if live.t3_view.due(IDLE_REFRESH) {
        reload(live, has_links);
    } else {
        reload_rows(live);
    }
}

pub(crate) fn action(
    live: &LiveServices,
    b: &WorkloadBalancer,
    scope: &str,
    action: Action,
) -> Result<Value> {
    let result = runtime::action(live, b, scope, action);
    reload_rows(live);
    result
}

pub(crate) fn receive(
    live: &LiveServices,
    b: &WorkloadBalancer,
    sender: &str,
    message: Message,
) -> Result<()> {
    let result = runtime::receive(live, b, sender, message);
    reload_rows(live);
    result
}

#[test]
fn handoff_views_preserve_full_and_reject_invalid_queries() {
    let live = LiveServices::new();
    {
        let mut state = lock(&live.t3_view.state);
        state.node = Some("local".into());
        state.rows = Some(Vec::new());
        state.threads = Some(json!([{"title":"long thread title ".repeat(50)}]));
    }
    let get = |query| ViewCache::selected(query, || view(&live, true));
    let full = get(None).unwrap().unwrap();
    assert_eq!(full, json!({"local_node":"local","checkpoints":[],
        "threads":[{"title":"long thread title ".repeat(50)}]}));
    for query in ["compact=1", "summary=1", "fields=local_node"] {
        let selected = get(Some(query)).unwrap().unwrap();
        assert!(selected.to_string().len() < full.to_string().len());
        assert_eq!(selected["local_node"], "local");
        assert!(selected.get("threads").is_none());
    }
    assert_eq!(get(Some("summary=1")).unwrap().unwrap()["thread_count"], 1);
    assert_eq!(get(None).unwrap().unwrap(), full);
    for query in ["compact=yes", "summary=2", "fields=private", "fields=threads&scope=local"] {
        assert_eq!(get(Some(query)).unwrap_err().status, 400);
    }
}

#[cfg(test)]
mod tests;
