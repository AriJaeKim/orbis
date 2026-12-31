//! Durable replay budgets and per-route breakers for provider outages.
//!
//! Rows are read once at start and mirrored in memory, so a healthy turn never opens the database.
//! A database failure keeps this process working from memory and is reported in health.
mod store;

use crate::provider_outage_budget::{
    Admission, Breaker, Budget, MAX_OUTAGE_REPLAYS, breaker_admit, breaker_failed, charge,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError, atomic::{AtomicBool, Ordering}},
};
pub(crate) use store::maintain_store;
use store::{BudgetRow, Error, Store};

/// Finished budgets stay readable this long.
const BUDGET_RETENTION_MS: i64 = 24 * 60 * 60 * 1000;
/// Wait before asking again when other writers kept a breaker busy.
const CONTENDED_WAIT_MS: i64 = 5_000;

/// What a budget belongs to.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Owner<'a> {
    Thread(&'a str),
    Delegate(&'a str),
}

impl<'a> Owner<'a> {
    const fn parts(self) -> (&'static str, &'a str) {
        match self {
            Self::Thread(id) => ("thread", id),
            Self::Delegate(id) => ("delegate", id),
        }
    }
}

/// One failed run on one provider route.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Outage<'a> {
    pub(crate) scope_id: &'a str,
    pub(crate) owner: Owner<'a>,
    pub(crate) route: &'a str,
    pub(crate) retry_after_ms: Option<i64>,
    pub(crate) max_wait_ms: i64,
}

/// Recovery state for a thread or delegate. Unknown numbers are null, never zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct View {
    pub(crate) state: &'static str,
    pub(crate) attempts_used: Option<u32>,
    pub(crate) max_attempts: u32,
    pub(crate) next_attempt_at_ms: Option<i64>,
    pub(crate) parked: Option<bool>,
}

/// Result of claiming a held prompt for its replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Claim {
    Taken,
    /// Another daemon already took it.
    Gone,
    /// The saved copy could not be removed. Replaying now could repeat after a restart.
    Unavailable,
}

#[derive(Debug, Default)]
struct Memory {
    budgets: BTreeMap<String, BudgetRow>,
    breakers: BTreeMap<String, Breaker>,
    /// Threads whose held prompt is also on disk.
    held: BTreeSet<String>,
    /// Scopes whose persisted budget row could not be decoded. Always fail closed.
    corrupt: BTreeSet<String>,
}

#[derive(Debug)]
pub(crate) struct ProviderOutages {
    store: Store,
    /// Serializes updates. `memory` is never held across database work.
    updates: Mutex<()>,
    memory: Mutex<Memory>,
    degraded: AtomicBool,
    /// Earlier rows could not be read, so an absent row proves nothing.
    load_failed: bool,
    /// Wall clock in Unix milliseconds. Tests replace it with a faster one.
    pub(crate) clock: fn() -> i64,
}

