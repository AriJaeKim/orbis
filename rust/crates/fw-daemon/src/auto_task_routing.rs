//! Task complexity rules for automatic model and effort selection.

use crate::dispatch_eval::{EffortLevel, ModelTier, ProviderKind, model_for};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const MAX_RULES: usize = 24;
const MAX_PRO_RULES: usize = 50;
const MAX_PRO_ID_BYTES: usize = 40;
const MAX_PRO_NAME_CHARS: usize = 80;
const MAX_TASK_MATCH_CHARS: usize = 200;
const MAX_TARGET_BYTES: usize = 60;
const MAX_FALLBACKS: usize = 8;
const MAX_PRIORITY: u16 = 1000;
const MAX_KEYWORDS: usize = 16;
const MAX_KEYWORD_BYTES: usize = 96;
const MAX_LABEL_BYTES: usize = 96;
const MAX_ID_BYTES: usize = 64;
const AUTO_MODEL: &str = "auto";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskTier {
    Trivial,
    Light,
    Standard,
    Complex,
    Deep,
    Critical,
}

impl TaskTier {
    const ALL: [Self; 3] = [Self::Light, Self::Standard, Self::Complex];

    fn id(self) -> &'static str {
        match self {
            Self::Trivial => "trivial",
            Self::Deep => "deep",
            Self::Critical => "critical",
            Self::Light => "light",
            Self::Standard => "standard",
            Self::Complex => "complex",
        }
    }

    pub(crate) fn model_tier(self) -> ModelTier {
        match self {
            Self::Trivial | Self::Light => ModelTier::Lightweight,
            Self::Standard => ModelTier::MidWeight,
            Self::Critical | Self::Deep | Self::Complex => ModelTier::Flagship,
        }
    }

    pub(crate) fn default_effort(self) -> EffortLevel {
        match self {
            Self::Trivial | Self::Light => EffortLevel::Low,
            Self::Standard => EffortLevel::Medium,
            Self::Critical => EffortLevel::Xhigh,
            Self::Deep | Self::Complex => EffortLevel::High,
        }
    }

    fn models(self) -> impl Iterator<Item = (ProviderKind, &'static str)> {
        [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
        ]
        .into_iter()
        .filter_map(move |provider| {
            model_for(provider, self.model_tier()).map(|(model, _)| (provider, model))
        })
        .chain(
            crate::dispatch_eval::effort_matrix::MODELS
                .iter()
                .copied()
                .filter(move |&(provider, id)| {
                    model_for(provider, self.model_tier()).is_none_or(|(m, _)| m != id)
                        && crate::dispatch_eval::effort_matrix::target(id, self).is_some()
                        && match self.model_tier() {
                            ModelTier::Lightweight => matches!(
                                id,
                                "gemini-4-hydrogen"
                                    | "gemini-4-carbon"
                                    | "gemini-helium"
                                    | "gpt-5.6-luna"
                            ),
                            ModelTier::MidWeight => !matches!(
                                id,
                                "gpt-6.3-astra"
                                    | "claude-opus-5-6"
                                    | "gpt-6-luna"
                                    | "claude-haiku-5-5"
                            ),
                            ModelTier::Flagship => true,
                        }
                }),
        )
    }
}

pub(crate) fn model_choices() -> impl Serialize {
    [
        TaskTier::Trivial,
        TaskTier::Light,
        TaskTier::Standard,
        TaskTier::Complex,
        TaskTier::Deep,
        TaskTier::Critical,
    ]
    .map(|tier| {
        let models: Vec<_> = std::iter::once(AUTO_MODEL)
            .chain(tier.models().map(|(_, model)| model))
            .collect();
        (tier, models)
    })
    .into_iter()
    .collect::<std::collections::BTreeMap<_, _>>()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct AutoRoutingRule {
    pub id: String,
    pub label: String,
    pub match_keywords: Vec<String>,
    pub tier: TaskTier,
    pub model: String,
    pub effort: EffortLevel,
    pub enabled: bool,
    #[serde(skip)]
    pro: Option<ProRoutingRule>,
}

/// Dashboard chains are resolved independently of legacy complexity rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ProRoutingRule {
    id: String,
    enabled: bool,
    name: String,
    task_match: String,
    primary: String,
    fallbacks: Vec<String>,
    offload: Option<String>,
    priority: u16,
}

