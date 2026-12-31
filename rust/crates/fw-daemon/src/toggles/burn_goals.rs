//! Persisted burn time goals (`by_deadline` and `to_on_pace`) for providers and models.
use super::*;

/// Maximum number of configured burn time goals in [`ToggleState::burn_goals`].
pub const MAX_BURN_GOALS: usize = 64;
/// Default utilization target (%) for a burn time goal.
pub const DEFAULT_BURN_GOAL_TARGET_PCT: f64 = 95.0;
/// Minimum allowed utilization target (%) for a burn time goal.
pub const MIN_BURN_GOAL_TARGET_PCT: f64 = 1.0;
/// Maximum allowed utilization target (%) for a burn time goal.
pub const MAX_BURN_GOAL_TARGET_PCT: f64 = 100.0;
/// Maximum character count for a burn time goal's optional note.
pub const MAX_BURN_GOAL_NOTE_LEN: usize = 120;

fn default_target_pct() -> f64 {
    DEFAULT_BURN_GOAL_TARGET_PCT
}

/// Burn goal evaluation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BurnGoalMode {
    /// Burn until `target_pct` is met or `target_reset_at` arrives.
    ByDeadline,
    /// Burn until weekly utilization catches up to even pace (never past `target_pct` or 100%).
    ToOnPace,
}

/// Persisted burn time goal configuration for a canonical provider or model ID.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BurnTimeGoal {
    pub enabled: bool,
    pub mode: BurnGoalMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_reset_at: Option<String>,
    #[serde(default = "default_target_pct")]
    pub target_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Partial update payload for one burn time goal entry in `PATCH /v1/toggles`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BurnTimeGoalPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<BurnGoalMode>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub target_reset_at: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_pct: Option<f64>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub note: Option<Option<String>>,
}

/// Validate a burn goal map key (canonical provider key or model ID).
#[must_use]
pub fn validate_burn_goal_key(key: &str) -> bool {
    validate_provider_key(key) || validate_model_id(key)
}

fn validate_target_pct(pct: f64) -> bool {
    pct.is_finite() && (MIN_BURN_GOAL_TARGET_PCT..=MAX_BURN_GOAL_TARGET_PCT).contains(&pct)
}

fn validate_deadline_str(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty() && DateTime::parse_from_rfc3339(trimmed).is_ok()
}

fn validate_note_str(note: &str) -> bool {
    note.chars().count() <= MAX_BURN_GOAL_NOTE_LEN && !note.chars().any(char::is_control)
}

impl BurnTimeGoal {
    /// Parse `target_reset_at` as UTC when present and valid RFC 3339.
    #[must_use]
    pub fn parsed_deadline(&self) -> Option<DateTime<Utc>> {
        self.target_reset_at
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
    }

    /// Validate fields and mode invariants.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if !validate_target_pct(self.target_pct) {
            return Err(ToggleError::InvalidInput("invalid_burn_goal_target_pct"));
        }
        match (self.mode, self.target_reset_at.as_deref()) {
            (BurnGoalMode::ByDeadline, None) => {
                return Err(ToggleError::InvalidInput("missing_burn_goal_deadline"));
            }
            (_, Some(raw)) if !validate_deadline_str(raw) => {
                return Err(ToggleError::InvalidInput("invalid_burn_goal_deadline"));
            }
            _ => {}
        }
        if let Some(ref note) = self.note
            && !validate_note_str(note)
        {
            return Err(ToggleError::InvalidInput("invalid_burn_goal_note"));
        }
        Ok(())
    }
}

impl BurnTimeGoalPatch {
    /// Validate individual supplied fields before merging against stored state.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if let Some(pct) = self.target_pct
            && !validate_target_pct(pct)
        {
            return Err(ToggleError::InvalidInput("invalid_burn_goal_target_pct"));
        }
        if let Some(Some(ref raw)) = self.target_reset_at
            && !validate_deadline_str(raw)
        {
            return Err(ToggleError::InvalidInput("invalid_burn_goal_deadline"));
        }
        if self.mode == Some(BurnGoalMode::ByDeadline)
            && matches!(self.target_reset_at, Some(None))
        {
            return Err(ToggleError::InvalidInput("missing_burn_goal_deadline"));
        }
        if let Some(Some(ref note)) = self.note
            && !validate_note_str(note)
        {
            return Err(ToggleError::InvalidInput("invalid_burn_goal_note"));
        }
        Ok(())
    }

    /// Merge this patch over an existing stored goal (or create a new one).
    pub(super) fn merge(&self, existing: Option<&BurnTimeGoal>) -> Result<BurnTimeGoal, ToggleError> {
        let mode = self
            .mode
            .or_else(|| existing.map(|g| g.mode))
            .ok_or(ToggleError::InvalidInput("missing_burn_goal_mode"))?;
        let enabled = self
            .enabled
            .or_else(|| existing.map(|g| g.enabled))
            .unwrap_or(true);
        let target_reset_at = match &self.target_reset_at {
            Some(Some(raw)) => Some(raw.trim().to_owned()),
            Some(None) => None,
            None => existing.and_then(|g| g.target_reset_at.clone()),
        };
        let target_pct = normalize_zero(
            self.target_pct
                .or_else(|| existing.map(|g| g.target_pct))
                .unwrap_or(DEFAULT_BURN_GOAL_TARGET_PCT),
        );
        let note = match &self.note {
            Some(Some(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                }
            }
            Some(None) => None,
            None => existing.and_then(|g| g.note.clone()),
        };
        let goal = BurnTimeGoal {
            enabled,
            mode,
            target_reset_at,
            target_pct,
            note,
        };
        goal.validate()?;
        Ok(goal)
    }
}

pub(super) fn validate_burn_goals_map(
    goals: &BTreeMap<String, BurnTimeGoal>,
) -> Result<(), ToggleError> {
    if goals.len() > MAX_BURN_GOALS {
        return Err(ToggleError::InvalidInput("too_many_burn_goals"));
    }
    for (key, goal) in goals {
        if !validate_burn_goal_key(key) {
            return Err(ToggleError::InvalidInput("invalid_burn_goal_key"));
        }
        goal.validate()?;
    }
    Ok(())
}

pub(super) fn validate_burn_goals_patch(
    patch: &BTreeMap<String, Option<BurnTimeGoalPatch>>,
) -> Result<(), ToggleError> {
    if patch.len() > MAX_BURN_GOALS {
        return Err(ToggleError::InvalidInput("too_many_burn_goals"));
    }
    for (key, maybe_goal) in patch {
        if !validate_burn_goal_key(key) {
            return Err(ToggleError::InvalidInput("invalid_burn_goal_key"));
        }
        if let Some(goal_patch) = maybe_goal {
            goal_patch.validate()?;
        }
    }
    Ok(())
}

pub(super) fn apply_burn_goals_patch(
    goals: &mut BTreeMap<String, BurnTimeGoal>,
    patch: &BTreeMap<String, Option<BurnTimeGoalPatch>>,
) -> Result<(), ToggleError> {
    for (key, maybe_patch) in patch {
        match maybe_patch {
            None => {
                goals.remove(key);
            }
            Some(goal_patch) => {
                let merged = goal_patch.merge(goals.get(key))?;
                goals.insert(key.clone(), merged);
            }
        }
    }
    if goals.len() > MAX_BURN_GOALS {
        return Err(ToggleError::InvalidInput("too_many_burn_goals"));
    }
    Ok(())
}
