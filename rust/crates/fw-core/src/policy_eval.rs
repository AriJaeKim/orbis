//! Pure, replayable pacing and routing policy evaluation.
//!
//! [`evaluate`] turns a typed [`PolicyConfig`] and a typed [`EvaluationInput`]
//! snapshot into a [`DecisionTrace`]. The module performs no I/O and never reads
//! a clock: every reading arrives in the input, so the same config and input
//! JSON always replay to the same trace bytes.
//!
//! Rules:
//! - A missing reading is [`Reading::Unknown`]. It is never treated as `0`.
//!   An unknown reading on the requested provider is handled by
//!   [`UnknownReadingPolicy`], and an unknown reading on a fallback candidate
//!   makes that candidate ineligible.
//! - With [`PolicyConfig::orchestrator_exempt`] set, the
//!   [`CallerRole::Orchestrator`] role is never held by pacing.
//! - Gates run in a fixed order: availability, quota, RAM, CPU. The first gate
//!   that does not pass decides.
//! - A failed gate routes to the first eligible candidate, in the caller's
//!   preference order. If no candidate is eligible, a failed quota or
//!   availability gate holds, and a failed RAM or CPU gate delays.
//!
//! Config is plain serde data (JSON or TOML) with `deny_unknown_fields`, not a
//! text rule language.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

/// Schema version written on every [`DecisionTrace`].
pub const POLICY_EVAL_SCHEMA_VERSION: u32 = 1;
/// Highest valid percentage reading or threshold.
pub const MAX_PCT: u8 = 100;
/// Lowest valid percentage threshold. A threshold of `0` would hold everything.
pub const MIN_THRESHOLD_PCT: u8 = 1;
/// Default quota cap for workers and non-exempt orchestrators.
pub const DEFAULT_WORKER_QUOTA_CAP_PCT: u8 = 95;
/// Default quota cap for background loops, lower so they leave headroom.
pub const DEFAULT_BACKGROUND_QUOTA_CAP_PCT: u8 = 80;
/// Default host RAM ceiling.
pub const DEFAULT_RAM_CEILING_PCT: u8 = 90;
/// Default host CPU ceiling.
pub const DEFAULT_CPU_CEILING_PCT: u8 = 90;
/// Default delay before retrying after a RAM or CPU ceiling.
pub const DEFAULT_RESOURCE_RETRY_AFTER_SECS: u64 = 60;
/// Shortest allowed resource retry delay.
pub const MIN_RESOURCE_RETRY_AFTER_SECS: u64 = 1;
/// Longest allowed resource retry delay (one day).
pub const MAX_RESOURCE_RETRY_AFTER_SECS: u64 = 86_400;
/// Default for [`PolicyConfig::orchestrator_exempt`].
pub const DEFAULT_ORCHESTRATOR_EXEMPT: bool = true;
/// Longest allowed provider ID.
pub const MAX_PROVIDER_ID_LEN: usize = 64;
/// Most fallback candidates one input may carry.
pub const MAX_CANDIDATES: usize = 32;

/// A reading that is either known or explicitly unknown.
///
/// JSON form: `{"known": 42}` or `"unknown"`. An absent field deserializes to
/// `Unknown`, never to `Known(0)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reading<T> {
    Known(T),
    #[default]
    Unknown,
}

/// Who is asking to run work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallerRole {
    Orchestrator,
    Worker,
    BackgroundLoop,
}

/// A reading evaluated by a gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    Availability,
    QuotaPct,
    RamPct,
    CpuPct,
}

impl Metric {
    const fn label(self) -> &'static str {
        match self {
            Self::Availability => "availability",
            Self::QuotaPct => "quota_pct",
            Self::RamPct => "ram_pct",
            Self::CpuPct => "cpu_pct",
        }
    }
}

/// Why a request is held.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HoldReason {
    /// The requested provider is at or above its quota cap and no candidate is eligible.
    QuotaCapReached,
    /// The requested provider is unavailable and no candidate is eligible.
    ProviderUnavailable,
    /// A reading on the requested provider is unknown and the policy fails closed.
    UnknownReading { metric: Metric },
}

