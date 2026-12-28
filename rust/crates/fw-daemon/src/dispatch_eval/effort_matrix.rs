use super::{EffortLevel as E, ProviderKind as P, *};
use crate::auto_task_routing::TaskTier as T;
use crate::model_catalog_routes::ModelCatalogProbe;
use crate::model_catalog_routes::ProviderDiscovery;

pub(crate) const MODELS: &[(P, &str)] = &[
    (P::Claude, "claude-opus-5-6"),
    (P::Claude, "claude-sonnet-5-6"),
    (P::Claude, "claude-haiku-5-5"),
    (P::Codex, ASTRA_MODEL),
    (P::Codex, "gpt-6.2-sol"),
    (P::Codex, TERRA_MODEL),
    (P::Codex, "gpt-6-luna"),
    (P::Antigravity, "gemini-helium"),
    (P::Antigravity, "gemini-4-neon"),
    (P::Antigravity, "gemini-4-carbon"),
    (P::Antigravity, "gemini-4-hydrogen"),
    // Legacy IDs are accepted only as explicit pins.
    (P::Claude, "claude-opus-5-5"),
    (P::Claude, "claude-sonnet-5-5"),
    (P::Claude, "claude-fable-5-2"),
    (P::Codex, "gpt-5.6-luna"),
    (P::Codex, "gpt-6-astra"),
    (P::Codex, "gpt-6.2-astra"),
    (P::Codex, "gpt-6.1-sol"),
    (P::Codex, "gpt-6-sol"),
];

pub(crate) fn target(id: &str, t: T) -> Option<E> {
    use E::*;
    Some(match (id, t) {
        (
            "gemini-4-hydrogen" | "claude-haiku-5-5" | "gpt-6-luna" | "gpt-5.6-luna",
            T::Complex | T::Deep | T::Critical,
        )
        | ("gemini-4-carbon" | TERRA_MODEL, T::Critical) => return None,
        ("gemini-helium", T::Light) => Medium,
        ("gemini-helium", T::Standard) => High,
        (_, T::Trivial | T::Light) => Low,
        (_, T::Standard) => Medium,
        (_, T::Deep | T::Complex) => High,
        (_, T::Critical) => Xhigh,
    })
}

pub(crate) fn explicit_gemini_effort(
    model: Option<&str>,
    effort: Option<String>,
    tier: T,
) -> Option<String> {
    let Some(id) = model else {
        return effort;
    };
    let base = id.rsplit('/').next()?.split(':').next()?;
    if base == "gemini-pro-orchestrator-neon" {
        return None;
    }
    if !base.starts_with("gemini-") {
        return effort;
    }
    let default = target(base, tier).map(|e| e.as_str());
    fw_core::direct_cli_runner::agy_effort(id, effort.as_deref().or(default)).map(str::to_owned)
}

fn clamp(wanted: E, values: &[String]) -> Option<E> {
    [E::Low, E::Medium, E::High, E::Xhigh, E::Max]
        .into_iter()
        .take_while(|&e| e != wanted)
        .chain([wanted])
        .filter(|e| values.iter().any(|v| v == e.as_str()))
        .last()
}

