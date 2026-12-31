//! Definitions, defaults and validation shared by the store and HTTP API.
use super::*;
const MAX_ID_BYTES: usize = 64;
const MAX_NAME_BYTES: usize = 120;
const MAX_EVAL_FIELD_BYTES: usize = 1_024;
const SHA256_HEX_LEN: usize = 64;
pub(crate) const MAX_PARAMS_BYTES: usize = 16 << 10;
/// Upper bound on `max_epochs`, which also bounds the append-only history.
pub const MAX_EPOCHS_LIMIT: u32 = 500;
const MAX_BUDGET_CAP_USD: f64 = 10_000.0;
const DEFAULT_MAX_EPOCHS: u32 = 20;
const DEFAULT_BUDGET_CAP_USD: f64 = 5.0;
const DEFAULT_MIN_HELDOUT_DELTA: f64 = 0.01;
const DEFAULT_SEARCH_SPLIT_RATIO: f64 = 0.7;
const BUILTIN_EVAL_SUITE: &str = "thread-rag-golden";
/// Experiment domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Domain {
    ThreadRag,
    PromptPolicy,
    Custom,
}

/// Global experiment settings (default off).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperimentSettings {
    pub enabled: bool,
    pub revision: u64,
}

/// Current promoted baseline. `epoch` is `None` for the initial measurement.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Baseline {
    pub search_score: f64,
    pub heldout_score: f64,
    pub params: Map<String, Value>,
    pub epoch: Option<u32>,
}

/// Minimum score a candidate must reach on one held-out case to be kept.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeldoutCaseFloor {
    pub case_id: String,
    pub min_score: f64,
}

/// One append-only epoch record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EpochRecord {
    pub epoch: u32,
    pub baseline_search_score: f64,
    pub baseline_heldout_score: f64,
    pub candidate_search_score: f64,
    pub candidate_heldout_score: f64,
    pub cost_usd: f64,
    pub cumulative_cost_usd: f64,
    pub budget_cap_usd: f64,
    pub min_heldout_delta: f64,
    /// Candidate score on the floored case, present only when the experiment sets a floor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heldout_floor_score: Option<f64>,
    pub verdict: Verdict,
    pub source: ScoreSource,
    pub candidate_params: Map<String, Value>,
    pub recorded_at: DateTime<Utc>,
}

/// One hill-climb experiment definition plus its ratchet state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Experiment {
    pub id: String,
    pub name: String,
    pub domain: Domain,
    pub builtin: bool,
    pub enabled: bool,
    pub max_epochs: u32,
    pub budget_cap_usd: f64,
    pub min_heldout_delta: f64,
    pub eval_command: Option<String>,
    pub eval_suite: Option<String>,
    pub search_split_ratio: f64,
    pub heldout_cases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heldout_case_floor: Option<HeldoutCaseFloor>,
    /// All case IDs are pinned after the first measurement, including search cases.
    pub case_ids: Vec<String>,
    /// SHA-256 of the evaluation inputs, pinned by the first epoch when the caller sends one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eval_inputs_sha256: Option<String>,
    pub candidate_params: Map<String, Value>,
    pub baseline: Option<Baseline>,
    pub spent_usd: f64,
    pub history: Vec<EpochRecord>,
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Editable definition fields. Creation fills omitted fields from defaults; edits keep them.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperimentFields {
    pub id: Option<String>,
    pub name: Option<String>,
    pub domain: Option<Domain>,
    pub enabled: Option<bool>,
    pub max_epochs: Option<u32>,
    pub budget_cap_usd: Option<f64>,
    pub min_heldout_delta: Option<f64>,
    /// Empty string clears the field.
    pub eval_command: Option<String>,
    /// Empty string clears the field.
    pub eval_suite: Option<String>,
    pub search_split_ratio: Option<f64>,
    pub heldout_cases: Option<Vec<String>>,
    /// An empty `case_id` clears the field.
    pub heldout_case_floor: Option<HeldoutCaseFloor>,
    pub candidate_params: Option<Map<String, Value>>,
}