impl ProRoutingRule {
    fn validate(&self) -> Result<(), &'static str> {
        let valid_target = |s: &str| {
            s.len() <= MAX_TARGET_BYTES
                && s.starts_with(|c: char| c.is_ascii_alphanumeric())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:/@+ -".contains(&b))
                && !fw_core::secrets::looks_like_raw_secret(s, false)
                && !fw_core::secrets::has_url_credentials(s)
        };
        let valid_field = |s: &str, limit| {
            !s.trim().is_empty()
                && s.chars().count() <= limit
                && !s.chars().any(char::is_control)
                && !fw_core::secrets::looks_like_raw_secret(s, false)
                && !fw_core::secrets::has_url_credentials(s)
        };
        if self.id.len() > MAX_PRO_ID_BYTES
            || !self.id.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || !valid_field(&self.name, MAX_PRO_NAME_CHARS)
            || !valid_field(&self.task_match, MAX_TASK_MATCH_CHARS)
            || !valid_target(&self.primary)
            || self.fallbacks.len() > MAX_FALLBACKS
            || !self.fallbacks.iter().all(|s| valid_target(s))
            || self.offload.as_deref().is_some_and(|s| !valid_target(s))
            || self.priority > MAX_PRIORITY
        {
            return Err("invalid_pro_routing_rule");
        }
        Ok(())
    }
}

// Use the original strict serde shape for executable rules. A Pro row is a
// distinct wire format, never a partially populated executable rule.
impl<'de> Deserialize<'de> for AutoRoutingRule {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum WireRule {
            Tier(#[serde(with = "AutoRoutingRule")] AutoRoutingRule),
            Pro(ProRoutingRule),
        }
        Ok(match WireRule::deserialize(deserializer)? {
            WireRule::Tier(rule) => rule,
            WireRule::Pro(pro) => Self {
                id: pro.id.clone(),
                enabled: pro.enabled,
                pro: Some(pro),
                ..default_rule(TaskTier::Standard)
            },
        })
    }
}

impl Serialize for AutoRoutingRule {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.pro {
            Some(pro) => pro.serialize(serializer),
            None => Self::serialize(self, serializer),
        }
    }
}

impl AutoRoutingRule {
    pub(crate) fn is_pro(&self) -> bool {
        self.pro.is_some()
    }

    pub(crate) fn pinned_provider(&self) -> Option<ProviderKind> {
        self.pinned_model().map(|(provider, _)| provider)
    }

    pub(crate) fn pinned_model(&self) -> Option<(ProviderKind, &'static str)> {
        self.tier.models().find(|(_, model)| *model == self.model)
    }

    fn validate(&self) -> Result<(), &'static str> {
        if self.id.is_empty()
            || self.id.len() > MAX_ID_BYTES
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err("invalid_auto_routing_id");
        }
        if !valid_text(&self.label, MAX_LABEL_BYTES) {
            return Err("invalid_auto_routing_label");
        }
        if self.match_keywords.len() > MAX_KEYWORDS
            || (self.match_keywords.is_empty() && self.id != TaskTier::Standard.id())
        {
            return Err("invalid_auto_routing_keywords");
        }
        let mut keywords = BTreeSet::new();
        for keyword in &self.match_keywords {
            if !valid_text(keyword, MAX_KEYWORD_BYTES)
                || !keyword.chars().any(char::is_alphanumeric)
                || !keywords.insert(keyword.to_lowercase())
            {
                return Err("invalid_auto_routing_keyword");
            }
        }
        if self.model != AUTO_MODEL && self.pinned_provider().is_none() {
            return Err("invalid_auto_routing_model_for_tier");
        }
        let ceiling = match (self.tier, self.pinned_provider()) {
            (
                TaskTier::Complex | TaskTier::Deep | TaskTier::Critical,
                Some(ProviderKind::Codex | ProviderKind::Claude),
            ) => EffortLevel::Max,
            (
                TaskTier::Complex | TaskTier::Deep | TaskTier::Critical,
                Some(ProviderKind::Antigravity),
            ) => EffortLevel::Xhigh,
            (TaskTier::Light, _) if self.model == "gemini-helium" => EffortLevel::Medium,
            (TaskTier::Standard, _) if self.model == "gemini-helium" => EffortLevel::High,
            _ => self.tier.default_effort(),
        };
        if effort_rank(self.effort) > effort_rank(ceiling) {
            return Err("invalid_auto_routing_effort_for_tier");
        }
        Ok(())
    }
}

