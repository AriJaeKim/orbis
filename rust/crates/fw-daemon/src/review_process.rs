//! FW review process settings: a global on/off switch, per-scope overrides and
//! editable review profiles (built-in profiles are editable and resettable,
//! custom profiles can be created and deleted). This module holds the schema,
//! the seeded default, validation and scope resolution. HTTP and persistence
//! live in `review_process_routes`.
use crate::ports::review::valid_id;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Version of the persisted `review-process.json` document.
pub(crate) const SCHEMA_VERSION: u32 = 1;
/// Scopes every installation shows, even before any profile lists them.
pub(crate) const KNOWN_SCOPES: [&str; 4] = ["plan", "pr_low_risk", "pr_high_risk", "release"];
/// Effort names accepted for a reviewer (same set the provider ingest uses).
pub(crate) const EFFORTS: [&str; 8] = crate::ports::review::CANONICAL_EFFORT_LEVELS;
pub(crate) const MAX_PROFILES: usize = 32;
pub(crate) const MAX_REVIEWERS: usize = 16;
pub(crate) const MAX_SCOPES: usize = 16;
pub(crate) const MAX_LABEL: usize = 128;
/// Reviewer weights must be finite, strictly positive and at most this value.
pub(crate) const MAX_WEIGHT: f64 = 10.0;
pub(crate) const DEFAULT_PROFILE_ID: &str = "three-model-blind";
const DEFAULT_PROFILE_NAME: &str = "3-Model Blind Review";
const DEFAULT_QUORUM: u32 = 2;
pub(crate) const DEFAULT_EFFORT: &str = "high";
pub(crate) const DELTA_RECHECK_EFFORT: &str = "low";
pub(crate) const DELTA_RECHECK_MAX_COMMITS: u32 = 5;
pub(crate) const DELTA_RECHECK_MAX_FILES: usize = 10;
pub(crate) const DELTA_RECHECK_MAX_CHANGED_LINES: usize = 400;
/// The owner's standing rule: (id, label, provider, model, weight).
const SEED_REVIEWERS: [(&str, &str, &str, &str, f64); 3] = [
    ("astra", "Astra 6.3", "codex", "gpt-6.3-astra", 1.5),
    ("neon", "Blind Neon", "antigravity", "gemini-4-neon", 1.0),
    ("opus", "Opus", "claude", "claude-opus-5-6", 0.75),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reviewer {
    pub id: String,
    pub label: String,
    pub provider: String,
    pub model: String,
    pub effort: String,
    pub weight: f64,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub blind_mode: bool,
    pub quorum_required: u32,
    pub scopes: Vec<String>,
    pub reviewers: Vec<Reviewer>,
    /// Server-owned: true only for seeded profiles (DELETE resets them).
    #[serde(default)]
    pub built_in: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScopeOverride {
    /// `false` turns review off for this scope even when the global switch is on.
    pub enabled: bool,
    /// Optional profile to use for this scope instead of scope matching.
    #[serde(default)]
    pub profile_id: Option<String>,
}

/// Top-level switches editable through `PUT /v1/review-process`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    pub enabled: bool,
    pub default_profile: String,
    #[serde(default)]
    pub scope_overrides: BTreeMap<String, ScopeOverride>,
}

/// The persisted document. What is on disk is exactly what GET returns
/// (plus the derived `resolved` map).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Document {
    pub schema_version: u32,
    pub revision: u64,
    #[serde(flatten)]
    pub settings: Settings,
    pub profiles: Vec<Profile>,
}

/// Validation failure: a stable code plus the offending field name.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Invalid {
    pub code: &'static str,
    pub field: &'static str,
}
fn bad(code: &'static str, field: &'static str) -> Invalid {
    Invalid { code, field }
}

