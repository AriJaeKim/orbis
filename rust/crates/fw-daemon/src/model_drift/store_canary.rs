//! Canary planning and execution for [`ModelDriftStore`]: the slot is reserved
//! under the store lock, the runner runs outside it, and the result is settled
//! under the lock again.

use super::{
    CanaryReport, DriftConfig, DriftError, ModelDriftStore, ModelEntry, OutcomeReport,
    TransitionCause,
};
use crate::model_drift::canary::{CanaryError, CanaryProbe, CanaryResult, CanarySkip, grade};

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
        let _g = self.guard();
        let mut file = self.load_unlocked()?;
        file.canary_tokens_spent_total = file
            .canary_tokens_spent_total
            .saturating_add(u64::from(tokens));
        let cfg = file.config.clone();
        let mut transition = None;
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

/// Reserve a canary slot for an unhealthy model, or say why none runs.
pub(super) fn plan_canary(
    entry: &mut ModelEntry,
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
    entry.canary.gate(cfg, now_ms)?;
    let attempt = entry.canary.reserve(now_ms);
    Ok(CanaryProbe::new(
        &entry.provider,
        &entry.model,
        key,
        attempt,
    ))
}
