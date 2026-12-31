use super::*;
use crate::ports::models::{CATALOG, Model};
use std::cmp::Reverse;

impl ModelTier {
    pub(crate) fn default_effort(self) -> EffortLevel {
        match self {
            Self::Lightweight => EffortLevel::Low,
            Self::MidWeight => EffortLevel::Medium,
            Self::Flagship => EffortLevel::High,
        }
    }
}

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

/// Registry configurations contain ID strings. Discovery rows can also describe
/// tier and effort support. An empty registry list is the schema default.
#[derive(Clone)]
struct Candidate<'a> {
    model: Model<'a>,
    efforts: Option<&'a [Value]>,
    capabilities: crate::model_registry::Capabilities,
}

pub(crate) fn valid_catalog_id(id: &str) -> bool {
    id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && crate::threads::validate_model(id).is_ok()
        && crate::provider_ingest::validate_model_id(id).is_ok()
        && !id.eq_ignore_ascii_case("auto")
        && !id.eq_ignore_ascii_case("unknown")
}

pub(crate) fn canonical_id(id: &str) -> &str {
    CATALOG.iter().find(|m| m.id.eq_ignore_ascii_case(id)).map_or(id, |m| m.id)
}

/// Prefer the catalog score but retain profiles recorded under the offered spelling.
pub(crate) fn capability_id<'a>(
    policy: &crate::auto_router::AutoRoutePolicy,
    provider: &str,
    offered: &'a str,
    canonical: &'a str,
) -> &'a str {
    if offered != canonical && policy.capability_score(provider, canonical).is_none() {
        offered
    } else {
        canonical
    }
}

fn row_id(row: &Value) -> Option<&str> {
    row.as_str().or_else(|| row["id"].as_str())
}

// Validate the provider's actual offer separately from automatic tier ownership.
// An explicit transport can expose another family's model without making it
// eligible for automatic selection on that transport.
fn offered(row: &Value) -> Option<(&str, Option<&[Value]>)> {
    let id = row_id(row)?;
    if row.get("enabled").is_some_and(|v| v != true)
        || !valid_catalog_id(id)
        || crate::model_catalog_routes::is_denied_model(id)
    {
        return None;
    }
    let efforts = match row.get("supported_effort_levels") {
        Some(v) => Some(v.as_array()?.as_slice()).filter(|list| !list.is_empty()),
        None => None,
    };
    Some((id, efforts))
}

fn configured(provider: ProviderKind, row: &Value) -> Option<Candidate<'_>> {
    let (id, efforts) = offered(row)?;
    let model = if let Some(known) = CATALOG.iter().find(|m| m.id.eq_ignore_ascii_case(id)) {
        // A model ID alone cannot authorize another transport or change a known tier.
        if known.provider != provider {
            return None;
        }
        Model { id, ..*known }
    } else {
        use ModelTier::*;
        let tiers: &'static [_] = match row.get("tier").filter(|v| !v.is_null()) {
            None if !provider.has_weekly_quota() => &[Lightweight],
            None => &[MidWeight],
            Some(t) if t == "light" || t == "lightweight" => &[Lightweight],
            Some(t) if t == "standard" || t == "midweight" => &[MidWeight],
            Some(t) if t == "complex" || t == "flagship" => &[Flagship],
            _ => return None,
        };
        if !provider.has_weekly_quota() && tiers != [Lightweight] {
            return None;
        }
        Model {
            provider,
            id,
            tiers,
            preferred: false,
            legacy_pins: &[],
        }
    };
    let capabilities = if row.is_object() {
        crate::provider_ingest::catalog_capabilities(row)
    } else {
        crate::model_registry::Capabilities::default()
    };
    Some(Candidate {
        model,
        efforts,
        capabilities,
    })
}

fn configured_models(provider: ProviderKind, providers: &Value) -> Option<&Value> {
    provider_entry(providers, provider)
        .and_then(|p| p.get("models"))
        .filter(|rows| !rows.as_array().is_some_and(Vec::is_empty))
}

