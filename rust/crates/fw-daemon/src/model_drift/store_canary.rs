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

impl ModelDriftStore {
    pub(super) fn run_canary(
        &self,
        key: &str,
        probe: &CanaryProbe,
        now_ms: i64,
        report: &mut OutcomeReport,
    ) -> Result<(), DriftError> {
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
        let _g = self.guard()?;
        let mut file = self.load_unlocked()?;
        file.canary_tokens_spent_total = file
            .canary_tokens_spent_total
            .saturating_add(u64::from(tokens));
        let cfg = file.config.clone();
        let mut transition = None;
        if result == CanaryResult::Unconfigured
            && let Some(b) = file
                .canary_budgets
                .get_mut(&budget_key(&probe.provider, &probe.model))
        {
            b.release();
        }
        if let Some(entry) = file.models.get_mut(key) {
            entry.canary.settle(result, tokens, fail_code);
            let assessment = entry.telemetry.assess();
            let throttling = assessment
                .server_error_rate
                .is_some_and(|e| e >= cfg.throttled_enter_error_rate);
            match result {
                CanaryResult::Pass => {
                    entry.canary_failed = false;
                    if !throttling {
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
        report.canary = CanaryReport {
            ran: true,
            skipped: None,
            result: Some(result),
            fail_code: fail_code.map(str::to_owned),
            tokens_used: tokens,
        };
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
) -> Result<CanaryProbe, CanarySkip> {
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
    budget.reserve(now_ms);
    Ok(probe)
}
