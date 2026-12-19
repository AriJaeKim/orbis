use super::*;

fn default_min_distinct_families() -> u8 {
    MIN_MULTI_FAMILY_DISTINCT_FAMILIES
}

/// Opt-in governance rule: auto-approve when multiple distinct agent families sign off
/// with adversarial reviews that fix found flaws.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiFamilyApprovalConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_min_distinct_families")]
    pub min_distinct_families: u8,
    #[serde(default = "default_true")]
    pub require_adversarial: bool,
    #[serde(default = "default_true")]
    pub require_flaws_fixed: bool,
}

impl Default for MultiFamilyApprovalConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            min_distinct_families: MIN_MULTI_FAMILY_DISTINCT_FAMILIES,
            require_adversarial: true,
            require_flaws_fixed: true,
        }
    }
}

impl MultiFamilyApprovalConfig {
    /// Validate `min_distinct_families` is within `2..=5`.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if !(MIN_MULTI_FAMILY_DISTINCT_FAMILIES..=MAX_MULTI_FAMILY_DISTINCT_FAMILIES)
            .contains(&self.min_distinct_families)
        {
            return Err(ToggleError::InvalidInput("invalid_min_distinct_families"));
        }
        Ok(())
    }
}

/// Partial update payload for `multi_family_approval` in `POST` / `PATCH /v1/toggles`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiFamilyApprovalPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub min_distinct_families: Option<u8>,
    #[serde(default)]
    pub require_adversarial: Option<bool>,
    #[serde(default)]
    pub require_flaws_fixed: Option<bool>,
}

impl MultiFamilyApprovalPatch {
    /// Validate supplied `min_distinct_families` (`2..=5`).
    pub fn validate(&self) -> Result<(), ToggleError> {
        if let Some(min_families) = self.min_distinct_families
            && !(MIN_MULTI_FAMILY_DISTINCT_FAMILIES..=MAX_MULTI_FAMILY_DISTINCT_FAMILIES)
                .contains(&min_families)
        {
            return Err(ToggleError::InvalidInput("invalid_min_distinct_families"));
        }
        Ok(())
    }
}

/// Single adversarial review sign-off for a specific commit SHA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdversarialReviewSignOff {
    pub reviewer_family: String,
    pub head_sha: String,
    pub verdict_accept: bool,
    pub adversarial: bool,
    pub flaws_found: u32,
    pub flaws_fixed: u32,
    pub unresolved_blocking_flaws: u32,
}

/// Deterministic fail-closed decision from [`evaluate_multi_family_approval`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiFamilyApprovalDecision {
    pub approved: bool,
    pub distinct_families: Vec<String>,
    pub reason: &'static str,
}

/// Map a raw provider or model identifier to its canonical agent family.
///
/// Unknown, empty, or ambiguous multi-family identifiers return `None` and are never counted.
#[must_use]
pub fn canonical_agent_family(raw: &str) -> Option<&'static str> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let mut matched: Option<&'static str> = None;
    for token in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        if token.is_empty() {
            continue;
        }
        let family = if token.starts_with("claude")
            || token.starts_with("anthropic")
            || token.starts_with("opus")
            || token.starts_with("sonnet")
            || token.starts_with("haiku")
            || token.starts_with("fable")
        {
            Some("claude")
        } else if token.starts_with("codex")
            || token.starts_with("openai")
            || token.starts_with("gpt")
            || matches!(token, "o1" | "o3" | "o4" | "astra" | "sol" | "terra" | "luna")
        {
            Some("codex")
        } else if token.starts_with("gemini")
            || token.starts_with("antigravity")
            || token.starts_with("neon")
            || token.starts_with("hydrogen")
            || token.starts_with("agy")
            || token.starts_with("google")
            || token.starts_with("carbon")
        {
            Some("gemini")
        } else if token.starts_with("qwen")
            || token.starts_with("llama")
            || token.starts_with("local")
            || token.starts_with("colab")
            || token.starts_with("ollama")
            || token.starts_with("bonsai")
        {
            Some("local_open")
        } else {
            None
        };
        if let Some(fam) = family {
            match matched {
                None => matched = Some(fam),
                Some(prev) if prev == fam => {}
                Some(_) => return None,
            }
        }
    }
    matched
}

/// Evaluate whether `signoffs` satisfy the opt-in multi-family adversarial approval policy
/// for `target_head_sha`. Always fails closed.
#[must_use]
pub fn evaluate_multi_family_approval(
    cfg: &MultiFamilyApprovalConfig,
    target_head_sha: &str,
    signoffs: &[AdversarialReviewSignOff],
) -> MultiFamilyApprovalDecision {
    if !cfg.enabled {
        return MultiFamilyApprovalDecision {
            approved: false,
            distinct_families: Vec::new(),
            reason: "option_disabled",
        };
    }
    if !(MIN_MULTI_FAMILY_DISTINCT_FAMILIES..=MAX_MULTI_FAMILY_DISTINCT_FAMILIES)
        .contains(&cfg.min_distinct_families)
    {
        return MultiFamilyApprovalDecision {
            approved: false,
            distinct_families: Vec::new(),
            reason: "invalid_min_distinct_families",
        };
    }
    let target = target_head_sha.trim();
    if target.is_empty() {
        return MultiFamilyApprovalDecision {
            approved: false,
            distinct_families: Vec::new(),
            reason: "missing_head_sha",
        };
    }

    let mut families: BTreeSet<&'static str> = BTreeSet::new();
    let mut accepted = BTreeSet::new();
    let mut revised = BTreeSet::new();
    let mut has_unresolved_blocking = false;
    for signoff in signoffs {
        if signoff.head_sha.trim() != target {
            continue;
        }
        if signoff.unresolved_blocking_flaws > 0 {
            has_unresolved_blocking = true;
            continue;
        }
        let Some(family) = canonical_agent_family(&signoff.reviewer_family) else {
            continue;
        };
        if !signoff.verdict_accept {
            revised.insert(family);
            continue;
        }
        accepted.insert(family);
        if cfg.require_adversarial && !signoff.adversarial {
            continue;
        }
        if cfg.require_flaws_fixed && signoff.flaws_fixed < signoff.flaws_found {
            continue;
        }
        families.insert(family);
    }

    let distinct_families: Vec<String> = families.into_iter().map(str::to_owned).collect();
    if has_unresolved_blocking {
        return MultiFamilyApprovalDecision {
            approved: false,
            distinct_families,
            reason: "unresolved_blocking_flaws",
        };
    }
    if !accepted.is_disjoint(&revised) {
        return MultiFamilyApprovalDecision {
            approved: false,
            distinct_families,
            reason: "conflicting_family_verdicts",
        };
    }
    if distinct_families.len() < usize::from(cfg.min_distinct_families) {
        return MultiFamilyApprovalDecision {
            approved: false,
            distinct_families,
            reason: "insufficient_distinct_families",
        };
    }
    MultiFamilyApprovalDecision {
        approved: true,
        distinct_families,
        reason: "approved_multi_family_adversarial",
    }
}
