use super::*;

pub(crate) const ASTRA_MODEL: &str = "gpt-6.3-astra";
pub(crate) const TERRA_MODEL: &str = "gpt-6.1-terra";

pub(crate) fn select_tier(
    task_kind: TaskKind,
    effective_risk: RiskLevel,
    scope: ScopeSize,
) -> ModelTier {
    if effective_risk == RiskLevel::High || scope == ScopeSize::Large {
        ModelTier::Flagship
    } else if task_kind == TaskKind::Mechanical
        || (effective_risk == RiskLevel::Low && scope == ScopeSize::Small)
    {
        ModelTier::Lightweight
    } else {
        ModelTier::MidWeight
    }
}

/// Maps `(provider, tier)` to its approved `(model, effort)` pair.
/// Never returns any model in [`FORBIDDEN_MODELS`].
pub(crate) fn model_for(
    provider: ProviderKind,
    tier: ModelTier,
) -> Option<(&'static str, EffortLevel)> {
    let selected = match (tier, provider) {
        (ModelTier::Flagship, ProviderKind::Claude) => Some(("claude-opus-5-5", EffortLevel::High)),
        (ModelTier::Flagship, ProviderKind::Codex) => Some((ASTRA_MODEL, EffortLevel::High)),
        (ModelTier::Flagship, ProviderKind::Antigravity) => {
            Some(("gemini-4-neon", EffortLevel::High))
        }
        (ModelTier::Flagship, ProviderKind::Bonsai | ProviderKind::Qwen4) => None,

        (ModelTier::MidWeight, ProviderKind::Antigravity) => {
            Some(("gemini-4-neon", EffortLevel::Medium))
        }
        (ModelTier::MidWeight, ProviderKind::Codex) => Some(("gpt-6.2-sol", EffortLevel::Medium)),
        (ModelTier::MidWeight, ProviderKind::Claude) => {
            Some(("claude-sonnet-5-5", EffortLevel::Medium))
        }
        (ModelTier::MidWeight, ProviderKind::Bonsai | ProviderKind::Qwen4) => None,

        (ModelTier::Lightweight, ProviderKind::Qwen4) => Some((
            crate::native_harness::DEFAULT_QWEN4_LOCAL_MODEL,
            EffortLevel::Low,
        )),
        (ModelTier::Lightweight, ProviderKind::Bonsai) => {
            Some(("bonsai-2.5-27b", EffortLevel::Low))
        }
        (ModelTier::Lightweight, ProviderKind::Antigravity) => {
            Some(("gemini-helium", EffortLevel::Low))
        }
        (ModelTier::Lightweight, ProviderKind::Codex) => Some(("gpt-6-luna", EffortLevel::Low)),
        (ModelTier::Lightweight, ProviderKind::Claude) => {
            Some(("claude-haiku-5-5", EffortLevel::Low))
        }
    };
    debug_assert!(
        selected.is_none_or(|(m, _)| !FORBIDDEN_MODELS.contains(&m)),
        "forbidden model selected"
    );
    selected
}

pub(super) fn tier_tiebreak_rank(tier: ModelTier, provider: ProviderKind) -> usize {
    use ProviderKind::*;
    let order = match tier {
        ModelTier::Flagship => [Claude, Codex, Antigravity, Qwen4, Bonsai],
        ModelTier::MidWeight => [Antigravity, Codex, Claude, Qwen4, Bonsai],
        ModelTier::Lightweight => [Qwen4, Bonsai, Antigravity, Codex, Claude],
    };
    order
        .iter()
        .position(|&kind| kind == provider)
        .expect("complete provider order")
}

pub(super) fn worker_model(
    provider: ProviderKind,
    tier: ModelTier,
    req: &DispatchEvalRequest,
    rule: Option<&crate::auto_task_routing::AutoRoutingRule>,
    ml_isolation: bool,
) -> Option<(&'static str, EffortLevel)> {
    let (model, effort) = model_for(provider, tier)?;
    let model = if let Some((_, pinned)) = rule
        .and_then(|r| r.pinned_model())
        .filter(|(kind, _)| *kind == provider)
    {
        pinned
    } else if provider == ProviderKind::Codex && req.task_kind == TaskKind::Research {
        ASTRA_MODEL
    } else if provider == ProviderKind::Codex
        && tier == ModelTier::MidWeight
        && req.task_kind == TaskKind::Fix
    {
        TERRA_MODEL
    } else {
        model
    };
    let model = if ml_isolation {
        let approved = crate::runner::targets::ml_model(provider.as_str())?;
        if let Some((_, pin)) = rule
            .and_then(|r| r.pinned_model())
            .filter(|(kind, _)| *kind == provider)
        {
            if !crate::runner::targets::ml_target(provider.as_str(), pin) {
                return None;
            }
            pin
        } else {
            approved
        }
    } else {
        model
    };
    Some((model, rule.map_or(effort, |r| r.effort)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inferred_research_uses_astra_without_raising_effort() {
        let req = DispatchEvalRequest::inferred(crate::auto_policy::CATEGORY_RESEARCH_ANALYSIS, &[]);
        let choice = worker_model(ProviderKind::Codex, ModelTier::MidWeight, &req, None, false);
        assert_eq!(choice, Some((ASTRA_MODEL, EffortLevel::Medium)));
    }

    #[test]
    fn ml_isolation_allows_gemini_helium_pin_and_keeps_neon_default() {
        use crate::auto_task_routing::AutoRoutingRule;

        let mut req = DispatchEvalRequest::inferred(crate::auto_policy::CATEGORY_RESEARCH_ANALYSIS, &[]);
        req.touches_ml = Some(true);

        assert_eq!(
            worker_model(ProviderKind::Antigravity, ModelTier::Lightweight, &req, None, true),
            Some(("gemini-4-neon", EffortLevel::Low))
        );

        let rule = |id: &str, tier: &str, model: &str, effort: &str| -> AutoRoutingRule {
            serde_json::from_value(serde_json::json!({
                "id": id,
                "label": id,
                "match_keywords": [],
                "tier": tier,
                "model": model,
                "effort": effort,
                "enabled": true,
            }))
            .unwrap()
        };

        let helium_rule = rule("ml-helium", "light", "gemini-helium", "low");
        assert_eq!(
            worker_model(
                ProviderKind::Antigravity,
                ModelTier::Lightweight,
                &req,
                Some(&helium_rule),
                true,
            ),
            Some(("gemini-helium", EffortLevel::Low))
        );

        let hydrogen_rule = rule("ml-hydrogen", "light", "gemini-4-hydrogen", "low");
        assert_eq!(
            worker_model(
                ProviderKind::Antigravity,
                ModelTier::Lightweight,
                &req,
                Some(&hydrogen_rule),
                true,
            ),
            None
        );

        let sol_rule = rule("ml-sol", "complex", "gpt-6.2-sol", "high");
        assert_eq!(
            worker_model(
                ProviderKind::Codex,
                ModelTier::Flagship,
                &req,
                Some(&sol_rule),
                true,
            ),
            None
        );
    }
}
