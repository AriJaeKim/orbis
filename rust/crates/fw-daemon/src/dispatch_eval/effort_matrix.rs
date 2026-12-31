use super::{EffortLevel as E, ProviderKind as P, *};
use crate::auto_task_routing::TaskTier as T;
use crate::model_catalog_routes::ModelCatalogProbe;
use crate::model_catalog_routes::ProviderDiscovery;

use crate::ports::models::CATALOG;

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
    // An explicit suffix is part of the request. Only unsuffixed IDs need a tier default.
    let (cli_id, level) = crate::web_host_routes::agy_cli_target(id, effort.as_deref());
    if cli_id != id {
        return level.map(str::to_owned);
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

/// Current model for a stored legacy ID. Saved chains keep the ID the user wrote.
pub(crate) fn successor(id: &str) -> &str {
    match id {
        "claude-opus-5-5" => "claude-opus-5-6",
        "claude-sonnet-5-5" | "claude-fable-5-2" => "claude-sonnet-5-6",
        "gpt-6-astra" | "gpt-6.2-astra" => ASTRA_MODEL,
        "gpt-6-sol" | "gpt-6.1-sol" => "gpt-6.2-sol",
        "gpt-5.6-luna" => "gpt-6-luna",
        current => current,
    }
}

/// Effort at which `id` can run, or `None` when the provider does not serve it.
/// Without a discovery cache the static matrix decides. A model superseded only by a
/// generation missing from [`CATALOG`] stays eligible, because nothing here can replace it.
pub(super) fn served(
    catalog: Option<&ProviderDiscovery>,
    id: &str,
    wanted: E,
    manual: bool,
) -> Option<E> {
    let Some(catalog) = catalog else {
        return (manual || successor(id) == id).then_some(wanted);
    };
    let model = catalog
        .models
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(id))?;
    let replaceable = model
        .superseded_by
        .as_deref()
        .is_none_or(|next| CATALOG.iter().any(|m| m.id.eq_ignore_ascii_case(next)));
    if model.sundowned && replaceable && !manual {
        None
    } else if model.supported_effort_levels.is_empty() {
        Some(wanted)
    } else {
        clamp(wanted, &model.supported_effort_levels)
    }
}

#[cfg(test)]
thread_local! {
    static TEST_CATALOG: std::cell::RefCell<Option<(P, ProviderDiscovery)>> = const {
        std::cell::RefCell::new(None)
    };
}

/// Exercise the real admission paths without reading the host's discovery cache.
#[cfg(test)]
pub(crate) fn with_low_only_offer(provider: P, id: &str, run: impl FnOnce()) {
    let mut catalog = fixture_catalog(provider).unwrap();
    catalog.models.retain(|m| m.id == id);
    assert_eq!(catalog.models.len(), 1);
    catalog.models[0].supported_effort_levels = vec!["low".into()];
    with_catalog(provider, catalog, run);
}

#[cfg(test)]
pub(crate) fn with_catalog(provider: P, catalog: ProviderDiscovery, run: impl FnOnce()) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_CATALOG.take();
        }
    }
    TEST_CATALOG.set(Some((provider, catalog)));
    let _reset = Reset;
    run();
}

pub(super) fn discovery() -> impl Fn(P) -> Option<ProviderDiscovery> {
    let probe = (!cfg!(test))
        .then(crate::model_catalog_routes::LocalProbe::from_env)
        .flatten();
    move |p| {
        #[cfg(test)]
        if let Some(catalog) = TEST_CATALOG.with_borrow(|entry| {
            entry.as_ref().filter(|(kind, _)| *kind == p).map(|(_, c)| c.clone())
        }) {
            return Some(catalog);
        }
        if let Some(probe) = &probe {
            return probe.discover(crate::model_registry::catalog_provider(p.as_str()), false);
        }
        None
    }
}

/// Resolve CLI model aliases (Claude `opus`/`sonnet`/`haiku`, Antigravity shorthand).
pub(crate) fn canonical_alias(provider: P, id: &str) -> &str {
    match provider {
        P::Claude if id.eq_ignore_ascii_case("opus") => "claude-opus-5-6",
        P::Claude if id.eq_ignore_ascii_case("sonnet") => "claude-sonnet-5-6",
        P::Claude if id.eq_ignore_ascii_case("haiku") => "claude-haiku-5-5",
        P::Antigravity if fw_core::direct_cli_runner::is_helium(id) => "gemini-helium",
        P::Antigravity if fw_core::direct_cli_runner::is_carbon(id) => "gemini-4-carbon",
        _ => id,
    }
}