pub(crate) fn seeded_profiles() -> Vec<Profile> {
    vec![Profile {
        id: DEFAULT_PROFILE_ID.into(),
        name: DEFAULT_PROFILE_NAME.into(),
        enabled: true,
        blind_mode: true,
        quorum_required: DEFAULT_QUORUM,
        scopes: KNOWN_SCOPES.iter().map(|s| (*s).into()).collect(),
        reviewers: SEED_REVIEWERS
            .iter()
            .map(|&(id, label, provider, model, weight)| Reviewer {
                id: id.into(),
                label: label.into(),
                provider: provider.into(),
                model: model.into(),
                effort: DEFAULT_EFFORT.into(),
                weight,
                enabled: true,
            })
            .collect(),
        built_in: true,
    }]
}

pub(crate) fn is_seeded(id: &str) -> bool {
    seeded_profiles().iter().any(|p| p.id == id)
}

/// The document used before anything is saved. New FW features start off
/// (standing grant: default-off on creation); the seeded profile is ready.
pub(crate) fn default_document() -> Document {
    Document {
        schema_version: SCHEMA_VERSION,
        revision: 0,
        settings: Settings {
            enabled: false,
            default_profile: DEFAULT_PROFILE_ID.into(),
            scope_overrides: BTreeMap::new(),
        },
        profiles: seeded_profiles(),
    }
}

fn label(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= MAX_LABEL && !s.chars().any(char::is_control)
}

impl Reviewer {
    fn validate(&self) -> Result<(), Invalid> {
        let checks: [(bool, &'static str); 6] = [
            (valid_id(&self.id), "reviewers.id"),
            (label(&self.label), "reviewers.label"),
            (valid_id(&self.provider), "reviewers.provider"),
            (label(&self.model), "reviewers.model"),
            (EFFORTS.contains(&self.effort.as_str()), "reviewers.effort"),
            (
                self.weight.is_finite() && self.weight > 0.0 && self.weight <= MAX_WEIGHT,
                "reviewers.weight",
            ),
        ];
        match checks.iter().find(|(ok, _)| !ok) {
            Some(&(_, field)) => Err(bad("invalid_review_profile", field)),
            None => Ok(()),
        }
    }
}

impl Profile {
    /// Checks one profile on its own. `built_in` must match the seed list.
    pub(crate) fn validate(&self) -> Result<(), Invalid> {
        let invalid = |field| Err(bad("invalid_review_profile", field));
        if !valid_id(&self.id) {
            return invalid("id");
        }
        if !label(&self.name) {
            return invalid("name");
        }
        if self.built_in != is_seeded(&self.id) {
            return invalid("built_in");
        }
        if self.scopes.len() > MAX_SCOPES || !self.scopes.iter().all(|s| valid_id(s)) {
            return invalid("scopes");
        }
        if has_duplicates(self.scopes.iter().map(String::as_str)) {
            return invalid("scopes");
        }
        if self.reviewers.is_empty() || self.reviewers.len() > MAX_REVIEWERS {
            return invalid("reviewers");
        }
        if has_duplicates(self.reviewers.iter().map(|r| r.id.as_str())) {
            return invalid("reviewers.id");
        }
        self.reviewers.iter().try_for_each(Reviewer::validate)?;
        let active = self.reviewers.iter().filter(|r| r.enabled).count();
        let quorum = usize::try_from(self.quorum_required).unwrap_or(usize::MAX);
        if quorum == 0 || quorum > active {
            return invalid("quorum_required");
        }
        Ok(())
    }

    /// Sum of enabled reviewer weights; shown in the UI as transparency only.
    pub(crate) fn enabled_weight(&self) -> f64 {
        self.reviewers
            .iter()
            .filter(|r| r.enabled)
            .map(|r| r.weight)
            .sum()
    }
}

fn has_duplicates<'a>(items: impl Iterator<Item = &'a str>) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    items.into_iter().any(|s| !seen.insert(s))
}