/// The outcome of one evaluation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Decision {
    Allow,
    Delay { retry_after_secs: u64 },
    Hold { reason: HoldReason },
    Route { provider: String },
}

/// What to do when a reading on the requested provider is unknown.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum UnknownReadingPolicy {
    /// Hold with [`HoldReason::UnknownReading`].
    #[default]
    FailClosed,
    /// Route to this provider if it is an eligible candidate, otherwise hold.
    FallbackRoute { provider: String },
}

/// Typed thresholds and switches. Missing fields take the named defaults.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyConfig {
    /// Quota cap for workers and non-exempt orchestrators. Usage at or above it fails.
    pub worker_quota_cap_pct: u8,
    /// Quota cap for background loops. Must not exceed `worker_quota_cap_pct`.
    pub background_quota_cap_pct: u8,
    /// RAM usage at or above this fails the RAM gate.
    pub ram_ceiling_pct: u8,
    /// CPU usage at or above this fails the CPU gate.
    pub cpu_ceiling_pct: u8,
    /// Delay returned when a RAM or CPU gate fails with no eligible candidate.
    pub resource_retry_after_secs: u64,
    /// When true, orchestrators are always allowed and never paced.
    pub orchestrator_exempt: bool,
    /// Handling for an unknown reading on the requested provider.
    pub unknown_reading: UnknownReadingPolicy,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            worker_quota_cap_pct: DEFAULT_WORKER_QUOTA_CAP_PCT,
            background_quota_cap_pct: DEFAULT_BACKGROUND_QUOTA_CAP_PCT,
            ram_ceiling_pct: DEFAULT_RAM_CEILING_PCT,
            cpu_ceiling_pct: DEFAULT_CPU_CEILING_PCT,
            resource_retry_after_secs: DEFAULT_RESOURCE_RETRY_AFTER_SECS,
            orchestrator_exempt: DEFAULT_ORCHESTRATOR_EXEMPT,
            unknown_reading: UnknownReadingPolicy::FailClosed,
        }
    }
}

/// Readings for one provider at snapshot time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderReadings {
    pub provider: String,
    #[serde(default)]
    pub available: Reading<bool>,
    #[serde(default)]
    pub quota_pct: Reading<u8>,
    #[serde(default)]
    pub ram_pct: Reading<u8>,
    #[serde(default)]
    pub cpu_pct: Reading<u8>,
}

/// Typed snapshot passed to [`evaluate`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationInput {
    pub role: CallerRole,
    /// The provider the caller asked for.
    pub requested: ProviderReadings,
    /// Fallback providers in preference order.
    #[serde(default)]
    pub candidates: Vec<ProviderReadings>,
}

/// Stable identifier of a policy rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleId {
    OrchestratorExempt,
    ProviderAvailability,
    QuotaCap,
    RamCeiling,
    CpuCeiling,
    FallbackEligibility,
    UnknownReading,
    AllGatesPassed,
}

/// Result of one rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOutcome {
    Pass,
    Fail,
    Unknown,
}

/// One evaluated rule, in evaluation order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleEvaluation {
    pub rule_id: RuleId,
    /// The provider the rule looked at, when it looked at one.
    pub provider: Option<String>,
    pub outcome: RuleOutcome,
    pub detail: String,
}

/// The readings the decision was based on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedReadings {
    pub role: CallerRole,
    pub requested: ProviderReadings,
    pub candidates: Vec<ProviderReadings>,
}

/// Serializable explanation of a decision, for UI rendering and replay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionTrace {
    pub schema_version: u32,
    pub decision: Decision,
    /// The rule that decided.
    pub rule_id: RuleId,
    pub summary: String,
    pub observed_readings: ObservedReadings,
    pub evaluated_rules: Vec<RuleEvaluation>,
}