fn effort_rank(effort: EffortLevel) -> u8 {
    match effort {
        EffortLevel::Low => 0,
        EffortLevel::Medium => 1,
        EffortLevel::High => 2,
        EffortLevel::Xhigh => 3,
        EffortLevel::Max => 4,
    }
}

fn valid_text(text: &str, max_bytes: usize) -> bool {
    !text.is_empty()
        && text.len() <= max_bytes
        && text == text.trim()
        && !text.chars().any(char::is_control)
}

pub(crate) fn default_rules() -> Vec<AutoRoutingRule> {
    TaskTier::ALL.into_iter().map(default_rule).collect()
}

fn default_rule(tier: TaskTier) -> AutoRoutingRule {
    let (label, keywords): (&str, &[&str]) = match tier {
        TaskTier::Trivial => ("Trivial", &["trivial"]),
        TaskTier::Deep => ("Deep", &["deep"]),
        TaskTier::Critical => ("Critical", &["critical"]),
        TaskTier::Light => (
            "Light",
            &[
                "css",
                "ui tweak",
                "docs",
                "documentation",
                "delta re-check",
                "triage",
                "mechanical",
                "scripted",
                "tiny check",
            ],
        ),
        TaskTier::Standard => ("Standard", &["implementation", "tests", "review"]),
        TaskTier::Complex => (
            "Complex",
            &[
                "complex",
                "security",
                "authentication",
                "auth",
                "migration",
                "migrations",
                "destructive",
                "release",
            ],
        ),
    };
    AutoRoutingRule {
        id: tier.id().into(),
        label: label.into(),
        match_keywords: keywords.iter().map(|keyword| (*keyword).into()).collect(),
        tier,
        model: AUTO_MODEL.into(),
        effort: tier.default_effort(),
        enabled: true,
        pro: None,
    }
}

pub(crate) fn validate_rules(rules: &[AutoRoutingRule]) -> Result<(), &'static str> {
    if rules.iter().all(AutoRoutingRule::is_pro) {
        return Err("missing_builtin_auto_routing_rule");
    }
    validate_rules_patch(rules)
}

pub(crate) fn validate_rules_patch(rules: &[AutoRoutingRule]) -> Result<(), &'static str> {
    let mut pro_ids = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for rule in rules {
        if let Some(pro) = &rule.pro {
            pro.validate()?;
            if !pro_ids.insert(pro.id.as_str()) {
                return Err("duplicate_auto_routing_id");
            }
            if pro_ids.len() > MAX_PRO_RULES {
                return Err("too_many_auto_routing_rules");
            }
            continue;
        }
        if ids.len() >= MAX_RULES {
            return Err("too_many_auto_routing_rules");
        }
        rule.validate()?;
        if !ids.insert(rule.id.as_str()) {
            return Err("duplicate_auto_routing_id");
        }
        if TaskTier::ALL
            .into_iter()
            .any(|tier| rule.id == tier.id() && rule.tier != tier)
        {
            return Err("invalid_builtin_auto_routing_tier");
        }
    }
    if !ids.is_disjoint(&pro_ids) {
        return Err("duplicate_auto_routing_id");
    }
    if ids.is_empty() && !pro_ids.is_empty() {
        return Ok(());
    }
    if TaskTier::ALL.into_iter().any(|tier| {
        !ids.contains(tier.id()) && !(tier == TaskTier::Complex && ids.contains("deep"))
    }) {
        return Err("missing_builtin_auto_routing_rule");
    }
    Ok(())
}

fn has_phrase(text: &str, phrase: &str) -> bool {
    text.match_indices(phrase).any(|(start, matched)| {
        !text[..start].ends_with(char::is_alphanumeric)
            && !text[start + matched.len()..].starts_with(char::is_alphanumeric)
    })
}