pub(super) fn configured_id<'a>(
    providers: &Value,
    provider: ProviderKind,
    id: &'a str,
    base: &'a str,
) -> &'a str {
    if id != base
        && configured_models(provider, providers)
            .and_then(Value::as_array)
            .is_some_and(|rows| rows.iter().filter_map(row_id).any(|v| v.eq_ignore_ascii_case(id)))
    {
        id
    } else {
        base
    }
}

fn candidates(provider: ProviderKind, providers: &Value) -> impl Iterator<Item = Candidate<'_>> {
    let rows = configured_models(provider, providers);
    CATALOG
        .iter()
        .filter(move |m| {
            rows.is_none() && m.provider == provider && !FORBIDDEN_MODELS.contains(&m.id)
        })
        .map(|&model| Candidate {
            model,
            efforts: None,
            capabilities: crate::model_registry::Capabilities::default(),
        })
        .chain(
            rows.and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(move |row| configured(provider, row)),
        )
}

/// Fail-soft when capability metadata is unknown (`None`), rejecting only
/// candidates explicitly incapable of the requested inputs, tools, or context.
fn satisfies_requirements(
    provider: ProviderKind,
    inline: &crate::model_registry::Capabilities,
    discovered: Option<&crate::model_registry::Capabilities>,
    req: &crate::auto_router::ModelRequirements,
) -> bool {
    if req.requires_raw_media && !provider.has_weekly_quota() {
        return false;
    }
    let vision = inline
        .supports_vision
        .or_else(|| discovered.and_then(|c| c.supports_vision));
    if req.requires_vision && vision == Some(false) {
        return false;
    }
    let tools = inline
        .supports_tools
        .or_else(|| discovered.and_then(|c| c.supports_tools));
    if req.requires_tools && tools == Some(false) {
        return false;
    }
    if let Some(min_ctx) = req.min_context_tokens {
        let context = inline
            .context_window_tokens
            .or_else(|| discovered.and_then(|c| c.context_window_tokens));
        if context.is_some_and(|have| have < min_ctx) {
            return false;
        }
    }
    true
}

/// A live endpoint or an explicit schedule may name a custom model without a
/// discovery list. A configured list, however, constrains that exact target.
pub(crate) fn catalog_allows(
    providers: &Value,
    provider: ProviderKind,
    model: &str,
    effort: Option<&str>,
) -> bool {
    if crate::model_catalog_routes::is_denied_model(model) {
        return false;
    }
    let Some(rows) = configured_models(provider, providers) else {
        return true;
    };
    rows.as_array().is_some_and(|rows| {
        rows.iter().filter_map(offered).any(|(id, levels)| {
            id.eq_ignore_ascii_case(model)
                && effort.is_none_or(|level| {
                    levels.is_none_or(|levels| levels.iter().any(|v| v == level))
                })
        })
    })
}

pub(crate) fn tier_models(
    tier: ModelTier,
    providers: &Value,
) -> impl Iterator<Item = (ProviderKind, &str)> {
    ProviderKind::ALL
        .into_iter()
        .filter(move |&provider| !provider_is_disabled(providers, provider))
        .flat_map(move |provider| candidates(provider, providers))
        .map(|c| c.model)
        .filter(move |m| m.tiers.contains(&tier) || m.legacy_pins.contains(&tier))
        .map(|m| (m.provider, m.id))
}

/// Lower keys win. Hard gates (including tier, isolation and effort ceilings)
/// precede preferences. The utilization bucket is in basis points, as in quota admission.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Rank {
    tier_fit: (bool, bool),
    catch_up: Reverse<bool>,
    capability_fit: Reverse<u32>,
    ml_secondary: bool,
    burn: Reverse<u8>,
    headroom: (bool, u32, u32, u32),
    effort_support: u8,
}