/// Invalid config or input. Evaluation never guesses past these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyEvalError {
    /// A threshold is outside `MIN_THRESHOLD_PCT..=MAX_PCT`.
    ThresholdOutOfRange { field: &'static str, value: u8 },
    /// `background_quota_cap_pct` exceeds `worker_quota_cap_pct`.
    BackgroundCapAboveWorkerCap { background: u8, worker: u8 },
    /// `resource_retry_after_secs` is outside the allowed range.
    RetryAfterOutOfRange { value: u64 },
    /// A provider ID is empty, too long or has characters outside `[a-z0-9._-]`.
    InvalidProviderId { provider: String },
    /// A percentage reading is above `MAX_PCT`.
    ReadingOutOfRange {
        provider: String,
        metric: Metric,
        value: u8,
    },
    /// A candidate repeats another candidate or the requested provider.
    DuplicateProvider { provider: String },
    /// More than `MAX_CANDIDATES` candidates.
    TooManyCandidates { count: usize },
}

impl std::fmt::Display for PolicyEvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ThresholdOutOfRange { field, value } => {
                write!(
                    f,
                    "{field} must be {MIN_THRESHOLD_PCT}..={MAX_PCT}, got {value}"
                )
            }
            Self::BackgroundCapAboveWorkerCap { background, worker } => write!(
                f,
                "background_quota_cap_pct {background} exceeds worker_quota_cap_pct {worker}"
            ),
            Self::RetryAfterOutOfRange { value } => write!(
                f,
                "resource_retry_after_secs must be \
                 {MIN_RESOURCE_RETRY_AFTER_SECS}..={MAX_RESOURCE_RETRY_AFTER_SECS}, got {value}"
            ),
            Self::InvalidProviderId { provider } => write!(f, "invalid provider id {provider:?}"),
            Self::ReadingOutOfRange {
                provider,
                metric,
                value,
            } => write!(
                f,
                "{provider} {} reading {value} exceeds {MAX_PCT}",
                metric.label()
            ),
            Self::DuplicateProvider { provider } => write!(f, "duplicate provider {provider:?}"),
            Self::TooManyCandidates { count } => {
                write!(
                    f,
                    "{count} candidates exceeds the limit of {MAX_CANDIDATES}"
                )
            }
        }
    }
}

impl std::error::Error for PolicyEvalError {}

fn validate_provider_id(provider: &str) -> Result<(), PolicyEvalError> {
    let valid = !provider.is_empty()
        && provider.len() <= MAX_PROVIDER_ID_LEN
        && provider.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        });
    if valid {
        Ok(())
    } else {
        Err(PolicyEvalError::InvalidProviderId {
            provider: provider.to_owned(),
        })
    }
}

fn validate_threshold(field: &'static str, value: u8) -> Result<(), PolicyEvalError> {
    if (MIN_THRESHOLD_PCT..=MAX_PCT).contains(&value) {
        Ok(())
    } else {
        Err(PolicyEvalError::ThresholdOutOfRange { field, value })
    }
}

impl PolicyConfig {
    /// Check thresholds, ordering and the fallback provider ID.
    pub fn validate(&self) -> Result<(), PolicyEvalError> {
        validate_threshold("worker_quota_cap_pct", self.worker_quota_cap_pct)?;
        validate_threshold("background_quota_cap_pct", self.background_quota_cap_pct)?;
        validate_threshold("ram_ceiling_pct", self.ram_ceiling_pct)?;
        validate_threshold("cpu_ceiling_pct", self.cpu_ceiling_pct)?;
        if self.background_quota_cap_pct > self.worker_quota_cap_pct {
            return Err(PolicyEvalError::BackgroundCapAboveWorkerCap {
                background: self.background_quota_cap_pct,
                worker: self.worker_quota_cap_pct,
            });
        }
        if !(MIN_RESOURCE_RETRY_AFTER_SECS..=MAX_RESOURCE_RETRY_AFTER_SECS)
            .contains(&self.resource_retry_after_secs)
        {
            return Err(PolicyEvalError::RetryAfterOutOfRange {
                value: self.resource_retry_after_secs,
            });
        }
        match &self.unknown_reading {
            UnknownReadingPolicy::FailClosed => Ok(()),
            UnknownReadingPolicy::FallbackRoute { provider } => validate_provider_id(provider),
        }
    }