/// One real epoch result to evaluate and ratchet.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EpochResult {
    pub expected_revision: u64,
    pub source: ScoreSource,
    pub cost_usd: f64,
    pub candidate_params: Map<String, Value>,
    pub candidate_case_scores: BTreeMap<String, f64>,
    /// Required on the first epoch only: the real eval of the starting params.
    pub baseline_case_scores: Option<BTreeMap<String, f64>>,
    /// SHA-256 of the evaluation inputs (cases, prompts, expected answers). Every epoch must
    /// send the first epoch's value, or omit it if the first epoch did.
    pub eval_inputs_sha256: Option<String>,
}

/// Seeded Thread RAG ranking pilot; its starting params mirror live `thread_rag` knobs.
pub fn builtin_thread_rag(now: DateTime<Utc>) -> Experiment {
    let params = json!({
        "search_limit": crate::ports::ranking::DEFAULT_SEARCH_LIMIT,
        "title_match_boost": crate::thread_rank::TITLE_MATCH_BOOST,
        "exact_phrase_bonus": crate::thread_rank::EXACT_PHRASE_BONUS,
        "trigram_bonus_weight": crate::thread_rank::TRIGRAM_BONUS_WEIGHT,
        "min_multi_term_coverage_ratio": crate::thread_rank::MIN_MULTI_TERM_COVERAGE_RATIO,
    });
    Experiment {
        id: BUILTIN_THREAD_RAG_ID.into(),
        name: "Thread RAG retrieval/ranking pilot".into(),
        domain: Domain::ThreadRag,
        builtin: true,
        enabled: false,
        max_epochs: DEFAULT_MAX_EPOCHS,
        budget_cap_usd: DEFAULT_BUDGET_CAP_USD,
        min_heldout_delta: DEFAULT_MIN_HELDOUT_DELTA,
        eval_command: None,
        eval_suite: Some(BUILTIN_EVAL_SUITE.into()),
        search_split_ratio: DEFAULT_SEARCH_SPLIT_RATIO,
        heldout_cases: Vec::new(),
        heldout_case_floor: None,
        case_ids: Vec::new(),
        eval_inputs_sha256: None,
        candidate_params: params.as_object().cloned().unwrap_or_default(),
        baseline: None,
        spent_usd: 0.0,
        history: Vec::new(),
        revision: 0,
        created_at: now,
        updated_at: now,
    }
}

/// Validate an experiment id: lowercase ASCII, digits, `-`/`_`, not reserved.
pub fn validate_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= MAX_ID_BYTES
        && id != RESERVED_SETTINGS_SEGMENT
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
    if ok {
        Ok(())
    } else {
        Err(ExperimentError::Invalid("invalid_experiment_id"))
    }
}

fn clean_text(value: &str, max: usize, code: &'static str) -> Result<Option<String>> {
    if value.len() > max || value.chars().any(char::is_control) {
        return Err(ExperimentError::Invalid(code));
    }
    Ok((!value.trim().is_empty()).then(|| value.to_string()))
}