#[derive(Clone, Copy)]
pub(super) struct RankedChoice<'a> {
    pub provider: ProviderKind,
    pub model: &'a str,
    pub effort: EffortLevel,
    pub rank: Rank,
}

impl<'a> RankedChoice<'a> {
    pub fn key(&self) -> (Rank, &'a str, &'static str) {
        (self.rank, self.model, self.provider.as_str())
    }
}

pub(super) struct Selector<'a> {
    pub task: TaskKind,
    pub tier: ModelTier,
    pub pin: Option<(ProviderKind, &'a str)>,
    pub effort: EffortLevel,
    pub policy: Option<&'a crate::auto_router::AutoRoutePolicy>,
    pub ml: bool,
    pub status: &'a Value,
    pub providers: &'a Value,
}

impl<'a> Selector<'a> {
    /// Provider gates and quota are shared by all siblings. Reducing with the
    /// same key used across providers preserves one fallback per transport.
    pub fn best(
        &self,
        provider: ProviderKind,
        meter: Option<(&MeterReading, DateTime<Utc>)>,
    ) -> Option<RankedChoice<'a>> {
        let catalog = provider
            .has_weekly_quota()
            .then(|| effort_matrix::discovery()(provider))
            .flatten();
        self.select(provider, meter, catalog.as_ref(), None, None)
    }

    pub(super) fn select(
        &self,
        provider: ProviderKind,
        meter: Option<(&MeterReading, DateTime<Utc>)>,
        catalog: Option<&crate::model_catalog_routes::ProviderDiscovery>,
        forced: Option<&str>,
        matrix: Option<(crate::auto_task_routing::TaskTier, bool)>,
    ) -> Option<RankedChoice<'a>> {
        let name = provider.as_str();

        let pin = self
            .pin
            .filter(|_| forced.is_none())
            .filter(|(kind, _)| *kind == provider)
            .map(|(_, id)| id);
        let target = match (self.ml, provider, self.task, self.tier) {
            (false, ProviderKind::Codex, TaskKind::Research, ModelTier::MidWeight) => {
                Some(ASTRA_MODEL)
            }
            (false, ProviderKind::Codex, TaskKind::Fix, ModelTier::MidWeight) => Some(TERRA_MODEL),
            _ => None,
        };
        let ml_default = self
            .ml
            .then_some(name)
            .and_then(crate::runner::targets::ml_model);
        let provider_burn = self.status["provider_burn_modes"][name] == true
            || crate::web_host_routes::provider_is_burn_mode(self.status, self.providers, provider)
            || meter.is_some_and(|(_, now)| {
                burn_goals::provider_goal_active_in_status(self.status, self.providers, provider, now)
            });
        let bps = |pct: f64| (pct.clamp(0.0, 100.0) * 100.0).round() as u32;
        let catch_up = meter.is_some_and(|(_, now)| {
            usage::catch_up_burn_active(self.status, self.status, self.providers, None, name, now)
        });
        let auto_burn = catch_up || meter.is_some_and(|(reading, now)| {
            pre_reset_burn_active(self.status, provider, reading, now) == Some(true)
        });
        let (session, week) = match meter.map(|(reading, _)| reading) {
            Some(MeterReading::Known {
                session, weekly, ..
            }) => {
                let week = weekly.map_or(10_000, |w| bps(w.pct));
                (session.map_or(week, |w| bps(w.pct)), week)
            }
            _ => (10_000, 10_000),
        };
        let headroom = (
            provider.has_weekly_quota(),
            session.max(week),
            session,
            week,
        );
        candidates(provider, self.providers)
            .filter_map(|candidate| {
                let model = candidate.model;
                let id = model.id;
                let canonical = canonical_id(id);
                let score_id = self.policy.map_or(canonical, |p| capability_id(p, name, id, canonical));
                let discovered_caps = catalog.and_then(|c| {
                    c.models
                        .iter()
                        .find(|m| m.id.eq_ignore_ascii_case(id) || m.id.eq_ignore_ascii_case(canonical))
                        .map(|m| &m.capabilities)
                });
                if forced.is_some_and(|wanted| !wanted.eq_ignore_ascii_case(id))
                    || pin.is_some_and(|p| !p.eq_ignore_ascii_case(id))
                    || self.ml && !crate::runner::targets::ml_target(name, canonical)
                    || self.policy.is_some_and(|p| {
                        !p.is_candidate_capable(name, score_id)
                            || !satisfies_requirements(
                                provider,
                                &candidate.capabilities,
                                discovered_caps,
                                &p.requirements,
                            )
                    })
                {
                    return None;
                }
                if forced.is_none()
                    && !model.tiers.contains(&self.tier)
                    && pin.is_none()
                    && target != Some(canonical)
                    && ml_default != Some(canonical)
                {
                    return None;
                }
                let wanted = if let Some((t, custom)) = matrix {
                    let target = effort_matrix::target(canonical, t)?;
                    if self.ml && forced.is_some() && canonical == "gemini-helium" {
                        EffortLevel::High
                    } else if pin.is_some() || (custom && forced.is_none()) {
                        self.effort
                    } else {
                        target
                    }
                } else {
                    self.effort
                };
                let effort = effort_matrix::served(catalog, canonical, wanted, pin.is_some())?;
                if matrix.is_none() && effort != wanted {
                    return None;
                }
                let effort_support = match candidate.efforts {
                    Some(levels) if levels.iter().any(|e| e == effort.as_str()) => 0,
                    Some(levels)
                        if !provider.has_weekly_quota() && levels.iter().any(|e| e == "auto") =>
                    {
                        0
                    }
                    Some(_) => return None,
                    None if model.preferred || target == Some(canonical) => 1,
                    None => 2,
                };
                let capability = self
                    .policy
                    .and_then(|p| p.capability_score(name, score_id))
                    .unwrap_or(crate::provider_eval::BASELINE_OUTCOME_SCORE);
                let rank = Rank {
                    tier_fit: (
                        self.pin.is_some() && pin.is_none(),
                        target.is_some_and(|preferred| preferred != canonical),
                    ),
                    catch_up: Reverse(catch_up),
                    capability_fit: Reverse(bps(capability * 100.0)),
                    ml_secondary: ml_default.is_some_and(|preferred| preferred != canonical),
                    burn: Reverse(self.burn(
                        id,
                        auto_burn,
                        provider_burn,
                        meter.is_some_and(|(_, now)| {
                            burn_goals::model_goal_active_in_status(
                                self.status,
                                self.providers,
                                provider,
                                id,
                                now,
                            )
                        }),
                    )),
                    headroom,
                    effort_support,
                };
                Some(RankedChoice {
                    provider,
                    model: id,
                    effort,
                    rank,
                })
            })
            .min_by_key(RankedChoice::key)
    }

    fn burn(&self, id: &str, auto_burn: bool, inherited: bool, model_goal: bool) -> u8 {
        if !super::burn_model_allowed(id) {
            return 0;
        }
        if model_goal {
            return 2;
        }
        let explicit = model_burn_override(&self.status["model_burn_modes"], id);
        if explicit == Some(true) {
            2
        } else {
            u8::from(explicit.unwrap_or(auto_burn || inherited))
        }
    }
}