    /// The quota cap that applies to `role`.
    pub const fn quota_cap_pct(&self, role: CallerRole) -> u8 {
        match role {
            CallerRole::Orchestrator | CallerRole::Worker => self.worker_quota_cap_pct,
            CallerRole::BackgroundLoop => self.background_quota_cap_pct,
        }
    }
}

impl ProviderReadings {
    fn validate(&self) -> Result<(), PolicyEvalError> {
        validate_provider_id(&self.provider)?;
        for (metric, reading) in [
            (Metric::QuotaPct, self.quota_pct),
            (Metric::RamPct, self.ram_pct),
            (Metric::CpuPct, self.cpu_pct),
        ] {
            match reading {
                Reading::Known(value) if value > MAX_PCT => {
                    return Err(PolicyEvalError::ReadingOutOfRange {
                        provider: self.provider.clone(),
                        metric,
                        value,
                    });
                }
                Reading::Known(_) | Reading::Unknown => {}
            }
        }
        Ok(())
    }
}

impl EvaluationInput {
    /// Check provider IDs, reading ranges and candidate uniqueness.
    pub fn validate(&self) -> Result<(), PolicyEvalError> {
        if self.candidates.len() > MAX_CANDIDATES {
            return Err(PolicyEvalError::TooManyCandidates {
                count: self.candidates.len(),
            });
        }
        self.requested.validate()?;
        let mut seen = vec![self.requested.provider.as_str()];
        for candidate in &self.candidates {
            candidate.validate()?;
            if seen.contains(&candidate.provider.as_str()) {
                return Err(PolicyEvalError::DuplicateProvider {
                    provider: candidate.provider.clone(),
                });
            }
            seen.push(&candidate.provider);
        }
        Ok(())
    }
}

/// Result of one gate on one provider.
enum GateResult {
    Pass(String),
    Fail(String),
    Unknown,
}

#[derive(Clone, Copy)]
enum Gate {
    Availability,
    Quota { cap: u8 },
    Ram { ceiling: u8 },
    Cpu { ceiling: u8 },
}

impl Gate {
    const fn rule_id(self) -> RuleId {
        match self {
            Self::Availability => RuleId::ProviderAvailability,
            Self::Quota { .. } => RuleId::QuotaCap,
            Self::Ram { .. } => RuleId::RamCeiling,
            Self::Cpu { .. } => RuleId::CpuCeiling,
        }
    }

    const fn metric(self) -> Metric {
        match self {
            Self::Availability => Metric::Availability,
            Self::Quota { .. } => Metric::QuotaPct,
            Self::Ram { .. } => Metric::RamPct,
            Self::Cpu { .. } => Metric::CpuPct,
        }
    }

    fn check(self, readings: &ProviderReadings) -> GateResult {
        let (reading, limit, noun) = match self {
            Self::Availability => {
                return match readings.available {
                    Reading::Known(true) => GateResult::Pass("available".to_owned()),
                    Reading::Known(false) => GateResult::Fail("unavailable".to_owned()),
                    Reading::Unknown => GateResult::Unknown,
                };
            }
            Self::Quota { cap } => (readings.quota_pct, cap, "quota cap"),
            Self::Ram { ceiling } => (readings.ram_pct, ceiling, "RAM ceiling"),
            Self::Cpu { ceiling } => (readings.cpu_pct, ceiling, "CPU ceiling"),
        };
        let metric = self.metric().label();
        match reading {
            Reading::Known(value) if value >= limit => GateResult::Fail(format!(
                "{metric} {value}% is at or above the {limit}% {noun}"
            )),
            Reading::Known(value) => {
                GateResult::Pass(format!("{metric} {value}% is below the {limit}% {noun}"))
            }
            Reading::Unknown => GateResult::Unknown,
        }
    }
}