pub(super) fn validate(exp: &Experiment) -> Result<()> {
    validate_id(&exp.id)?;
    if clean_text(&exp.name, MAX_NAME_BYTES, "invalid_name")?.is_none() {
        return Err(ExperimentError::Invalid("invalid_name"));
    }
    for value in [&exp.eval_command, &exp.eval_suite].into_iter().flatten() {
        clean_text(value, MAX_EVAL_FIELD_BYTES, "invalid_eval_field")?;
    }
    if exp.max_epochs == 0 || exp.max_epochs > MAX_EPOCHS_LIMIT {
        return Err(ExperimentError::Invalid("invalid_max_epochs"));
    }
    if !(exp.budget_cap_usd.is_finite() && (0.0..=MAX_BUDGET_CAP_USD).contains(&exp.budget_cap_usd))
    {
        return Err(ExperimentError::Invalid("invalid_budget_cap_usd"));
    }
    experiment_eval::accumulate_cost(0.0, exp.budget_cap_usd)?;
    if !(exp.min_heldout_delta.is_finite() && exp.min_heldout_delta >= 0.0) {
        return Err(ExperimentError::Invalid("invalid_min_heldout_delta"));
    }
    experiment_eval::validate_split_ratio(exp.search_split_ratio)?;
    if exp.heldout_cases.len() >= MAX_CASES_PER_EPOCH {
        return Err(ExperimentError::Invalid("too_many_heldout_cases"));
    }
    let mut seen = BTreeSet::new();
    for case in &exp.heldout_cases {
        experiment_eval::validate_case_id(case)?;
        if !seen.insert(case) {
            return Err(ExperimentError::Invalid("duplicate_heldout_case"));
        }
    }
    if let Some(floor) = &exp.heldout_case_floor {
        experiment_eval::validate_case_id(&floor.case_id)?;
        if !floor.min_score.is_finite() {
            return Err(ExperimentError::Invalid("invalid_heldout_floor"));
        }
        // An empty set is partitioned at the first epoch, which checks membership then.
        if !exp.heldout_cases.is_empty() {
            require_heldout_floor_case(floor, &exp.heldout_cases)?;
        }
    }
    if let Some(digest) = &exp.eval_inputs_sha256 {
        validate_inputs_digest(digest)?;
    }
    if exp.history.len() > exp.max_epochs as usize {
        return Err(ExperimentError::Invalid("max_epochs_below_history"));
    }
    validate_params(&exp.candidate_params)
}

pub(super) fn require_heldout_floor_case(
    floor: &HeldoutCaseFloor,
    heldout: &[String],
) -> Result<()> {
    if heldout.contains(&floor.case_id) {
        Ok(())
    } else {
        Err(ExperimentError::Invalid("floor_case_not_heldout"))
    }
}

pub(super) fn validate_inputs_digest(digest: &str) -> Result<()> {
    let hex = |b| matches!(b, b'0'..=b'9' | b'a'..=b'f');
    if digest.len() == SHA256_HEX_LEN && digest.bytes().all(hex) {
        Ok(())
    } else {
        Err(ExperimentError::Invalid("invalid_eval_inputs_sha256"))
    }
}

pub(super) fn validate_params(params: &Map<String, Value>) -> Result<()> {
    let params = serde_json::to_vec(params).map_err(unavailable)?;
    if params.len() > MAX_PARAMS_BYTES {
        return Err(ExperimentError::Invalid("candidate_params_too_large"));
    }
    Ok(())
}

/// Apply editable fields. The evaluation protocol and held-out rules freeze once history exists.
pub(super) fn apply_fields(exp: &mut Experiment, fields: ExperimentFields) -> Result<()> {
    let frozen = !exp.history.is_empty();
    if let Some(name) = fields.name {
        exp.name = name;
    }
    if let Some(domain) = fields.domain {
        if frozen && domain != exp.domain {
            return Err(ExperimentError::Conflict("eval_frozen"));
        }
        exp.domain = domain;
    }
    if let Some(enabled) = fields.enabled {
        exp.enabled = enabled;
    }
    if let Some(max_epochs) = fields.max_epochs {
        exp.max_epochs = max_epochs;
    }
    if let Some(cap) = fields.budget_cap_usd {
        exp.budget_cap_usd = cap;
    }
    if let Some(delta) = fields.min_heldout_delta {
        exp.min_heldout_delta = delta;
    }
    if let Some(cmd) = fields.eval_command {
        let value = clean_text(&cmd, MAX_EVAL_FIELD_BYTES, "invalid_eval_command")?;
        if frozen && value != exp.eval_command {
            return Err(ExperimentError::Conflict("eval_frozen"));
        }
        exp.eval_command = value;
    }
    if let Some(suite) = fields.eval_suite {
        let value = clean_text(&suite, MAX_EVAL_FIELD_BYTES, "invalid_eval_suite")?;
        if frozen && value != exp.eval_suite {
            return Err(ExperimentError::Conflict("eval_frozen"));
        }
        exp.eval_suite = value;
    }
    if let Some(ratio) = fields.search_split_ratio {
        if frozen && ratio.to_bits() != exp.search_split_ratio.to_bits() {
            return Err(ExperimentError::Conflict("heldout_frozen"));
        }
        exp.search_split_ratio = ratio;
    }
    if let Some(mut cases) = fields.heldout_cases {
        cases.sort();
        if frozen && cases != exp.heldout_cases {
            return Err(ExperimentError::Conflict("heldout_frozen"));
        }
        exp.heldout_cases = cases;
    }
    if let Some(floor) = fields.heldout_case_floor {
        let floor = (!floor.case_id.is_empty()).then_some(floor);
        if frozen && floor != exp.heldout_case_floor {
            return Err(ExperimentError::Conflict("heldout_frozen"));
        }
        exp.heldout_case_floor = floor;
    }
    if let Some(params) = fields.candidate_params {
        exp.candidate_params = params;
    }
    validate(exp)
}

