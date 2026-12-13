use super::{AutoPolicyError, BTreeSet, Deserialize, Serialize};

pub const MIN_REVIEW_MODEL_FAMILIES: usize = 1;
pub const MAX_REVIEW_MODEL_FAMILIES: usize = 32;
pub const MAX_MODEL_FAMILY_LEN: usize = 64;
pub const MIN_REVIEWER_COUNT: u32 = 1;
pub const DEFAULT_REVIEWER_COUNT: u32 = 3;
pub const MAX_REVIEWER_COUNT: u32 = 9;
pub const MIN_REVIEW_ROUNDS: u32 = 1;
pub const DEFAULT_REVIEW_ROUNDS: u32 = 3;
pub const MAX_REVIEW_ROUNDS: u32 = 10;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewOptions {
    pub model_families: Vec<String>,
    pub reviewer_count: u32,
    pub max_review_rounds: u32,
}

impl Default for ReviewOptions {
    fn default() -> Self {
        Self {
            model_families: ["openai", "google", "anthropic"].map(String::from).into(),
            reviewer_count: DEFAULT_REVIEWER_COUNT,
            max_review_rounds: DEFAULT_REVIEW_ROUNDS,
        }
    }
}

impl ReviewOptions {
    pub(super) fn normalize(&mut self) {
        let mut seen = BTreeSet::new();
        self.model_families.retain_mut(|name| {
            *name = name.trim().to_ascii_lowercase();
            seen.insert(name.clone())
        });
    }

    pub(super) fn validate(&self) -> Result<(), AutoPolicyError> {
        let mut seen = BTreeSet::new();
        if !(MIN_REVIEW_MODEL_FAMILIES..=MAX_REVIEW_MODEL_FAMILIES)
            .contains(&self.model_families.len())
            || self.model_families.iter().any(|name| {
                name.is_empty()
                    || name.len() > MAX_MODEL_FAMILY_LEN
                    || !seen.insert(name)
                    || !name.bytes().enumerate().all(|(i, b)| {
                        b.is_ascii_lowercase()
                            || b.is_ascii_digit()
                            || (i > 0 && matches!(b, b'.' | b'_' | b'-'))
                    })
            })
        {
            return Err(AutoPolicyError::InvalidInput(
                "invalid_review_model_families",
            ));
        }
        if !(MIN_REVIEWER_COUNT..=MAX_REVIEWER_COUNT).contains(&self.reviewer_count) {
            return Err(AutoPolicyError::InvalidInput("invalid_reviewer_count"));
        }
        if !(MIN_REVIEW_ROUNDS..=MAX_REVIEW_ROUNDS).contains(&self.max_review_rounds) {
            return Err(AutoPolicyError::InvalidInput("invalid_max_review_rounds"));
        }
        Ok(())
    }
}