pub(crate) fn model_burn_override(modes: &Value, id: &str) -> Option<bool> {
    modes
        .get(id)
        .or_else(|| {
            modes
                .as_object()?
                .iter()
                .filter(|(key, _)| key.eq_ignore_ascii_case(id))
                .min_by_key(|(key, _)| *key)
                .map(|(_, v)| v)
        })
        .and_then(Value::as_bool)
}

/// Keep unconfigured CLI defaults unless the caller needs a concrete model
/// (delegates do). Never let a configured provider choose outside its list.
pub(crate) fn schedule_default(
    provider: ProviderKind,
    providers: &Value,
    status: &Value,
    policy: &crate::auto_router::AutoRoutePolicy,
    effort: Option<&str>,
    require_model: bool,
) -> Result<Option<String>, &'static str> {
    if !require_model && configured_models(provider, providers).is_none() {
        return Ok(None);
    }
    let tier = if provider.has_weekly_quota() {
        ModelTier::MidWeight
    } else {
        ModelTier::Lightweight
    };
    let effort = match effort {
        Some(level) if level != "auto" => {
            EffortLevel::parse(level).ok_or("scheduled_model_unavailable")?
        }
        _ => tier.default_effort(),
    };
    Selector {
        task: TaskKind::Implementation,
        tier,
        pin: None,
        effort,
        policy: Some(policy),
        ml: policy.claude_ml_context_isolation && policy.ml_isolation(),
        status,
        providers,
    }
    .best(provider, None)
    .map(|c| Some(c.model.to_owned()))
    .ok_or("scheduled_model_unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_case_helium_uses_canonical_capability_for_admission_and_ranking() {
        let providers = serde_json::json!({"antigravity":{"models":["Gemini-Helium"]}});
        let mut policy = crate::auto_router::AutoRoutePolicy::default();
        let select = |policy: &crate::auto_router::AutoRoutePolicy| Selector {
            task: TaskKind::Implementation,
            tier: ModelTier::MidWeight,
            pin: None,
            effort: EffortLevel::Medium,
            policy: Some(policy),
            ml: false,
            providers: &providers,
            status: &Value::Null,
        }.best(ProviderKind::Antigravity, None).map(|c| c.rank.capability_fit);
        let key = |id: &str| ("antigravity".to_owned(), id.to_owned());
        policy.capability_scores.insert(key("Gemini-Helium"), 0.8);
        assert_eq!(select(&policy), Some(Reverse(8000)));
        policy.capability_scores.insert(key("gemini-helium"), 0.1);
        assert_eq!(select(&policy), None);
        policy.capability_scores.insert(key("gemini-helium"), 0.9);
        assert_eq!(select(&policy), Some(Reverse(9000)));
    }

    fn worker_model(
        provider: ProviderKind,
        tier: ModelTier,
        req: &DispatchEvalRequest,
        rule: Option<&crate::auto_task_routing::AutoRoutingRule>,
        ml: bool,
    ) -> Option<(String, EffortLevel)> {
        Selector {
            task: req.task_kind,
            tier,
            pin: rule.and_then(|r| r.pin(&Value::Null)),
            effort: rule.map_or(tier.default_effort(), |r| r.effort),
            ml,
            policy: None,
            providers: &Value::Null,
            status: &Value::Null,
        }
        .best(provider, None)
        .map(|c| (c.model.into(), c.effort))
    }

    #[test]
    fn inferred_research_uses_astra_without_raising_effort() {
        let req =
            DispatchEvalRequest::inferred(crate::auto_policy::CATEGORY_RESEARCH_ANALYSIS, &[]);
        let choice = worker_model(ProviderKind::Codex, ModelTier::MidWeight, &req, None, false);
        assert_eq!(choice, Some((ASTRA_MODEL.into(), EffortLevel::Medium)));
    }

    #[test]
    fn ml_isolation_allows_gemini_helium_pin_and_keeps_neon_default() {
        use crate::auto_task_routing::AutoRoutingRule;

        let mut req =
            DispatchEvalRequest::inferred(crate::auto_policy::CATEGORY_RESEARCH_ANALYSIS, &[]);
        req.touches_ml = Some(true);

        assert_eq!(
            worker_model(
                ProviderKind::Antigravity,
                ModelTier::Lightweight,
                &req,
                None,
                true
            ),
            Some(("gemini-4-neon".into(), EffortLevel::Low))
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
            Some(("gemini-helium".into(), EffortLevel::Low))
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