impl Document {
    /// A revision must never be reused, including when the counter is exhausted.
    pub(crate) fn advance_revision(&mut self) -> Result<(), Invalid> {
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| bad("review_process_revision_overflow", "revision"))?;
        Ok(())
    }

    /// Checks the whole document, including cross references.
    pub(crate) fn validate(&self) -> Result<(), Invalid> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(bad("unsupported_schema_version", "schema_version"));
        }
        if self.profiles.len() > MAX_PROFILES + seeded_profiles().len() {
            return Err(bad("review_profile_limit", "profiles"));
        }
        if has_duplicates(self.profiles.iter().map(|p| p.id.as_str())) {
            return Err(bad("review_profile_id_taken", "profiles.id"));
        }
        self.profiles.iter().try_for_each(Profile::validate)?;
        self.settings.validate(&self.profiles)
    }

    pub(crate) fn profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    /// Every scope worth showing: known scopes, scopes named by profiles and
    /// overridden scopes, in a stable order.
    pub(crate) fn scopes(&self) -> Vec<String> {
        let mut out: Vec<String> = KNOWN_SCOPES.iter().map(|s| (*s).into()).collect();
        let extra = self
            .profiles
            .iter()
            .flat_map(|p| p.scopes.iter())
            .chain(self.settings.scope_overrides.keys());
        for scope in extra {
            if !out.contains(scope) {
                out.push(scope.clone());
            }
        }
        out
    }

    /// Which profile reviews `scope`, or why none does. Order: global switch,
    /// scope override (off / pinned profile), then the default profile, then
    /// the first enabled profile listing the scope.
    pub(crate) fn resolve(&self, scope: &str) -> Resolution {
        let off = |reason| Resolution {
            enabled: false,
            profile_id: None,
            reason,
        };
        if !self.settings.enabled {
            return off("review_process_disabled");
        }
        let pinned = self.settings.scope_overrides.get(scope);
        if pinned.is_some_and(|o| !o.enabled) {
            return off("scope_disabled");
        }
        let candidate = match pinned.and_then(|o| o.profile_id.as_deref()) {
            Some(id) => self.profile(id),
            None => std::iter::once(self.settings.default_profile.as_str())
                .filter_map(|id| self.profile(id))
                .chain(&self.profiles)
                .find(|p| p.enabled && p.scopes.iter().any(|s| s == scope)),
        };
        match candidate {
            Some(p) if p.enabled => Resolution {
                enabled: true,
                profile_id: Some(p.id.clone()),
                reason: if pinned.is_some() {
                    "scope_override"
                } else {
                    "scope_match"
                },
            },
            Some(_) => off("profile_disabled"),
            None => off("no_matching_profile"),
        }
    }
}

impl Settings {
    pub(crate) fn validate(&self, profiles: &[Profile]) -> Result<(), Invalid> {
        let exists = |id: &str| profiles.iter().any(|p| p.id == id);
        if !exists(&self.default_profile) {
            return Err(bad("review_profile_not_found", "default_profile"));
        }
        if self.scope_overrides.len() > MAX_SCOPES {
            return Err(bad("invalid_review_settings", "scope_overrides"));
        }
        for (scope, o) in &self.scope_overrides {
            if !valid_id(scope) {
                return Err(bad("invalid_review_settings", "scope_overrides"));
            }
            if o.profile_id.as_deref().is_some_and(|id| !exists(id)) {
                return Err(bad(
                    "review_profile_not_found",
                    "scope_overrides.profile_id",
                ));
            }
        }
        Ok(())
    }

    /// True when deleting `id` would leave a dangling reference.
    pub(crate) fn references(&self, id: &str) -> bool {
        self.default_profile == id
            || self
                .scope_overrides
                .values()
                .any(|o| o.profile_id.as_deref() == Some(id))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Resolution {
    pub enabled: bool,
    pub profile_id: Option<String>,
    pub reason: &'static str,
}

/// Inputs describing a follow-up (R2+) review relative to a previously reviewed head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeltaRecheckContext<'a> {
    pub prev_reviewed_head: Option<&'a str>,
    pub current_head: &'a str,
    pub prev_head_is_ancestor: bool,
    pub commit_count: u32,
    pub changed_files: usize,
    pub changed_lines: usize,
}

/// Effective reviewer effort for a review round.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct EffortDecision {
    pub effort: String,
    pub delta_recheck: bool,
    pub reason: &'static str,
}