// Reject inconsistent state before a mutation can reuse a damaged baseline or spend.
pub(super) fn validate_history(exp: &Experiment) -> Result<()> {
    let invalid = || unavailable("inconsistent experiment history");
    let Some(first) = exp.history.first() else {
        return if exp.baseline.is_none()
            && exp.spent_usd == 0.0
            && exp.case_ids.is_empty()
            && exp.eval_inputs_sha256.is_none()
        {
            Ok(())
        } else {
            Err(invalid())
        };
    };
    if exp.heldout_cases.is_empty()
        || exp.heldout_cases.len() >= exp.case_ids.len()
        || exp.case_ids.len() > MAX_CASES_PER_EPOCH
        || exp.case_ids.windows(2).any(|pair| pair[0] >= pair[1])
        || exp
            .case_ids
            .iter()
            .any(|id| experiment_eval::validate_case_id(id).is_err())
        || exp
            .heldout_cases
            .iter()
            .any(|id| exp.case_ids.binary_search(id).is_err())
    {
        return Err(invalid());
    }
    let mut baseline = SplitScores {
        search: first.baseline_search_score,
        heldout: first.baseline_heldout_score,
    };
    let mut spent = 0.0;
    let mut kept = None;
    for (index, record) in exp.history.iter().enumerate() {
        if record.epoch as usize != index + 1
            || record.source != first.source
            || record.baseline_search_score != baseline.search
            || record.baseline_heldout_score != baseline.heldout
        {
            return Err(invalid());
        }
        let candidate = SplitScores {
            search: record.candidate_search_score,
            heldout: record.candidate_heldout_score,
        };
        let heldout_floor = match (&exp.heldout_case_floor, record.heldout_floor_score) {
            (Some(floor), Some(score)) => Some(FloorCheck {
                score,
                min_score: floor.min_score,
            }),
            (None, None) => None,
            _ => return Err(invalid()),
        };
        let policy = RatchetPolicy {
            heldout_floor,
            budget_cap_usd: record.budget_cap_usd,
            min_heldout_delta: record.min_heldout_delta,
        };
        let outcome = experiment_eval::ratchet(baseline, candidate, spent, record.cost_usd, policy)
            .map_err(|_| invalid())?;
        if record.verdict != outcome.verdict
            || record.cumulative_cost_usd != outcome.cumulative_cost_usd
        {
            return Err(invalid());
        }
        spent = outcome.cumulative_cost_usd;
        if record.verdict == Verdict::Keep {
            baseline = candidate;
            kept = Some(record);
        }
    }
    let saved = exp.baseline.as_ref().ok_or_else(invalid)?;
    if saved.epoch != kept.map(|record| record.epoch)
        || saved.search_score != baseline.search
        || saved.heldout_score != baseline.heldout
        || exp.spent_usd != spent
        || kept.is_some_and(|record| record.candidate_params != saved.params)
    {
        return Err(invalid());
    }
    Ok(())
}