fn gates(config: &PolicyConfig, role: CallerRole) -> [Gate; 4] {
    [
        Gate::Availability,
        Gate::Quota {
            cap: config.quota_cap_pct(role),
        },
        Gate::Ram {
            ceiling: config.ram_ceiling_pct,
        },
        Gate::Cpu {
            ceiling: config.cpu_ceiling_pct,
        },
    ]
}

/// `Ok` when every reading on `candidate` is known and passes every gate; otherwise the first failure.
fn candidate_eligible(gates: &[Gate; 4], candidate: &ProviderReadings) -> Result<(), String> {
    for gate in gates {
        match gate.check(candidate) {
            GateResult::Pass(_) => {}
            GateResult::Fail(detail) => return Err(detail),
            GateResult::Unknown => {
                return Err(format!("{} is unknown", gate.metric().label()));
            }
        }
    }
    Ok(())
}

struct Evaluation<'a> {
    input: &'a EvaluationInput,
    rules: Vec<RuleEvaluation>,
}

impl Evaluation<'_> {
    fn record(
        &mut self,
        rule_id: RuleId,
        provider: Option<&str>,
        outcome: RuleOutcome,
        detail: String,
    ) {
        self.rules.push(RuleEvaluation {
            rule_id,
            provider: provider.map(str::to_owned),
            outcome,
            detail,
        });
    }

    fn finish(self, decision: Decision, rule_id: RuleId, summary: String) -> DecisionTrace {
        DecisionTrace {
            schema_version: POLICY_EVAL_SCHEMA_VERSION,
            decision,
            rule_id,
            summary,
            observed_readings: ObservedReadings {
                role: self.input.role,
                requested: self.input.requested.clone(),
                candidates: self.input.candidates.clone(),
            },
            evaluated_rules: self.rules,
        }
    }

    /// Record every candidate in order and return the first eligible one.
    fn first_eligible(&mut self, gates: &[Gate; 4]) -> Option<String> {
        let input = self.input;
        for candidate in &input.candidates {
            let provider = Some(candidate.provider.as_str());
            match candidate_eligible(gates, candidate) {
                Ok(()) => {
                    self.record(
                        RuleId::FallbackEligibility,
                        provider,
                        RuleOutcome::Pass,
                        "all readings known and within limits".to_owned(),
                    );
                    return Some(candidate.provider.clone());
                }
                Err(detail) => {
                    self.record(
                        RuleId::FallbackEligibility,
                        provider,
                        RuleOutcome::Fail,
                        detail,
                    );
                }
            }
        }
        None
    }

    /// Apply [`UnknownReadingPolicy`] for an unknown reading on the requested provider.
    fn unknown(
        mut self,
        config: &PolicyConfig,
        gates: &[Gate; 4],
        metric: Metric,
    ) -> DecisionTrace {
        let input = self.input;
        let requested = &input.requested.provider;
        let label = metric.label();
        let hold = Decision::Hold {
            reason: HoldReason::UnknownReading { metric },
        };
        match &config.unknown_reading {
            UnknownReadingPolicy::FailClosed => {
                self.record(
                    RuleId::UnknownReading,
                    Some(requested),
                    RuleOutcome::Fail,
                    "policy fail_closed".to_owned(),
                );
                let summary =
                    format!("Hold: {requested} {label} is unknown and the policy fails closed");
                self.finish(hold, RuleId::UnknownReading, summary)
            }
            UnknownReadingPolicy::FallbackRoute { provider } => {
                let found = input.candidates.iter().find(|c| &c.provider == provider);
                let verdict = match found {
                    None => Err("fallback provider is not among the candidates".to_owned()),
                    Some(candidate) => candidate_eligible(gates, candidate),
                };
                match verdict {
                    Ok(()) => {
                        self.record(
                            RuleId::UnknownReading,
                            Some(provider),
                            RuleOutcome::Pass,
                            "configured fallback is eligible".to_owned(),
                        );
                        let summary = format!(
                            "Route to {provider}: {requested} {label} is unknown and the configured fallback is eligible"
                        );
                        self.finish(
                            Decision::Route {
                                provider: provider.clone(),
                            },
                            RuleId::UnknownReading,
                            summary,
                        )
                    }
                    Err(detail) => {
                        self.record(
                            RuleId::UnknownReading,
                            Some(provider),
                            RuleOutcome::Fail,
                            detail,
                        );
                        let summary = format!(
                            "Hold: {requested} {label} is unknown and the configured fallback {provider} is not eligible"
                        );
                        self.finish(hold, RuleId::UnknownReading, summary)
                    }
                }
            }
        }
    }
}