/// Selects `low` effort when only targeted fix commits sit atop a previously
/// reviewed head (R2+ delta re-check), otherwise keeps the configured effort.
pub(crate) fn effective_effort_for_round(
    configured_effort: &str,
    ctx: &DeltaRecheckContext<'_>,
) -> EffortDecision {
    let base_effort = if EFFORTS.contains(&configured_effort) {
        configured_effort
    } else {
        DEFAULT_EFFORT
    };
    let full = |reason| EffortDecision {
        effort: base_effort.into(),
        delta_recheck: false,
        reason,
    };
    let Some(prev) = ctx
        .prev_reviewed_head
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return full("initial_review");
    };
    if prev == ctx.current_head.trim() {
        return EffortDecision {
            effort: DELTA_RECHECK_EFFORT.into(),
            delta_recheck: true,
            reason: "unchanged_head",
        };
    }
    if !ctx.prev_head_is_ancestor {
        return full("non_linear_history");
    }
    if ctx.commit_count == 0 {
        return full("missing_delta_commits");
    }
    if ctx.commit_count <= DELTA_RECHECK_MAX_COMMITS
        && ctx.changed_files <= DELTA_RECHECK_MAX_FILES
        && ctx.changed_lines <= DELTA_RECHECK_MAX_CHANGED_LINES
    {
        return EffortDecision {
            effort: DELTA_RECHECK_EFFORT.into(),
            delta_recheck: true,
            reason: "targeted_delta_recheck",
        };
    }
    full("delta_exceeds_recheck_bounds")
}