pub(crate) fn route_key(provider: &str, model: &str) -> String {
    format!("{provider}|{model}")
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The budget that has given up more. A stale copy must never hand replays back.
fn stricter<'a>(one: Option<&'a Budget>, two: Option<&'a Budget>) -> Option<&'a Budget> {
    [one, two].into_iter().flatten().max_by_key(|budget| (budget.parked, budget.attempts_used))
}

impl ProviderOutages {
    /// Open the store and return the prompts still held on disk as thread id and payload.
    pub(crate) fn open(dir: &Path, now_ms: i64) -> (Self, Vec<(String, String)>) {
        let store = Store::new(dir);
        let loaded = store.load(now_ms.saturating_sub(BUDGET_RETENTION_MS));
        let store_failed = loaded.is_err();
        if store_failed {
            eprintln!("warning: provider outage store unavailable; recovery state is in memory only");
        }
        let loaded = loaded.unwrap_or_default();
        let load_failed = store_failed || loaded.skipped_budgets > 0;
        let held: BTreeSet<String> = loaded.held.iter().map(|(id, _)| id.clone()).collect();
        // Only held prompts continue after a restart. Other replays ended with the process.
        let stopped = |row: &BudgetRow| row.owner_kind != "thread" || !held.contains(&row.owner_id);
        let budgets = loaded.budgets.into_iter().map(|mut row| {
            if stopped(&row) {
                row.budget = row.budget.park();
            }
            (row.scope_id.clone(), row)
        }).collect();
        let memory = Memory {
            budgets,
            breakers: loaded.breakers.into_iter().collect(),
            held,
            corrupt: loaded.corrupt_scopes,
        };
        let outages = Self {
            store,
            updates: Mutex::default(),
            memory: Mutex::new(memory),
            degraded: AtomicBool::new(load_failed),
            load_failed,
            clock: || chrono::Utc::now().timestamp_millis(),
        };
        (outages, loaded.held)
    }

    pub(crate) fn now(&self) -> i64 {
        (self.clock)()
    }

    /// Recovery state is not reaching disk.
    pub(crate) fn degraded(&self) -> bool {
        self.degraded.load(Ordering::Relaxed)
    }

    fn note<T>(&self, result: Result<T, Error>) -> Result<T, Error> {
        match &result {
            Ok(_) if !self.load_failed => self.degraded.store(false, Ordering::Relaxed),
            Err(Error::Unavailable | Error::Corrupt) => self.degraded.store(true, Ordering::Relaxed),
            _ => {}
        }
        result
    }

    /// Charge one replay for an outage. Returns when it may start, or `None` when parked.
    pub(crate) fn failed(&self, outage: Outage<'_>, now_ms: i64) -> Option<i64> {
        let _updates = lock(&self.updates);
        self.fail_route(outage.route, now_ms);
        let known = {
            let memory = lock(&self.memory);
            if memory.corrupt.contains(outage.scope_id) {
                return None;
            }
            memory.budgets.get(outage.scope_id).cloned()
        };
        let (owner_kind, owner_id) = outage.owner.parts();
        let row = |budget| BudgetRow {
            scope_id: outage.scope_id.to_owned(),
            owner_kind: owner_kind.to_owned(),
            owner_id: owner_id.to_owned(),
            route: outage.route.to_owned(),
            budget,
            updated_at_ms: now_ms,
        };
        let next = |stored: Option<&Budget>| {
            let previous = stricter(stored, known.as_ref().map(|row| &row.budget));
            row(charge(previous, outage.scope_id, outage.retry_after_ms, outage.max_wait_ms, now_ms))
        };
        let saved = match self.note(self.store.update_budget(outage.scope_id, next)) {
            Ok(row) => row,
            // Another writer owns this budget. Replaying without a charge could exceed it.
            Err(Error::Contended) => {
                let mut row = next(None);
                row.budget = row.budget.park();
                row
            }
            // A corrupt persisted row must fail closed; never invent a fresh retry budget.
            Err(Error::Corrupt) => {
                let mut memory = lock(&self.memory);
                memory.budgets.remove(outage.scope_id);
                memory.corrupt.insert(outage.scope_id.to_owned());
                return None;
            }
            Err(Error::Unavailable) => next(None),
        };
        let next_attempt_at_ms = saved.budget.next_attempt_at_ms;
        let mut memory = lock(&self.memory);
        memory.budgets.retain(|_, row| {
            now_ms.saturating_sub(row.updated_at_ms) <= BUDGET_RETENTION_MS
        });
        memory.budgets.insert(outage.scope_id.to_owned(), saved);
        next_attempt_at_ms
    }

    fn fail_route(&self, route: &str, now_ms: i64) {
        let known = lock(&self.memory).breakers.get(route).cloned();
        let saved = self.note(
            self.store.update_breaker(route, |stored| Some(breaker_failed(stored, now_ms))),
        );
        let breaker = match saved {
            Ok(Some(breaker)) => breaker,
            Ok(None) | Err(_) => breaker_failed(known.as_ref(), now_ms),
        };
        lock(&self.memory).breakers.insert(route.to_owned(), breaker);
    }

    /// Decide whether the replay of `scope_id` may start now. `Allow` can hold the route's
    /// probe lease until [`Self::succeeded`], [`Self::failed`] or [`Self::release_probe`].
    /// A wait that would end after the budget's deadline parks the budget instead.
    pub(crate) fn admit(&self, route: &str, scope_id: &str, now_ms: i64) -> Admission {
        let _updates = lock(&self.updates);
        let (budget, known, corrupt) = {
            let memory = lock(&self.memory);
            (
                memory.budgets.get(scope_id).map(|row| row.budget.clone()),
                memory.breakers.get(route).cloned(),
                memory.corrupt.contains(scope_id),
            )
        };
        if corrupt {
            return Admission::Parked;
        }
        let Some(budget) = budget.filter(|b| !b.parked && now_ms <= b.deadline_at_ms) else {
            self.park_locked(scope_id, now_ms);
            return Admission::Parked;
        };
        let admission = match budget.next_attempt_at_ms.filter(|next| *next > now_ms) {
            Some(next) => Admission::Wait(next),
            None => self.admit_route_locked(route, known, now_ms),
        };
        if matches!(admission, Admission::Wait(at) if at > budget.deadline_at_ms) {
            self.park_locked(scope_id, now_ms);
            return Admission::Parked;
        }
        admission
    }

    /// The breaker's decision for a budget that is due.
    fn admit_route_locked(&self, route: &str, known: Option<Breaker>, now_ms: i64) -> Admission {
        if known.is_none() {
            return Admission::Allow;
        }
        let mut admission = Admission::Wait(now_ms.saturating_add(CONTENDED_WAIT_MS));
        let saved = self.note(self.store.update_breaker(route, |stored| {
            let (decision, probe) = breaker_admit(stored, now_ms);
            admission = decision;
            probe
        }));
        let breaker = match saved {
            Ok(breaker) => breaker,
            Err(Error::Contended | Error::Corrupt) => {
                return Admission::Wait(now_ms.saturating_add(CONTENDED_WAIT_MS));
            }
            Err(Error::Unavailable) => {
                let (decision, probe) = breaker_admit(known.as_ref(), now_ms);
                admission = decision;
                probe.or(known)
            }
        };
        let mut memory = lock(&self.memory);
        match breaker {
            Some(breaker) => memory.breakers.insert(route.to_owned(), breaker),
            None => memory.breakers.remove(route),
        };
        admission
    }

    /// The route answered: close its breaker and forget the owner's budgets.
    pub(crate) fn succeeded(&self, route: Option<&str>, owner: Option<Owner<'_>>) {
        if let Some(route) = route.filter(|route| lock(&self.memory).breakers.contains_key(*route)) {
            let _updates = lock(&self.updates);
            let _ = self.note(self.store.delete_breaker(route));
            lock(&self.memory).breakers.remove(route);
        }
        if let Some(owner) = owner {
            self.clear_owner(owner);
        }
    }

    /// Give up on a budget. Its owner then shows as parked.
    pub(crate) fn park(&self, scope_id: &str, now_ms: i64) {
        let _updates = lock(&self.updates);
        self.park_locked(scope_id, now_ms);
    }

    fn park_locked(&self, scope_id: &str, now_ms: i64) {
        let Some(mut row) = lock(&self.memory).budgets.get(scope_id).cloned() else { return };
        row.updated_at_ms = now_ms;
        row.budget = row.budget.park();
        let _ = self.note(self.store.update_budget(scope_id, |_| row.clone()));
        lock(&self.memory).budgets.insert(scope_id.to_owned(), row);
    }

    /// Let another replay probe the route when this one ended without an answer from it.
    pub(crate) fn release_probe(&self, route: &str) {
        let probing =
            |breaker: Option<&Breaker>| breaker.is_some_and(|b| b.probe_until_ms.is_some());
        if !probing(lock(&self.memory).breakers.get(route)) {
            return;
        }
        let _updates = lock(&self.updates);
        let _ = self.note(self.store.update_breaker(route, |stored| {
            stored.filter(|b| b.probe_until_ms.is_some())
                .map(|b| Breaker { probe_until_ms: None, ..b.clone() })
        }));
        if let Some(breaker) = lock(&self.memory).breakers.get_mut(route) {
            breaker.probe_until_ms = None;
        }
    }

    pub(crate) fn clear_owner(&self, owner: Owner<'_>) {
        let (kind, id) = owner.parts();
        let owned = |row: &BudgetRow| row.owner_kind == kind && row.owner_id == id;
        // A budget that is being saved right now must be seen, so wait for the writer first.
        let _updates = lock(&self.updates);
        if !lock(&self.memory).budgets.values().any(owned) {
            return;
        }
        let _ = self.note(self.store.delete_budgets(kind, id));
        lock(&self.memory).budgets.retain(|_, row| !owned(row));
    }

    pub(crate) fn view(&self, owner: Owner<'_>, now_ms: i64) -> Option<View> {
        let (kind, id) = owner.parts();
        let memory = lock(&self.memory);
        let row = memory
            .budgets
            .values()
            .filter(|row| row.owner_kind == kind && row.owner_id == id)
            .max_by_key(|row| row.updated_at_ms);
        let Some(BudgetRow { budget, .. }) = row else {
            return (self.load_failed || !memory.corrupt.is_empty()).then_some(View {
                state: "unknown",
                attempts_used: None,
                max_attempts: MAX_OUTAGE_REPLAYS,
                next_attempt_at_ms: None,
                parked: None,
            });
        };
        let waiting = budget.next_attempt_at_ms.is_some_and(|next| next > now_ms);
        Some(View {
            state: if budget.parked { "parked" } else if waiting { "waiting" } else { "retrying" },
            attempts_used: Some(budget.attempts_used),
            max_attempts: MAX_OUTAGE_REPLAYS,
            next_attempt_at_ms: budget.next_attempt_at_ms,
            parked: Some(budget.parked),
        })
    }

    /// Keep a held prompt across restarts. A failure leaves it held in memory only.
    pub(crate) fn save_held(&self, thread_id: &str, class: &str, payload: &str, due_at_ms: i64) {
        let _updates = lock(&self.updates);
        if self.note(self.store.save_held(thread_id, class, payload, due_at_ms)).is_ok() {
            lock(&self.memory).held.insert(thread_id.to_owned());
        }
    }

    /// Claim a held prompt. Call this before its replay starts.
    pub(crate) fn claim_held(&self, thread_id: &str) -> Claim {
        let _updates = lock(&self.updates);
        if !lock(&self.memory).held.contains(thread_id) {
            return Claim::Taken;
        }
        let Ok(removed) = self.note(self.store.delete_held(thread_id)) else {
            return Claim::Unavailable;
        };
        lock(&self.memory).held.remove(thread_id);
        if removed { Claim::Taken } else { Claim::Gone }
    }
}

#[cfg(test)]
mod tests;