/// Grounded high risk takes priority. Otherwise a complex keyword match protects
/// mixed-scope tasks, then the lightest matching rule wins. Custom rules take
/// priority over the built-in rule of their own tier, in configuration order.
pub(crate) fn resolve_rule(
    rules: &[AutoRoutingRule],
    prompt: &str,
    paths: &[String],
    high_risk: bool,
) -> AutoRoutingRule {
    let tier = resolve_tier(rules, prompt, paths, high_risk);
    match_chain(
        rules,
        prompt,
        paths,
        "",
        crate::runner::targets::ml_work(prompt, paths),
        tier,
    )
}

impl AutoRoutingRule {
    /// Consume only a failed model on a replay-safe attempt. Quota and outage
    /// failures are still handled at provider scope by the caller.
    /// Returns whether the chain held the model, under its own ID or a legacy one.
    pub(crate) fn skip_attempted_model(&mut self, id: &str) -> bool {
        let Some(pro) = self.pro.as_mut() else {
            return false;
        };
        let attempted = |stored: &str| {
            !stored.is_empty()
                && (stored == id || crate::dispatch_eval::effort_matrix::successor(stored) == id)
        };
        let before = pro.fallbacks.len();
        pro.fallbacks.retain(|other| !attempted(other));
        let primary = attempted(&pro.primary);
        if primary {
            pro.primary.clear();
        }
        primary || pro.fallbacks.len() < before
    }

    pub(crate) fn chain(&self) -> impl Iterator<Item = &str> {
        self.pro
            .iter()
            .flat_map(|p| std::iter::once(&p.primary).chain(&p.fallbacks))
            .map(String::as_str)
    }
}

fn match_chain(
    rules: &[AutoRoutingRule],
    prompt: &str,
    paths: &[String],
    category: &str,
    ml: bool,
    mut tier: AutoRoutingRule,
) -> AutoRoutingRule {
    if tier.pinned_model().is_some() {
        return tier;
    }
    let texts: Vec<_> = std::iter::once(prompt)
        .chain(paths.iter().map(String::as_str))
        .chain([category, tier.tier.id()])
        .map(str::to_lowercase)
        .collect();
    let matched = rules
        .iter()
        .filter(|r| r.enabled)
        .filter_map(|r| r.pro.as_ref())
        .filter(|p| {
            p.task_match
                .split('|')
                .map(|s| s.trim().to_lowercase())
                .any(|s| {
                    if matches!(s.as_str(), "ml_rag" | "ml-rag") {
                        return ml;
                    }
                    !s.is_empty() && texts.iter().any(|text| has_phrase(text, &s))
                })
                || (ml && matches!(p.id.as_str(), "ml_rag" | "ml-rag-colab"))
        })
        .min_by_key(|p| p.priority);
    if let Some(p) = matched {
        tier.id = p.id.clone();
        tier.label = p.name.clone();
        tier.pro = Some(p.clone());
    }
    tier
}

pub(crate) fn ml_retry_rule(previous: Option<&AutoRoutingRule>) -> AutoRoutingRule {
    let mut rule = default_rule(previous.map_or(TaskTier::Standard, |r| r.tier));
    rule.pro = Some(ProRoutingRule {
        id: "ml-decline".into(),
        enabled: true,
        name: "ML fallback".into(),
        task_match: "ml_rag".into(),
        primary: crate::dispatch_eval::ASTRA_MODEL.into(),
        fallbacks: vec!["gemini-helium".into(), "gemini-4-neon".into()],
        offload: None,
        priority: 0,
    });
    rule
}

fn resolve_tier(
    rules: &[AutoRoutingRule],
    prompt: &str,
    paths: &[String],
    high_risk: bool,
) -> AutoRoutingRule {
    let texts: Vec<_> = std::iter::once(prompt)
        .chain(paths.iter().map(String::as_str))
        .map(str::to_lowercase)
        .collect();
    for tier in [
        TaskTier::Critical,
        TaskTier::Deep,
        TaskTier::Complex,
        TaskTier::Trivial,
        TaskTier::Light,
        TaskTier::Standard,
    ] {
        if high_risk && tier.model_tier() != ModelTier::Flagship {
            break;
        }
        let matched = rules
            .iter()
            .filter(|rule| !rule.is_pro() && rule.enabled && rule.tier == tier)
            .filter(|rule| {
                rule.match_keywords.iter().any(|keyword| {
                    let phrase = keyword.to_lowercase();
                    texts.iter().any(|text| has_phrase(text, &phrase))
                })
            })
            .min_by_key(|rule| rule.id == tier.id());
        if let Some(rule) = matched {
            return rule.clone();
        }
    }
    let tier = if high_risk
        && rules
            .iter()
            .any(|r| !r.is_pro() && r.enabled && r.id == "deep" && r.tier == TaskTier::Deep)
    {
        TaskTier::Deep
    } else if high_risk {
        TaskTier::Complex
    } else {
        TaskTier::Standard
    };
    rules
        .iter()
        .find(|rule| !rule.is_pro() && rule.enabled && rule.id == tier.id())
        .cloned()
        .unwrap_or_else(|| default_rule(tier))
}