type Choice = (P, &'static str, E);
pub(super) struct Plan {
    choices: Vec<Choice>,
    ordered: bool,
}

const ML: &[&str] = &[
    ASTRA_MODEL,
    "gemini-helium",
    "claude-opus-5-6",
    "claude-sonnet-5-6",
    "gemini-4-neon",
];

impl Plan {
    pub fn new(
        req: &DispatchEvalRequest,
        tier: ModelTier,
        s: &TierSelection<'_>,
        ml: bool,
    ) -> Self {
        let probe = (!cfg!(test))
            .then(crate::model_catalog_routes::LocalProbe::from_env)
            .flatten();
        let discover = |p: P| {
            if let Some(probe) = &probe {
                return probe.discover(crate::model_registry::catalog_provider(p.as_str()), false);
            }
            #[cfg(test)]
            {
                fixture_catalog(p)
            }
            #[cfg(not(test))]
            {
                None
            }
        };
        Self::build(req, tier, s, ml, discover)
    }

    fn build(
        req: &DispatchEvalRequest,
        tier: ModelTier,
        s: &TierSelection<'_>,
        ml: bool,
        mut discover: impl FnMut(P) -> Option<ProviderDiscovery>,
    ) -> Self {
        let t = s.rule.map(|r| r.tier).unwrap_or(match tier {
            ModelTier::Lightweight => T::Light,
            ModelTier::MidWeight => T::Standard,
            ModelTier::Flagship => T::Deep,
        });
        let pin = s.rule.and_then(|r| r.pinned_model());
        let blind = req.task_kind == TaskKind::BlindReview;
        let pro =
            s.rule.is_some_and(|r| r.is_pro()) && pin.is_none() && !blind && !s.is_orchestrator;
        let ordered = pro || (ml && !blind && pin.is_none() && !s.is_orchestrator);
        let mut choices = Vec::new();
        let mut chain: Vec<_> = s
            .rule
            .filter(|_| pro)
            .into_iter()
            .flat_map(|r| r.chain())
            .collect();
        if ordered && ml && !pro {
            chain.extend_from_slice(ML);
        }
        for provider in P::ALL {
            let catalog = provider
                .has_weekly_quota()
                .then(|| discover(provider))
                .flatten();
            let mut add = |id: &'static str, wanted: E, manual: bool| {
                if ml && !crate::runner::targets::ml_target(provider.as_str(), id) {
                    return;
                }
                let effort = if let Some(c) = &catalog {
                    let Some(model) = c
                        .models
                        .iter()
                        .find(|m| m.id == id && (manual || !m.sundowned))
                    else {
                        return;
                    };
                    let Some(level) = clamp(wanted, &model.supported_effort_levels) else {
                        return;
                    };
                    level
                } else if provider.has_weekly_quota() {
                    return;
                } else {
                    wanted
                };
                if !choices
                    .iter()
                    .any(|&(p, m, _)| m == id || (!ordered && p == provider))
                {
                    choices.push((provider, id, effort));
                }
            };
            if ordered {
                for &name in &chain {
                    let Some(&(_, id)) = MODELS.iter().find(|&&(p, m)| p == provider && m == name)
                    else {
                        continue;
                    };
                    if legacy(id) {
                        continue;
                    }
                    if let Some(e) = target(id, t) {
                        add(
                            id,
                            if ml && id == "gemini-helium" {
                                E::High
                            } else {
                                e
                            },
                            false,
                        );
                    }
                }
                continue;
            }
            if blind {
                let id = match provider {
                    P::Antigravity => "gemini-4-neon",
                    P::Codex => ASTRA_MODEL,
                    P::Claude => "claude-opus-5-6",
                    _ => continue,
                };
                if let Some(e) = target(id, t) {
                    add(id, e, false);
                }
                continue;
            }
            if s.is_orchestrator && provider == P::Antigravity {
                add("gemini-4-neon", target("gemini-4-neon", t).unwrap(), false);
                continue;
            }
            if let Some((id, e)) = worker_model(provider, tier, req, s.rule, ml) {
                let manual = pin == Some((provider, id));
                if let Some(level) = target(id, t) {
                    let custom = s.rule.is_some_and(|r| r.effort != r.tier.default_effort());
                    add(id, if manual || custom { e } else { level }, manual);
                }
                if id == "gemini-helium" && !manual {
                    // Append Neon only when Helium was absent or could not meet the ceiling.
                    add("gemini-4-neon", target("gemini-4-neon", t).unwrap(), false);
                }
            }
        }
        if let Some((p, _)) = pin {
            choices.sort_by_key(|c| c.0 != p);
        }
        if ordered {
            choices.sort_by_key(|&(_, id, _)| chain.iter().position(|&v| v == id));
        }
        Self {
            choices,
            ordered: ordered || (ml && pin.is_some()),
        }
    }
    pub fn first(&self, p: P) -> Option<(&'static str, E)> {
        self.choices
            .iter()
            .find(|c| c.0 == p)
            .map(|&(_, id, e)| (id, e))
    }
    pub fn order(&self, ranked: &mut Vec<(String, RankedChoice)>) {
        if !self.ordered {
            return;
        }
        let eligible = std::mem::take(ranked);
        for &(provider, model, effort) in &self.choices {
            if let Some((_, choice)) = eligible.iter().find(|(_, c)| c.provider == provider) {
                ranked.push((
                    format!("{}:{model}", provider.as_str()),
                    RankedChoice {
                        model,
                        effort,
                        ..*choice
                    },
                ));
            }
        }
    }
}

fn legacy(id: &str) -> bool {
    matches!(
        id,
        "claude-opus-5-5"
            | "claude-sonnet-5-5"
            | "claude-fable-5-2"
            | "gpt-5.6-luna"
            | "gpt-6.2-astra"
            | "gpt-6.1-sol"
            | "gpt-6-astra"
            | "gpt-6-sol"
    )
}