/// Evaluate one snapshot. Pure: no I/O, no clock, no global state.
pub fn evaluate(
    config: &PolicyConfig,
    input: &EvaluationInput,
) -> Result<DecisionTrace, PolicyEvalError> {
    config.validate()?;
    input.validate()?;
    let mut eval = Evaluation {
        input,
        rules: Vec::new(),
    };
    let requested = input.requested.provider.as_str();

    match (input.role, config.orchestrator_exempt) {
        (CallerRole::Orchestrator, true) => {
            eval.record(
                RuleId::OrchestratorExempt,
                None,
                RuleOutcome::Pass,
                "orchestrators are never held by pacing".to_owned(),
            );
            let summary = format!("Allow {requested}: orchestrator is exempt from pacing");
            return Ok(eval.finish(Decision::Allow, RuleId::OrchestratorExempt, summary));
        }
        (CallerRole::Orchestrator, false)
        | (CallerRole::Worker | CallerRole::BackgroundLoop, _) => {}
    }

    let gates = gates(config, input.role);
    for gate in gates {
        let rule_id = gate.rule_id();
        let failure = match gate.check(&input.requested) {
            GateResult::Pass(detail) => {
                eval.record(rule_id, Some(requested), RuleOutcome::Pass, detail);
                continue;
            }
            GateResult::Unknown => {
                let detail = format!("{} is unknown", gate.metric().label());
                eval.record(rule_id, Some(requested), RuleOutcome::Unknown, detail);
                return Ok(eval.unknown(config, &gates, gate.metric()));
            }
            GateResult::Fail(detail) => detail,
        };
        eval.record(rule_id, Some(requested), RuleOutcome::Fail, failure.clone());
        if let Some(provider) = eval.first_eligible(&gates) {
            let summary = format!("Route to {provider}: {requested} {failure}");
            return Ok(eval.finish(
                Decision::Route { provider },
                RuleId::FallbackEligibility,
                summary,
            ));
        }
        let decision = match gate {
            Gate::Availability => Decision::Hold {
                reason: HoldReason::ProviderUnavailable,
            },
            Gate::Quota { .. } => Decision::Hold {
                reason: HoldReason::QuotaCapReached,
            },
            Gate::Ram { .. } | Gate::Cpu { .. } => Decision::Delay {
                retry_after_secs: config.resource_retry_after_secs,
            },
        };
        let verb = match &decision {
            Decision::Delay { retry_after_secs } => format!("Delay {retry_after_secs}s"),
            Decision::Allow | Decision::Hold { .. } | Decision::Route { .. } => "Hold".to_owned(),
        };
        let summary = format!("{verb}: {requested} {failure} and no candidate is eligible");
        return Ok(eval.finish(decision, rule_id, summary));
    }

    eval.record(
        RuleId::AllGatesPassed,
        Some(requested),
        RuleOutcome::Pass,
        "every reading is known and within limits".to_owned(),
    );
    let summary = format!("Allow {requested}: every reading is known and within limits");
    Ok(eval.finish(Decision::Allow, RuleId::AllGatesPassed, summary))
}

#[cfg(test)]
mod tests;
