//! Canary planning and execution for [`ModelDriftStore`]: the slot is reserved
//! under the store lock, the runner runs outside it, and the result is settled
//! under the lock again.

use super::{
    CanaryReport, DriftConfig, DriftError, ModelDriftStore, ModelEntry, OutcomeReport,
    TransitionCause,
};
use super::{MAX_CANARY_BUDGETS, budget_key};
use crate::model_drift::canary::{
    CanaryBudget, CanaryError, CanaryProbe, CanaryResult, CanarySkip, grade,
};
use std::collections::BTreeMap;

pub(super) struct Reservation {
    probe: CanaryProbe,
    day_bucket: i64,
    attempt: u64,
}

impl ModelDriftStore {
    pub(super) fn run_canary(
        &self,
        key: &str,
        reservation: &Reservation,
        now_ms: i64,
        report: &mut OutcomeReport,
    ) -> Result<(), DriftError> {
        let probe = &reservation.probe;
        let (result, tokens, fail_code) = match self.runner.run(probe) {
            Ok(resp) => match grade(probe, &resp) {
                Ok(()) => (CanaryResult::Pass, resp.tokens_used, None),
                Err(code) => (CanaryResult::Fail, resp.tokens_used, Some(code)),
            },
            Err(CanaryError::Unconfigured) => {
                (CanaryResult::Unconfigured, 0, Some("runner_unconfigured"))
            }
            Err(CanaryError::Unavailable) => {
                (CanaryResult::Unavailable, 0, Some("provider_unavailable"))
            }
        };
        report.canary = CanaryReport {
            ran: true,
            skipped: None,
            result: Some(result),
            fail_code: fail_code.map(str::to_owned),
            tokens_used: tokens,
        };
        let _g = self.guard()?;
        let mut file = self.load_unlocked()?;
        if result == CanaryResult::Unconfigured {
            // A later attempt owns the cooldown and ledger, even within the same day.
            let key = budget_key(&probe.provider, &probe.model);
            let Some(budget) = file.canary_budgets.get_mut(&key) else {
                return Ok(());
            };
            if budget.day_bucket != reservation.day_bucket
                || budget.attempts_total != reservation.attempt
                || budget.last_attempt_ms != Some(now_ms)
            {
                return Ok(());
            }
            budget.release();
        }
        file.canary_tokens_spent_total = file
            .canary_tokens_spent_total
            .saturating_add(u64::from(tokens));
        let cfg = file.config.clone();
        let mut transition = None;
        if let Some(entry) = file.models.get_mut(key) {
            entry.canary.settle(result, tokens, fail_code);
            entry.canary.canary_id = Some(probe.nonce.clone());
            entry.canary.last_checked_at = Some(now_ms);
            let assessment = entry.telemetry.assess();
            match result {
                CanaryResult::Pass => {
                    entry.canary_failed = false;
                    if crate::model_drift::state::throttle_clear(&assessment, &cfg) {
                        transition = entry.tracker.apply_canary(true, &cfg, now_ms);
                    }
                }
                CanaryResult::Fail => {
                    entry.canary_failed = true;
                    transition = entry.tracker.apply_canary(false, &cfg, now_ms);
                }
                CanaryResult::Unconfigured | CanaryResult::Unavailable => {}
            }
            entry.refresh(&assessment);
            report.load_state = entry.tracker.state;
            report.health = entry.health;
            report.reasons.clone_from(&entry.reasons);
        }
        if let Some(t) = transition {
            file.push_history(now_ms, key, t, TransitionCause::Canary);
        }
        self.save_unlocked(&mut file, now_ms)?;
        Ok(())
    }
}

/// Reserve a canary slot on the shared `(provider, model)` budget for an
/// unhealthy model, or say why none runs. Fails closed when the budget map is
/// full of live entries or the bounded prompt leaves no output tokens.
pub(super) fn plan_canary(
    entry: &ModelEntry,
    budgets: &mut BTreeMap<String, CanaryBudget>,
    cfg: &DriftConfig,
    key: &str,
    now_ms: i64,
) -> Result<Reservation, CanarySkip> {
    if !cfg.canaries_enabled {
        return Err(CanarySkip::Disabled);
    }
    if !entry.tracker.state.is_unhealthy() {
        return Err(CanarySkip::Healthy);
    }
    let bkey = budget_key(&entry.provider, &entry.model);
    if !budgets.contains_key(&bkey) && budgets.len() >= MAX_CANARY_BUDGETS {
        return Err(CanarySkip::DailyCap);
    }
    let budget = budgets.entry(bkey).or_default();
    budget.gate(cfg, now_ms)?;
    let attempt = budget.attempts_total.saturating_add(1);
    let probe = CanaryProbe::new(&entry.provider, &entry.model, key, attempt)
        .ok_or(CanarySkip::TokenBudget)?;
    Ok(Reservation {
        probe,
        day_bucket: budget.day_bucket,
        attempt: budget.reserve(now_ms),
    })
}
