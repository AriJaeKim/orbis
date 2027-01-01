//! One pass of the mailbox worker, driven by the delivery ledger.
use super::{LiveServices, MessageEnvelope, Mutex, ThreadStore, WakeInbox, attempt, attempt_as};
use crate::{
    delivery_ledger::{Ledger, request_key},
    execution_journal::Owner,
    runtime::admission::{AdmissionGate, WorkKind},
    t3_chat::{self, DeliveryMode, Request, SendOutcome, TargetState},
};
use fw_contract::delivery::{DeliveryCode, DeliveryState};
use std::{collections::HashSet, path::Path, time::Duration};

/// Sends per pass, so a long queue cannot starve new arrivals.
const BATCH: usize = 8;
const MIN_WAIT_MS: i64 = 1_000;
const MAX_WAIT_MS: i64 = 30_000;
const DEAD_TARGET_WAIT_MS: i64 = 60_000;

pub(super) struct Context<'a> {
    pub inbox: &'a WakeInbox,
    pub profiles: &'a Mutex<ThreadStore>,
    pub live: &'a LiveServices,
    /// Closed while a restart drains.
    pub gate: &'a AdmissionGate,
}

impl Context<'_> {
    /// ESTOP pauses every pass. Messages stay queued and rows stay open.
    fn estopped(&self) -> bool {
        self.live.daemon_dir.as_deref().is_some_and(crate::estop::active)
    }
}

type Send<'a> = &'a mut dyn FnMut(
    &LiveServices,
    &str,
    Request<'_>,
    Vec<u8>,
    DeliveryMode,
    &dyn Fn(bool) -> bool,
) -> SendOutcome;

/// State one worker keeps between passes.
#[derive(Default)]
pub(super) struct Worker {
    owner: Option<Owner>,
    after: u64,
    /// Queued messages the ledger stopped or moved to a new request key. The
    /// fallback must not send these under their original key.
    settled: HashSet<String>,
}

/// Save the stop with the message, where the fallback finds it after a restart.
/// The next pass tries again if this fails.
fn mark_stopped(inbox: &WakeInbox, id: &str) {
    if let Err(err) = inbox.mark_delivery_stopped(id) {
        eprintln!("warning: stopped delivery could not be saved with its message: {err}");
    }
}

/// Scheduling outcome of one ledger pass.
enum LedgerWait {
    /// Successful queue read proved empty AND no delivery ledger exists on disk.
    /// Worker may park indefinitely until signaled by `dispatch()`.
    Park,
    /// Retry after `MAX_WAIT_MS` (ESTOP, mailbox unavailable, ledger error, or
    /// existing ledger with no immediate due row).
    RetryDefault,
    /// Next waiting ledger row is due at this epoch-ms timestamp.
    DueAt(i64),
}

impl Worker {
    pub(super) fn run(&mut self, ctx: &Context<'_>) -> Option<Duration> {
        let clock = || chrono::Utc::now().timestamp_millis();
        self.run_with(ctx, &clock, &mut t3_chat::mailbox_send)
    }

    fn run_with(
        &mut self,
        ctx: &Context<'_>,
        clock: &dyn Fn() -> i64,
        send: Send<'_>,
    ) -> Option<Duration> {
        if ctx.estopped() {
            return Some(Duration::from_millis(MAX_WAIT_MS.unsigned_abs()));
        }
        let wait = match self.ledger_pass(ctx, clock, send) {
            Ok(LedgerWait::Park) => return None,
            Ok(LedgerWait::DueAt(due)) => due.saturating_sub(clock()).clamp(MIN_WAIT_MS, MAX_WAIT_MS),
            Ok(LedgerWait::RetryDefault) => MAX_WAIT_MS,
            Err(err) => {
                eprintln!("warning: delivery ledger unavailable, using direct delivery: {err}");
                // A claim whose outcome was not recorded must look abandoned, so
                // that recovery checks its receipt before anything is sent again.
                self.owner = None;
                self.fallback(ctx, send);
                MAX_WAIT_MS
            }
        };
        Some(Duration::from_millis(wait.unsigned_abs()))
    }

    /// Delivery as it worked before the ledger. The send journal still prevents a
    /// second send under the same key.
    fn fallback(&mut self, ctx: &Context<'_>, send: Send<'_>) {
        for msg in ctx.inbox.pending_t3_deliveries(self.after) {
            if ctx.estopped() {
                break; // Keep the cursor before the paused delivery.
            }
            if self.settled.contains(&msg.id) {
                self.after = msg.seq;
                continue;
            }
            // A refused message stays queued and is retried on a later pass.
            let Ok(_permit) = ctx.gate.try_enter(WorkKind::Mailbox) else { break };
            let outcome = attempt(ctx.inbox, ctx.profiles, ctx.live, &msg, |live, id, key, input, mode, auth| {
                send(live, id, key.into(), input, mode, auth)
            });
            if outcome == Some(SendOutcome::Estopped) {
                break;
            }
            self.after = msg.seq;
        }
    }