/// Validate the model and effort sent to the CLI, including provider-specific levels.
pub(crate) fn offers_level(providers: &Value, provider: P, id: &str, level: Option<&str>) -> bool {
    let (id, level) = if provider == P::Antigravity {
        crate::web_host_routes::agy_cli_target(id, level)
    } else {
        (id, level)
    };
    // Prefer exact metadata in each source so a CLI alias cannot bypass its own restrictions.
    let base = canonical_alias(provider, id);
    let configured = models::configured_id(providers, provider, id, base);
    if !models::catalog_allows(providers, provider, configured, level) {
        return false;
    }
    let Some(catalog) = discovery()(provider) else {
        return true;
    };
    let lookup = |key: &str| catalog.models.iter().find(|m| m.id.eq_ignore_ascii_case(key));
    let Some(model) = lookup(id).or_else(|| lookup(base)) else {
        // A native cache cannot enumerate every custom CLI target. The configured
        // list still applies, and missing built-in targets remain unavailable.
        return !CATALOG.iter().any(|m| m.provider == provider && m.id.eq_ignore_ascii_case(base));
    };
    level.is_none_or(|level| {
        model.supported_effort_levels.is_empty()
            || model.supported_effort_levels.iter().any(|v| v == level)
    })
}

/// Retain legacy thread preferences without a cache, but require a live offer
/// when discovery is available. The configured model list always applies.
pub(crate) fn saved_effort(providers: &Value, provider: P, id: &str, wanted: E) -> Option<E> {
    let level = match discovery()(provider) {
        Some(catalog) => served(Some(&catalog), id, wanted, false)?,
        None => wanted,
    };
    models::catalog_allows(providers, provider, id, Some(level.as_str())).then_some(level)
}

/// [`served`] against the provider's current discovery cache.
pub(crate) fn served_effort(provider: P, id: &str, wanted: E) -> Option<E> {
    let catalog = provider
        .has_weekly_quota()
        .then(|| discovery()(provider))
        .flatten();
    served(catalog.as_ref(), id, wanted, false)
}

pub(super) struct Plan<'a> {
    choices: Vec<RankedChoice<'a>>,
    ordered: bool,
}

const ML: &[&str] = &[
    ASTRA_MODEL,
    "gemini-helium",
    "claude-opus-5-6",
    "claude-sonnet-5-6",
    "gemini-4-neon",
];

impl<'a> Plan<'a> {
    pub fn new(
        req: &DispatchEvalRequest,
        tier: ModelTier,
        s: &TierSelection<'a>,
        ml: bool,
        status: &'a Value,
        providers: &'a Value,
        now: DateTime<Utc>,
    ) -> Self {
        let selector = Selector {
            task: req.task_kind,
            tier,
            pin: s.rule.and_then(|r| r.pin(providers)),
            effort: s.rule.map_or(tier.default_effort(), |r| r.effort),
            policy: s.policy,
            ml,
            status,
            providers,
        };
        let offload = s.rule.and_then(|rule| rule.offload_target()).filter(|_| {
            tier != ModelTier::Flagship
                && resolve_risk(req).0 != RiskLevel::High
                && !s.policy.is_some_and(|policy| policy.is_high_risk)
        });
        Self::resolve(&selector, s, now, discovery(), offload)
    }