#[cfg(test)]
fn fixture_catalog(p: P) -> Option<ProviderDiscovery> {
    let mut models: Vec<_> = MODELS
        .iter()
        .filter(|(provider, _)| *provider == p)
        .map(|&(_, id)| crate::model_catalog_routes::DiscoveredModel {
            id: id.into(),
            label: id.into(),
            sundowned: false,
            superseded_by: None,
            tier: None,
            supported_effort_levels: ["low", "medium", "high", "xhigh", "max"]
                .map(str::to_owned)
                .to_vec(),
            capabilities: Default::default(),
        })
        .collect();
    crate::model_catalog_routes::reconcile(&mut models);
    Some(ProviderDiscovery {
        models,
        fetched_at: super::tests::now(),
        live: false,
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::{healthy_meters, now, req};
    use super::*;
    use crate::auto_task_routing::{default_rules, ml_retry_rule, resolve_rule};
    use serde_json::json;

    #[test]
    fn five_tiers_and_sparse_capabilities() {
        let tiers = [T::Trivial, T::Light, T::Standard, T::Deep, T::Critical];
        assert_eq!(
            tiers.map(|t| target("gemini-helium", t)),
            [E::Low, E::Medium, E::High, E::High, E::Xhigh].map(Some)
        );
        for id in ["gemini-4-hydrogen", "claude-haiku-5-5", "gpt-6-luna"] {
            for t in [T::Deep, T::Complex, T::Critical] {
                assert_eq!(target(id, t), None);
            }
        }
        for id in ["gemini-4-carbon", TERRA_MODEL] {
            assert_eq!(target(id, T::Deep), Some(E::High));
            assert_eq!(target(id, T::Critical), None);
        }
        assert_eq!(
            clamp(E::High, &["medium".into(), "xhigh".into()]),
            Some(E::Medium)
        );
        assert_eq!(clamp(E::Low, &["medium".into()]), None);
        assert_eq!(clamp(E::High, &[]), None);
    }

    #[test]
    fn missing_model_falls_back_and_manual_pin_requires_served_model() {
        let request = req(TaskKind::Implementation, RiskLevel::Medium);
        let mut rules = default_rules();
        let rule = rules.iter_mut().find(|r| r.tier == T::Standard).unwrap();
        rule.model = "claude-sonnet-5-5".into();
        let s = TierSelection {
            rule: Some(rule),
            ..Default::default()
        };
        let plan = Plan::build(&request, ModelTier::MidWeight, &s, false, fixture_catalog);
        assert_eq!(
            plan.first(P::Claude),
            Some(("claude-sonnet-5-5", E::Medium))
        );
        let plan = Plan::build(&request, ModelTier::MidWeight, &s, false, |p| {
            let mut c = fixture_catalog(p)?;
            c.models.retain(|m| m.id == "gemini-4-neon");
            Some(c)
        });
        assert_eq!(plan.first(P::Claude), None);
        assert_eq!(
            plan.first(P::Antigravity),
            Some(("gemini-4-neon", E::Medium))
        );
    }

    #[test]
    fn priority_and_model_order_survive_quota_filtering_and_blind_review() {
        let mut rules = default_rules();
        for (priority, enabled, primary) in [
            (30, true, ASTRA_MODEL),
            (5, false, "gemini-4-neon"),
            (10, true, "claude-sonnet-5-6"),
        ] {
            rules.push(
                serde_json::from_value(json!({
                    "name":"Code","id":format!("p{priority}"),"enabled":enabled,"priority":priority,
                    "task_match":"rust|daemon","primary":primary,
                    "fallbacks":["claude-opus-5-5","gemini-helium",ASTRA_MODEL,"gemini-4-neon"]
                }))
                .unwrap(),
            );
        }
        let rule = resolve_rule(&rules, "rust", &[], false);
        assert_eq!(rule.id, "p10");
        let decide = |r: &DispatchEvalRequest, pct| {
            evaluate_for_tier(
                r,
                &healthy_meters(pct, 5., 25.),
                &json!({}),
                None,
                now(),
                TierSelection {
                    rule: Some(&rule),
                    ..Default::default()
                },
                |_| true,
            )
        };
        let r = req(TaskKind::Implementation, RiskLevel::Medium);
        let d = decide(&r, 60.);
        assert_eq!(d.model.as_deref(), Some("claude-sonnet-5-6"));
        assert_eq!(
            d.eligible_fallbacks
                .iter()
                .map(|m| m.model.as_str())
                .collect::<Vec<_>>(),
            ["gemini-helium", ASTRA_MODEL, "gemini-4-neon"]
        );
        let d = decide(&r, 85.);
        assert_eq!(d.model.as_deref(), Some("gemini-helium"));
        assert_eq!(d.effort, Some(E::High));
        let mut review = req(TaskKind::BlindReview, RiskLevel::High);
        review.reviewer_family = Some(P::Antigravity);
        review.author_provider = Some(P::Antigravity);
        assert!(!decide(&review, 5.).allowed);
        review.author_provider = Some(P::Claude);
        assert_eq!(decide(&review, 5.).model.as_deref(), Some("gemini-4-neon"));
    }

    #[test]
    fn ml_decline_keeps_only_three_approved_retries() {
        let r = req(TaskKind::Research, RiskLevel::Medium);
        let rule = ml_retry_rule(None);
        let plan = Plan::build(
            &r,
            ModelTier::MidWeight,
            &TierSelection {
                rule: Some(&rule),
                ..Default::default()
            },
            true,
            fixture_catalog,
        );
        assert_eq!(
            plan.choices,
            [
                (P::Codex, ASTRA_MODEL, E::Medium),
                (P::Antigravity, "gemini-helium", E::High),
                (P::Antigravity, "gemini-4-neon", E::Medium)
            ]
        );
    }
}