/// Use structured task data as well as the configured keyword rules. Never
/// let a light keyword downgrade an escalated path or a large task.
pub(crate) fn resolve_task(
    rules: &[AutoRoutingRule],
    prompt: &str,
    policy: &crate::auto_router::AutoRoutePolicy,
) -> AutoRoutingRule {
    use crate::dispatch_eval::{resolve_risk, select_tier};
    let Some(task) = &policy.task else {
        let rule = resolve_tier(rules, prompt, &[], policy.is_high_risk);
        return match_chain(
            rules,
            prompt,
            &[],
            &policy.category,
            policy.ml_isolation() || crate::runner::targets::ml_work(prompt, &[]),
            rule,
        );
    };
    let tier = select_tier(task.task_kind, resolve_risk(task).0, task.effective_scope());
    let mut rule = resolve_tier(
        rules,
        prompt,
        task.paths(),
        policy.is_high_risk || tier == ModelTier::Flagship,
    );
    if tier == ModelTier::Lightweight
        && rule.tier == TaskTier::Standard
        && rule.id == TaskTier::Standard.id()
    {
        rule = rules
            .iter()
            .find(|r| r.enabled && !r.is_pro() && r.id == TaskTier::Light.id())
            .cloned()
            .unwrap_or_else(|| default_rule(TaskTier::Light));
    }
    match_chain(
        rules,
        prompt,
        task.paths(),
        &policy.category,
        policy.ml_isolation(),
        rule,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_tier_rules_and_legacy_complex_both_validate() {
        let legacy = default_rules();
        validate_rules(&legacy).unwrap();
        let modern = [
            TaskTier::Trivial,
            TaskTier::Light,
            TaskTier::Standard,
            TaskTier::Deep,
            TaskTier::Critical,
        ]
        .map(default_rule);
        validate_rules(&modern).unwrap();
        assert_eq!(
            resolve_rule(&modern, "trivial", &[], false).tier,
            TaskTier::Trivial
        );
        assert_eq!(
            resolve_rule(&modern, "trivial", &[], true).tier,
            TaskTier::Deep
        );
        assert_eq!(
            resolve_rule(&modern, "critical", &[], true).tier,
            TaskTier::Critical
        );
    }

    #[test]
    fn explicit_pins_keep_legacy_hydrogen_and_fable() {
        for (tier, model, provider) in [
            (
                TaskTier::Light,
                "gemini-4-hydrogen",
                ProviderKind::Antigravity,
            ),
            (TaskTier::Standard, "claude-fable-5-2", ProviderKind::Claude),
            (TaskTier::Complex, "claude-fable-5-2", ProviderKind::Claude),
        ] {
            let mut rule = default_rule(tier);
            rule.model = model.into();
            rule.validate().unwrap();
            assert_eq!(rule.pinned_provider(), Some(provider));
        }
    }

    #[test]
    fn skip_attempted_model_reports_only_a_real_removal() {
        let mut rule = ml_retry_rule(None);
        let pro = rule.pro.as_mut().unwrap();
        pro.primary = "claude-opus-5-5".into();
        pro.fallbacks = vec!["gpt-6.2-sol".into()];
        for (id, removed) in [
            ("gemini-helium", false),
            ("", false),
            ("claude-opus-5-6", true), // the successor that ran for the stored legacy ID
            ("claude-opus-5-6", false),
            ("gpt-6.2-sol", true),
        ] {
            assert_eq!(rule.skip_attempted_model(id), removed, "{id}");
        }
        assert!(rule.chain().all(str::is_empty));
        assert!(!default_rule(TaskTier::Light).skip_attempted_model("gpt-6-luna"));
    }

    #[test]
    fn pro_rules_round_trip_without_affecting_tier_selection() {
        let pro = serde_json::json!({
            "id": "code_review", "name": "Review code", "enabled": true,
            "task_match": "review|docs", "primary": "claude-opus-5-5",
            "fallbacks": ["gpt-6-sol", "claude-sonnet-5-5"], "offload": "bonsai",
            "priority": MAX_PRIORITY,
        });
        let mut rules = default_rules();
        rules.push(serde_json::from_value(pro.clone()).unwrap());
        validate_rules(&rules).unwrap();
        assert_eq!(serde_json::to_value(rules.last().unwrap()).unwrap(), pro);
        for high_risk in [false, true] {
            assert_eq!(
                resolve_rule(&rules, "docs", &[], high_risk).tier,
                resolve_rule(&default_rules(), "docs", &[], high_risk).tier
            );
        }
        for (field, value) in [
            ("primary", serde_json::json!("")),
            (
                "task_match",
                serde_json::json!(" ".repeat(MAX_TASK_MATCH_CHARS)),
            ),
            ("priority", serde_json::json!(MAX_PRIORITY + 1)),
            (
                "fallbacks",
                serde_json::json!(vec!["model"; MAX_FALLBACKS + 1]),
            ),
            (
                "offload",
                serde_json::json!("x".repeat(MAX_TARGET_BYTES + 1)),
            ),
            ("id", serde_json::json!("bad/id")),
        ] {
            let mut invalid = pro.clone();
            invalid[field] = value;
            let row = serde_json::from_value(invalid).unwrap();
            assert!(validate_rules_patch(&[row]).is_err(), "{field}");
        }
    }

    #[test]
    fn resolves_light_standard_and_complex_without_upgrading_unmatched_tasks() {
        let rules = default_rules();
        for (prompt, tier, effort) in [
            (
                "Tweak the CSS and add tests",
                TaskTier::Light,
                EffortLevel::Low,
            ),
            ("Run a delta re-check", TaskTier::Light, EffortLevel::Low),
            (
                "Review this implementation",
                TaskTier::Standard,
                EffortLevel::Medium,
            ),
            (
                "Summarize the discussion",
                TaskTier::Standard,
                EffortLevel::Medium,
            ),
            (
                "Update docs for a database migration",
                TaskTier::Complex,
                EffortLevel::High,
            ),
            (
                "Review preseason releaseNotes",
                TaskTier::Standard,
                EffortLevel::Medium,
            ),
        ] {
            let rule = resolve_rule(&rules, prompt, &[], false);
            assert_eq!((rule.tier, rule.effort), (tier, effort), "{prompt}");
        }
        assert_eq!(
            resolve_rule(&rules, "CSS tweak", &["src/auth.rs".into()], false).tier,
            TaskTier::Complex,
        );
        assert_eq!(
            resolve_rule(&rules, "Docs", &[], true).tier,
            TaskTier::Complex,
        );
    }

    #[test]
    fn enabled_custom_rules_apply_and_disabled_rules_are_skipped() {
        let mut rules = default_rules();
        rules.push(AutoRoutingRule {
            id: "copy-edit".into(),
            label: "Copy edit".into(),
            match_keywords: vec!["docs".into()],
            tier: TaskTier::Light,
            model: "gpt-6-luna".into(),
            effort: EffortLevel::Low,
            enabled: true,
            pro: None,
        });
        assert!(validate_rules(&rules).is_ok());
        assert_eq!(resolve_rule(&rules, "DOCS", &[], false).model, "gpt-6-luna");
        rules.last_mut().unwrap().enabled = false;
        assert_eq!(resolve_rule(&rules, "DOCS", &[], false).model, "auto");
        rules[0].enabled = false;
        assert_eq!(
            resolve_rule(&rules, "DOCS", &[], false).tier,
            TaskTier::Standard
        );

        rules[2].enabled = false;
        assert_eq!(
            resolve_rule(&rules, "Migration", &[], false).tier,
            TaskTier::Standard
        );
        assert_eq!(
            resolve_rule(&rules, "Migration", &[], true).tier,
            TaskTier::Complex
        );
    }
}