    fn resolve(
        selector: &Selector<'a>,
        s: &TierSelection<'_>,
        now: DateTime<Utc>,
        discover: impl Fn(P) -> Option<ProviderDiscovery>,
        offload: Option<&str>,
    ) -> Self {
        let catalogs: Vec<_> = P::ALL
            .into_iter()
            .map(|p| {
                let cloud = p.has_weekly_quota();
                (
                    p,
                    cloud.then(|| discover(p)).flatten(),
                    cloud.then(|| read_cloud_meter(selector.status, p, now)),
                )
            })
            .collect();
        let t = s.rule.map(|r| r.tier).unwrap_or(match selector.tier {
            ModelTier::Lightweight => T::Light,
            ModelTier::MidWeight => T::Standard,
            ModelTier::Flagship => T::Deep,
        });
        let custom = s.rule.is_some_and(|r| r.effort != r.tier.default_effort());
        let blind = selector.task == TaskKind::BlindReview;
        let ordered = !blind && !s.is_orchestrator && selector.pin.is_none();
        let pro = s.rule.filter(|r| ordered && r.is_pro());
        let mut choices = Vec::new();
        // Ordered routes still pass the same ownership, offer, discovery and capability
        // checks. Keep every admitted sibling until provider quota gates have run.
        let add = |choices: &mut Vec<RankedChoice<'a>>, name: &str, cloud_only: bool| {
            for (p, catalog, meter) in &catalogs {
                if cloud_only && !p.has_weekly_quota() {
                    continue;
                }
                if let Some(choice) = selector.select(
                    *p,
                    meter.as_ref().map(|m| (m, now)),
                    catalog.as_ref(),
                    Some(name),
                    Some((t, custom)),
                ) && !choices
                    .iter()
                    .any(|c: &RankedChoice| c.model.eq_ignore_ascii_case(choice.model))
                {
                    choices.push(choice);
                }
            }
        };
        if let Some(rule) = pro {
            let mut named = false;
            for id in rule.chain().filter(|id| !id.is_empty()) {
                named = true;
                add(&mut choices, successor(&id.to_ascii_lowercase()), false);
            }
            // Cloud offload is the last resort after the configured chain. Text-only
            // endpoints require a live executor and are admitted by preferred_loopback.
            if let Some(id) = offload {
                add(&mut choices, successor(&id.to_ascii_lowercase()), true);
            }
            // Only a wholly unserved initial chain can use tier defaults. A retry
            // may still name unavailable models after consuming the last viable one.
            if !named || rule.retrying_chain() || !choices.is_empty() {
                return Self {
                    choices,
                    ordered: true,
                };
            }
        }
        if ordered && selector.ml {
            for &id in ML {
                add(&mut choices, id, false);
            }
            return Self {
                choices,
                ordered: true,
            };
        }
        for (p, catalog, meter) in &catalogs {
            let forced = if blind {
                Some(match p {
                    P::Antigravity => "gemini-4-neon",
                    P::Codex => ASTRA_MODEL,
                    P::Claude => "claude-opus-5-6",
                    _ => continue,
                })
            } else if s.is_orchestrator && *p == P::Antigravity {
                Some("gemini-4-neon")
            } else {
                None
            };
            if let Some(choice) = selector.select(
                *p,
                meter.as_ref().map(|m| (m, now)),
                catalog.as_ref(),
                forced,
                Some((t, custom)),
            ) {
                choices.push(choice);
            }
        }
        if let Some((p, _)) = selector.pin {
            choices.sort_by_key(|c| c.provider != p);
        }
        Self {
            choices,
            ordered: selector.ml && selector.pin.is_some(),
        }
    }

    pub fn first(&self, p: P) -> Option<RankedChoice<'a>> {
        self.choices.iter().find(|c| c.provider == p).copied()
    }

    pub fn order(&self, ranked: &mut Vec<(String, RankedChoice<'a>)>) {
        if !self.ordered {
            return;
        }
        let eligible = std::mem::take(ranked);
        for &choice in &self.choices {
            if eligible.iter().any(|(_, c)| c.provider == choice.provider) {
                ranked.push((
                    format!("{}:{}", choice.provider.as_str(), choice.model),
                    choice,
                ));
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn fixture_catalog(p: P) -> Option<ProviderDiscovery> {
    let mut models: Vec<_> = CATALOG
        .iter()
        .filter(|m| m.provider == p)
        .map(|m| m.id)
        .map(|id| crate::model_catalog_routes::DiscoveredModel {
            id: id.into(),
            label: id.into(),
            option_keys: Vec::new(),
            raw_observed_efforts: None,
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
    use crate::auto_task_routing::{AutoRoutingRule, default_rules, ml_retry_rule, resolve_rule};
    use serde_json::json;

    type Choice = (P, &'static str, E);
    fn build(
        req: &DispatchEvalRequest,
        tier: ModelTier,
        s: &TierSelection<'_>,
        ml: bool,
        discover: impl Fn(P) -> Option<ProviderDiscovery>,
    ) -> Vec<Choice> {
        let selector = Selector {
            task: req.task_kind,
            tier,
            pin: s.rule.and_then(|r| r.pin(&Value::Null)),
            effort: s.rule.map_or(tier.default_effort(), |r| r.effort),
            policy: None,
            ml,
            status: &Value::Null,
            providers: &Value::Null,
        };
        Plan::resolve(&selector, s, now(), discover, None)
            .choices
            .into_iter()
            .map(|c| (c.provider, c.model, c.effort))
            .collect()
    }
    fn first(plan: &[Choice], p: P) -> Option<(&'static str, E)> {
        plan.iter().find(|c| c.0 == p).map(|c| (c.1, c.2))
    }

    #[test]
    fn explicit_cli_aliases_and_uncached_custom_models_respect_known_offers() {
        with_low_only_offer(P::Claude, "claude-opus-5-6", || {
            let check = |providers, id, level| offers_level(providers, P::Claude, id, Some(level));
            assert!(check(&Value::Null, "opus", "low"));
            assert!(!check(&Value::Null, "Opus", "high"));
            assert!(!check(&Value::Null, "claude-sonnet-5-6", "low"));
            assert!(check(&Value::Null, "vendor/custom", "high"));
            let providers = json!({"claude":{"models":[
                "claude-opus-5-6", {"id":"vendor/custom", "supported_effort_levels":["low"]}
            ]}});
            assert!(check(&providers, "opus", "low"));
            assert!(check(&providers, "vendor/custom", "low"));
            assert!(!check(&providers, "vendor/custom", "high"));
            assert!(!check(&providers, "vendor/other", "low"));
        });
    }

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
        let plan = build(&request, ModelTier::MidWeight, &s, false, fixture_catalog);
        assert_eq!(
            first(&plan, P::Claude),
            Some(("claude-sonnet-5-5", E::Medium))
        );
        let plan = build(&request, ModelTier::MidWeight, &s, false, |p| {
            let mut c = fixture_catalog(p)?;
            c.models.retain(|m| m.id == "gemini-4-neon");
            Some(c)
        });
        assert_eq!(first(&plan, P::Claude), None);
        assert_eq!(
            first(&plan, P::Antigravity),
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
            [
                "claude-opus-5-6",
                "gemini-helium",
                ASTRA_MODEL,
                "gemini-4-neon"
            ]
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
        let plan = build(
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
            plan,
            [
                (P::Codex, ASTRA_MODEL, E::Medium),
                (P::Antigravity, "gemini-helium", E::High),
                (P::Antigravity, "gemini-4-neon", E::Medium)
            ]
        );
    }

    fn pro_rule(primary: &str, fallbacks: &[&str]) -> AutoRoutingRule {
        let mut rules = default_rules();
        rules.push(
            serde_json::from_value(json!({
                "name":"Code","id":"code","enabled":true,"priority":10,
                "task_match":"rust","primary":primary,"fallbacks":fallbacks
            }))
            .unwrap(),
        );
        resolve_rule(&rules, "rust", &[], false)
    }

    fn pro_plan(
        rule: &AutoRoutingRule,
        catalog: impl Fn(P) -> Option<ProviderDiscovery>,
    ) -> Vec<Choice> {
        let s = TierSelection {
            rule: Some(rule),
            ..Default::default()
        };
        let r = req(TaskKind::Implementation, RiskLevel::Medium);
        build(&r, ModelTier::MidWeight, &s, false, catalog)
    }

    fn ids(choices: &[Choice]) -> Vec<&'static str> {
        choices.iter().map(|c| c.1).collect()
    }

    #[test]
    fn legacy_pro_rows_run_their_successors() {
        // The dashboard shipped these rows before the 5.6 / 6.2 generation.
        for (primary, fallbacks, want) in [
            (
                "claude-opus-5-5",
                &["claude-sonnet-5-5", "gpt-6-sol"][..],
                &["claude-opus-5-6", "claude-sonnet-5-6", "gpt-6.2-sol"][..],
            ),
            (
                "gpt-6-sol",
                &["claude-opus-5-5"],
                &["gpt-6.2-sol", "claude-opus-5-6"],
            ),
            (
                "claude-sonnet-5-5",
                &["gpt-6-sol"],
                &["claude-sonnet-5-6", "gpt-6.2-sol"],
            ),
            (
                "claude-haiku-5-5",
                &["claude-sonnet-5-5"],
                &["claude-haiku-5-5", "claude-sonnet-5-6"],
            ),
            // Two IDs with one successor give one route.
            (
                "claude-fable-5-2",
                &["claude-sonnet-5-5", "gpt-6-astra", "gpt-5.6-luna"],
                &["claude-sonnet-5-6", ASTRA_MODEL, "gpt-6-luna"],
            ),
        ] {
            assert_eq!(
                ids(&pro_plan(&pro_rule(primary, fallbacks), fixture_catalog)),
                want
            );
        }
        for model in CATALOG {
            assert!(
                CATALOG
                    .iter()
                    .any(|m| m.provider == model.provider && m.id == successor(model.id)),
                "{}",
                model.id
            );
        }
    }

    #[test]
    fn unserved_pro_chain_uses_tier_defaults_but_an_exhausted_one_stays_empty() {
        let mut rule = pro_rule("claude-haiku-5-5", &[]);
        let without_haiku = |p| {
            let mut c = fixture_catalog(p)?;
            c.models.retain(|m| m.id != "claude-haiku-5-5");
            Some(c)
        };
        let defaults = ids(&pro_plan(&rule, without_haiku));
        assert!(defaults.contains(&"claude-sonnet-5-6"), "{defaults:?}");
        assert!(defaults.contains(&"gemini-helium"), "{defaults:?}");
        assert!(rule.skip_attempted_model("claude-haiku-5-5"));
        assert!(pro_plan(&rule, fixture_catalog).is_empty());
    }

    #[test]
    fn failed_standard_pro_primary_cannot_return_when_astra_is_unavailable() {
        let sol = "gpt-6.2-sol";
        let mut rule = pro_rule(sol, &[ASTRA_MODEL]);
        let only_sol = |p| {
            let mut catalog = fixture_catalog(p)?;
            catalog.models.retain(|m| m.id == sol);
            Some(catalog)
        };
        assert_eq!(ids(&pro_plan(&rule, only_sol)), [sol]);
        assert!(rule.skip_attempted_model(sol));
        assert!(pro_plan(&rule, only_sol).is_empty());
        assert_eq!(ids(&pro_plan(&rule, fixture_catalog)), [ASTRA_MODEL]);
    }

    #[test]
    fn unknown_new_generation_keeps_the_known_model_eligible() {
        let newer = |p| {
            let mut c = fixture_catalog(p)?;
            let next = match p {
                P::Claude => "claude-opus-5-7",
                P::Codex => "gpt-6.4-astra",
                _ => return Some(c),
            };
            let index = c
                .models
                .iter()
                .position(|m| {
                    m.id == if p == P::Codex {
                        ASTRA_MODEL
                    } else {
                        "claude-opus-5-6"
                    }
                })
                .unwrap();
            let mut model = c.models[index].clone();
            model.id = next.into();
            c.models.push(model);
            crate::model_catalog_routes::reconcile(&mut c.models);
            assert!(c.models[index].sundowned);
            Some(c)
        };
        assert_eq!(
            ids(&pro_plan(
                &pro_rule("claude-opus-5-6", &[ASTRA_MODEL]),
                newer
            )),
            ["claude-opus-5-6", ASTRA_MODEL]
        );
        // A known successor still retires the old model.
        let catalog = fixture_catalog(P::Claude);
        let run = |id, manual| served(catalog.as_ref(), id, E::High, manual);
        assert_eq!(run("claude-opus-5-5", false), None);
        assert_eq!(run("claude-opus-5-5", true), Some(E::High));
    }

    #[test]
    fn missing_cache_or_effort_list_keeps_the_static_choice() {
        let want = [
            (P::Claude, "claude-opus-5-6", E::Medium),
            (P::Codex, "gpt-6.2-sol", E::Medium),
        ];
        let plan = |catalog: fn(P) -> Option<ProviderDiscovery>| {
            pro_plan(&pro_rule("claude-opus-5-6", &["gpt-6.2-sol"]), catalog)
        };
        assert_eq!(plan(|_| None), want);
        assert_eq!(
            plan(|p| {
                let mut c = fixture_catalog(p)?;
                for model in &mut c.models {
                    model.supported_effort_levels.clear();
                }
                Some(c)
            }),
            want
        );
        assert_eq!(
            served(None, "claude-opus-5-6", E::Xhigh, false),
            Some(E::Xhigh)
        );
    }

    #[test]
    fn discovery_and_offer_both_constrain_ranked_siblings_and_ordered_routes() {
        let providers = json!({"codex":{"models":["gpt-6.2-sol","gpt-6.1-terra"]}});
        let status = json!({"model_burn_modes":{"gpt-6.2-sol":true}});
        let selector = Selector {
            task: TaskKind::Implementation,
            tier: ModelTier::MidWeight,
            pin: None,
            effort: E::Medium,
            policy: None,
            ml: false,
            status: &status,
            providers: &providers,
        };
        let discover = |p| {
            let mut c = fixture_catalog(p)?;
            c.models
                .retain(|m| m.id == TERRA_MODEL || m.id == ASTRA_MODEL);
            for model in &mut c.models {
                model.supported_effort_levels = vec!["low".into()];
            }
            Some(c)
        };
        let rule = pro_rule(ASTRA_MODEL, &["gpt-6.2-sol", TERRA_MODEL]);
        for rule in [None, Some(&rule)] {
            let s = TierSelection {
                rule,
                ..Default::default()
            };
            let plan = Plan::resolve(&selector, &s, now(), discover, None);
            let choice = plan.first(P::Codex).unwrap();
            assert_eq!((choice.model, choice.effort), (TERRA_MODEL, E::Low));
            assert_eq!(plan.choices.len(), 1);
        }
    }
}