    /// Returns when the next waiting row is due, or `Park` only when a verified
    /// queue read proved empty and no delivery ledger exists on disk.
    fn ledger_pass(
        &mut self,
        ctx: &Context<'_>,
        clock: &dyn Fn() -> i64,
        send: Send<'_>,
    ) -> Result<LedgerWait, Box<dyn std::error::Error>> {
        let root = ctx.live.daemon_dir.as_deref().ok_or("no state directory")?;
        let userdata = ctx.live.bridge_userdata.as_deref().ok_or("no T3 directory")?;
        let read_ms = clock();
        let Some(mut queued) = ctx.inbox.queued_t3_messages() else {
            return Ok(LedgerWait::RetryDefault);
        };
        if queued.is_empty() && Ledger::open_existing(root)?.is_none() {
            return Ok(LedgerWait::Park);
        }
        let mut ledger = Ledger::open(root)?;
        let owner = match self.owner.take() {
            Some(owner) => owner,
            None => Owner::new()?,
        };
        let me = self.owner.insert(owner).clone();
        ledger.recover(&me, clock())?;
        ledger.expire(clock())?;
        let ids: HashSet<&str> = queued.iter().map(|msg| msg.id.as_str()).collect();
        ledger.cancel_missing(&ids, read_ms, clock())?;
        self.settled.retain(|id| ids.contains(id.as_str()));
        drop(ids);
        // Start after the last message tried, so each gets a turn.
        let split = queued.partition_point(|msg| msg.seq <= self.after);
        queued.rotate_left(split);
        let mut sent = 0;
        for msg in &queued {
            if ctx.estopped() {
                return Ok(LedgerWait::DueAt(clock().saturating_add(MAX_WAIT_MS)));
            }
            if sent == BATCH {
                // The rest of the queue has not been checked yet.
                return Ok(LedgerWait::DueAt(clock()));
            }
            // Refused before the claim, so a drain never costs an attempt.
            let Ok(_permit) = ctx.gate.try_enter(WorkKind::Mailbox) else {
                return Ok(LedgerWait::DueAt(clock().saturating_add(MAX_WAIT_MS)));
            };
            if self.step(ctx, &mut ledger, &me, userdata, msg, clock, send)? {
                self.after = msg.seq;
                sent += 1;
            }
        }
        Ok(ledger
            .next_due_ms()?
            .map_or(LedgerWait::RetryDefault, LedgerWait::DueAt))
    }

    /// Handle one queued message. Returns whether a delivery was attempted.
    #[allow(
        clippy::too_many_arguments,
        reason = "tests inject the clock and sender next to the real delivery inputs"
    )]
    fn step(
        &mut self,
        ctx: &Context<'_>,
        ledger: &mut Ledger,
        me: &Owner,
        userdata: &Path,
        msg: &MessageEnvelope,
        clock: &dyn Fn() -> i64,
        send: Send<'_>,
    ) -> rusqlite::Result<bool> {
        let Some(thread) = msg.to.strip_prefix("t3:") else { return Ok(false) };
        let now = clock();
        let queued_ms = chrono::DateTime::parse_from_rfc3339(&msg.ts)
            .map_or(now, |ts| ts.timestamp_millis());
        let row = ledger.ensure(&msg.id, &msg.to, queued_ms, now)?;
        let record = &row.record;
        let waiting = matches!(record.state, DeliveryState::Pending | DeliveryState::RetryWait);
        if record.generation > 0 || !(waiting || record.state == DeliveryState::Attempting) {
            self.settled.insert(msg.id.clone());
        }
        let stopped = |state| {
            matches!(
                state,
                DeliveryState::DeadLetter | DeliveryState::Unconfirmed | DeliveryState::Cancelled
            )
        };
        if stopped(record.state) && !msg.delivery_stopped {
            mark_stopped(ctx.inbox, &msg.id);
        }
        if record.state == DeliveryState::Delivered {
            // The process stopped between recording the delivery and the mailbox.
            let _ = ctx.inbox.mark_delivered(&msg.id);
            return Ok(false);
        }
        if !waiting || record.next_attempt_ms.is_none_or(|due| due > now) {
            return Ok(false);
        }
        // Messages the operator sent go out even while a provider hold is active.
        if !msg.operator_originated {
            let provider = t3_chat::thread_provider(userdata, thread);
            if let Some(until) = ledger.held_until(&msg.to, provider.as_deref(), now)? {
                ledger.defer(&record.id, DeliveryCode::AuthHold, until, now)?;
                return Ok(false);
            }
        }
        if let Some((mut code, due)) = ledger.dead_target_recheck(&msg.to, now)? {
            let current = if due {
                t3_chat::target_state(userdata, thread)
            } else {
                TargetState::Unknown
            };
            if let TargetState::Gone(found) = current {
                code = found;
                ledger.record_dead_target(&msg.to, code, now)?;
            }
            if current == TargetState::Active {
                ledger.clear_dead_targets(Some(&msg.to), now)?;
            } else {
                ledger.defer(&record.id, code, now.saturating_add(DEAD_TARGET_WAIT_MS), now)?;
                return Ok(false);
            }
        }
        if !ledger.claim(&record.id, me, now)? {
            return Ok(false);
        }
        let key = request_key(&msg.id, record.generation);
        let outcome = attempt_as(
            ctx.inbox,
            ctx.profiles,
            ctx.live,
            msg,
            Request { key: &key, retry_only: row.probe },
            record.possible_duplicate,
            |live, id, request, input, mode, auth| send(live, id, request, input, mode, auth),
        )
        // The message left the queue during the pass. The next one closes the row.
        .unwrap_or(SendOutcome::NotAuthorized);
        if ledger.settle(&row, me, outcome, clock())?.is_some_and(stopped) {
            self.settled.insert(msg.id.clone());
            mark_stopped(ctx.inbox, &msg.id);
        }
        match outcome {
            SendOutcome::Delivered { .. } => {
                let _ = ctx.inbox.mark_delivered(&msg.id);
            }
            SendOutcome::TargetGone { code } => {
                ledger.record_dead_target(&msg.to, code, clock())?;
            }
            _ => {}
        }
        Ok(true)
    }
}

#[cfg(test)]
#[path = "pass_tests.rs"]
mod tests;