impl Reviewer {
    /// Resolves this reviewer's effective effort for a review round.
    #[cfg(test)]
    pub(crate) fn effort_for_round(&self, ctx: &DeltaRecheckContext<'_>) -> EffortDecision {
        effective_effort_for_round(&self.effort, ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Mutation = fn(&mut Profile);

    fn doc_on() -> Document {
        let mut d = default_document();
        d.settings.enabled = true;
        d
    }

    #[test]
    fn seed_matches_standing_rule() {
        let d = default_document();
        assert_eq!(d.validate(), Ok(()));
        assert!(!d.settings.enabled, "new FW features default off");
        let p = &d.profiles[0];
        assert!(p.blind_mode && p.enabled && p.built_in);
        assert_eq!(p.quorum_required, DEFAULT_QUORUM);
        let got: Vec<_> = p
            .reviewers
            .iter()
            .map(|r| (r.model.as_str(), r.weight))
            .collect();
        assert_eq!(
            got,
            [
                ("gpt-6.3-astra", 1.5),
                ("gemini-4-neon", 1.0),
                ("claude-opus-5-6", 0.75)
            ]
        );
        assert_eq!(p.scopes, KNOWN_SCOPES);
    }

    #[test]
    fn stored_opus_5_5_entry_remains_valid() {
        let mut d = default_document();
        assert_eq!(d.profiles[0].reviewers[2].model, "claude-opus-5-6");
        d.profiles[0].reviewers[2].model = "claude-opus-5-5".into();
        let json = serde_json::to_string(&d).expect("serialize legacy doc");
        let parsed: Document = serde_json::from_str(&json).expect("deserialize legacy doc");
        assert_eq!(parsed.validate(), Ok(()));
        assert_eq!(parsed.profiles[0].reviewers[2].model, "claude-opus-5-5");
    }

    #[test]
    fn profile_validation_names_the_field() {
        let base = seeded_profiles().remove(0);
        let cases: Vec<(&str, Mutation)> = vec![
            ("id", |p| p.id = "../x".into()),
            ("name", |p| p.name = " ".into()),
            ("built_in", |p| p.built_in = false),
            ("scopes", |p| p.scopes = vec!["plan".into(), "plan".into()]),
            ("reviewers", |p| p.reviewers.clear()),
            ("reviewers.id", |p| p.reviewers[1].id = "astra".into()),
            ("reviewers.effort", |p| {
                p.reviewers[0].effort = "turbo".into()
            }),
            ("reviewers.weight", |p| p.reviewers[0].weight = 0.0),
            ("reviewers.weight", |p| p.reviewers[0].weight = f64::NAN),
            ("reviewers.weight", |p| {
                p.reviewers[0].weight = MAX_WEIGHT * 2.0
            }),
            ("reviewers.model", |p| p.reviewers[0].model = "a\nb".into()),
            ("quorum_required", |p| p.quorum_required = 0),
            ("quorum_required", |p| p.quorum_required = 4),
            ("quorum_required", |p| {
                p.reviewers[0].enabled = false;
                p.reviewers[1].enabled = false;
            }),
        ];
        for (field, mutate) in cases {
            let mut p = base.clone();
            mutate(&mut p);
            assert_eq!(p.validate().unwrap_err().field, field);
        }
        assert!((base.enabled_weight() - 3.25).abs() < f64::EPSILON);
    }

    #[test]
    fn resolution_honours_switch_overrides_and_scopes() {
        let d = default_document();
        assert_eq!(d.resolve("plan").reason, "review_process_disabled");
        let mut d = doc_on();
        assert_eq!(
            d.resolve("plan").profile_id.as_deref(),
            Some(DEFAULT_PROFILE_ID)
        );
        assert_eq!(d.resolve("hotfix").reason, "no_matching_profile");
        let mut custom = d.profiles[0].clone();
        custom.id = "solo".into();
        custom.built_in = false;
        custom.quorum_required = 1;
        custom.scopes = vec!["hotfix".into()];
        d.profiles.push(custom);
        assert_eq!(d.resolve("hotfix").profile_id.as_deref(), Some("solo"));
        d.settings.scope_overrides.insert(
            "release".into(),
            ScopeOverride {
                enabled: true,
                profile_id: Some("solo".into()),
            },
        );
        let r = d.resolve("release");
        assert_eq!(
            (r.profile_id.as_deref(), r.reason),
            (Some("solo"), "scope_override")
        );
        d.settings.scope_overrides.insert(
            "plan".into(),
            ScopeOverride {
                enabled: false,
                profile_id: None,
            },
        );
        assert_eq!(d.resolve("plan").reason, "scope_disabled");
        d.profiles[1].enabled = false;
        assert_eq!(d.resolve("release").reason, "profile_disabled");
        assert_eq!(d.validate(), Ok(()));
        assert!(d.settings.references("solo"));
        assert!(d.scopes().contains(&"hotfix".to_string()));
    }

    #[test]
    fn document_validation_checks_references_and_schema() {
        let mut d = doc_on();
        d.settings.default_profile = "missing".into();
        assert_eq!(d.validate().unwrap_err().field, "default_profile");
        let mut d = doc_on();
        d.schema_version = SCHEMA_VERSION + 1;
        assert_eq!(d.validate().unwrap_err().code, "unsupported_schema_version");
        let mut d = doc_on();
        d.profiles.push(d.profiles[0].clone());
        assert_eq!(d.validate().unwrap_err().code, "review_profile_id_taken");
        let mut d = doc_on();
        d.settings.scope_overrides.insert(
            "plan".into(),
            ScopeOverride {
                enabled: true,
                profile_id: Some("nope".into()),
            },
        );
        assert_eq!(
            d.validate().unwrap_err().field,
            "scope_overrides.profile_id"
        );
    }

    #[test]
    fn delta_recheck_effort_uses_low_for_targeted_fix_commits() {
        let reviewer = &seeded_profiles()[0].reviewers[2];
        assert_eq!(reviewer.model, "claude-opus-5-6");

        let targeted = DeltaRecheckContext {
            prev_reviewed_head: Some("1111111111111111111111111111111111111111"),
            current_head: "2222222222222222222222222222222222222222",
            prev_head_is_ancestor: true,
            commit_count: 2,
            changed_files: 3,
            changed_lines: 64,
        };
        assert_eq!(
            reviewer.effort_for_round(&targeted),
            EffortDecision {
                effort: DELTA_RECHECK_EFFORT.into(),
                delta_recheck: true,
                reason: "targeted_delta_recheck",
            }
        );

        let unchanged = DeltaRecheckContext {
            current_head: "1111111111111111111111111111111111111111",
            commit_count: 0,
            changed_files: 0,
            changed_lines: 0,
            ..targeted.clone()
        };
        assert_eq!(
            reviewer.effort_for_round(&unchanged),
            EffortDecision {
                effort: DELTA_RECHECK_EFFORT.into(),
                delta_recheck: true,
                reason: "unchanged_head",
            }
        );
    }

    #[test]
    fn delta_recheck_effort_falls_back_to_configured_effort_when_unsafe() {
        let reviewer = &seeded_profiles()[0].reviewers[0];
        let base = DeltaRecheckContext {
            prev_reviewed_head: Some("1111111111111111111111111111111111111111"),
            current_head: "2222222222222222222222222222222222222222",
            prev_head_is_ancestor: true,
            commit_count: 1,
            changed_files: 1,
            changed_lines: 10,
        };

        let initial = DeltaRecheckContext {
            prev_reviewed_head: None,
            ..base.clone()
        };
        assert_eq!(
            reviewer.effort_for_round(&initial),
            EffortDecision {
                effort: "high".into(),
                delta_recheck: false,
                reason: "initial_review",
            }
        );

        let rebased = DeltaRecheckContext {
            prev_head_is_ancestor: false,
            ..base.clone()
        };
        assert_eq!(
            reviewer.effort_for_round(&rebased),
            EffortDecision {
                effort: "high".into(),
                delta_recheck: false,
                reason: "non_linear_history",
            }
        );

        let oversized = DeltaRecheckContext {
            changed_lines: DELTA_RECHECK_MAX_CHANGED_LINES + 1,
            ..base
        };
        assert_eq!(
            reviewer.effort_for_round(&oversized),
            EffortDecision {
                effort: "high".into(),
                delta_recheck: false,
                reason: "delta_exceeds_recheck_bounds",
            }
        );

        // Unknown configured effort safely normalizes to DEFAULT_EFFORT.
        assert_eq!(
            effective_effort_for_round("invalid", &initial).effort,
            DEFAULT_EFFORT
        );
    }

    /// The Python side runs the same table, so neither side can change alone.
    #[test]
    fn effort_decisions_match_the_table_shared_with_review_brief() {
        let source = include_str!("../../../../tests/test_review_effort_parity.py");
        let table = source
            .split_once("VECTORS_JSON = \"\"\"")
            .and_then(|(_, rest)| rest.split_once("\"\"\""))
            .expect("shared vector table")
            .0;
        let vectors: Vec<serde_json::Value> = serde_json::from_str(table).unwrap();
        assert!(vectors.len() >= 12);
        for vector in &vectors {
            let count = |key: &str| vector[key].as_u64().unwrap() as usize;
            let decision = effective_effort_for_round(
                DEFAULT_EFFORT,
                &DeltaRecheckContext {
                    prev_reviewed_head: vector["prev"].as_str(),
                    current_head: vector["head"].as_str().unwrap(),
                    prev_head_is_ancestor: vector["ancestor"].as_bool().unwrap(),
                    commit_count: count("commits") as u32,
                    changed_files: count("files"),
                    changed_lines: count("lines"),
                },
            );
            assert_eq!(
                serde_json::json!([decision.effort, decision.delta_recheck, decision.reason]),
                vector["expect"],
                "{vector}"
            );
        }
    }
}
