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
    Light,
    Standard,
    Complex,
}

impl TaskTier {
    const ALL: [Self; 3] = [Self::Light, Self::Standard, Self::Complex];

    fn id(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Standard => "standard",
            Self::Complex => "complex",
        }
    }

    pub(crate) fn model_tier(self) -> ModelTier {
        match self {
            Self::Light => ModelTier::Lightweight,
            Self::Standard => ModelTier::MidWeight,
            Self::Complex => ModelTier::Flagship,
        }
    }

    fn default_effort(self) -> EffortLevel {
        match self {
            Self::Light => EffortLevel::Low,
            Self::Standard => EffortLevel::Medium,
            Self::Complex => EffortLevel::High,
        }
    }

    fn models(self) -> impl Iterator<Item = (ProviderKind, &'static str)> {
        [ProviderKind::Claude, ProviderKind::Codex, ProviderKind::Antigravity]
            .into_iter()
            .filter_map(move |provider| {
                model_for(provider, self.model_tier()).map(|(model, _)| (provider, model))
            })
            .chain(match self {
                Self::Standard => Some((ProviderKind::Codex, crate::dispatch_eval::TERRA_MODEL)),
                // Preserve existing explicit Sol pins after the flagship upgrade.
                Self::Complex => Some((ProviderKind::Codex, "gpt-6.2-sol")),
                Self::Light => Some((ProviderKind::Antigravity, "gemini-4-hydrogen")),
            })
            .chain(match self {
                // Preserve existing explicit Claude 5.5 pins after the 5.6 upgrade.
                Self::Standard => Some((ProviderKind::Claude, "claude-sonnet-5-5")),
                Self::Complex => Some((ProviderKind::Claude, "claude-opus-5-5")),
                Self::Light => None,
            })
            .chain((self != Self::Light).then_some((ProviderKind::Claude, "claude-fable-5-2")))
    }
}

pub(crate) fn model_choices() -> impl Serialize {
    TaskTier::ALL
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

/// The dashboard's model chain and offload policy are saved verbatim. These
/// rows must never participate in tier matching until dispatch supports them.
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
                enabled: false,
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
        if effort_rank(self.effort) > effort_rank(self.tier.default_effort()) {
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
    if TaskTier::ALL
        .into_iter()
        .any(|tier| !ids.contains(tier.id()))
    {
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
    let texts: Vec<_> = std::iter::once(prompt)
        .chain(paths.iter().map(String::as_str))
        .map(str::to_lowercase)
        .collect();
    for tier in [TaskTier::Complex, TaskTier::Light, TaskTier::Standard] {
        if high_risk && tier != TaskTier::Complex {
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
    let tier = if high_risk {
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
        return resolve_rule(rules, prompt, &[], policy.is_high_risk);
    };
    let tier = select_tier(task.task_kind, resolve_risk(task).0, task.effective_scope());
    let rule = resolve_rule(rules, prompt, task.paths(), policy.is_high_risk || tier == ModelTier::Flagship);
    if tier == ModelTier::Lightweight && rule.tier == TaskTier::Standard && rule.id == TaskTier::Standard.id() {
        return rules.iter().find(|r| r.enabled && !r.is_pro() && r.id == TaskTier::Light.id())
            .cloned().unwrap_or_else(|| default_rule(TaskTier::Light));
    }
    rule
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_pins_keep_legacy_hydrogen_fable_and_claude_55_alongside_56() {
        for (tier, model, provider) in [
            (TaskTier::Light, "gemini-4-hydrogen", ProviderKind::Antigravity),
            (TaskTier::Standard, "claude-sonnet-5-6", ProviderKind::Claude),
            (TaskTier::Standard, "claude-sonnet-5-5", ProviderKind::Claude),
            (TaskTier::Standard, "claude-fable-5-2", ProviderKind::Claude),
            (TaskTier::Complex, "claude-opus-5-6", ProviderKind::Claude),
            (TaskTier::Complex, "claude-opus-5-5", ProviderKind::Claude),
            (TaskTier::Complex, "claude-fable-5-2", ProviderKind::Claude),
        ] {
            let mut rule = default_rule(tier);
            rule.model = model.into();
            rule.validate().unwrap();
            assert_eq!(rule.pinned_provider(), Some(provider));
        }
        let choices = serde_json::to_value(model_choices()).unwrap();
        let standard = choices["standard"].as_array().unwrap();
        let complex = choices["complex"].as_array().unwrap();
        assert!(standard.contains(&serde_json::json!("claude-sonnet-5-6")));
        assert!(standard.contains(&serde_json::json!("claude-sonnet-5-5")));
        assert!(complex.contains(&serde_json::json!("claude-opus-5-6")));
        assert!(complex.contains(&serde_json::json!("claude-opus-5-5")));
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
                resolve_rule(&rules, "docs", &[], high_risk),
                resolve_rule(&default_rules(), "docs", &[], high_risk)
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
