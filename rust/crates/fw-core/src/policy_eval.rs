//! Pure, replayable pacing and routing policy evaluation.
//!
//! [`evaluate`] turns a typed [`PolicyConfig`] and a typed [`EvaluationInput`]
//! snapshot into a [`DecisionTrace`]. The module performs no I/O and never reads
//! a clock: every reading arrives in the input, so the same config and input
//! JSON always replay to the same trace bytes.
//!
//! Orchestrators bypass pacing and only reroute for known unavailability.
//! For other roles, unknown provider or host readings invoke the configured
//! unknown policy before ordinary routing. A known host ceiling prevents
//! any route on that host. Otherwise only availability and quota determine
//! fallback eligibility, in the caller's preference order.
//!
//! Config is plain serde data (JSON or TOML) with `deny_unknown_fields`, not a
//! text rule language.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

pub mod compute;

/// Schema version for config and every [`DecisionTrace`].
pub const POLICY_EVAL_SCHEMA_VERSION: u32 = 1;
/// Highest valid host percentage or threshold. Quota usage may exceed it.
pub const MAX_PCT: u8 = 100;
/// Lowest valid percentage threshold. A threshold of `0` would hold everything.
pub const MIN_THRESHOLD_PCT: u8 = 1;
/// Default quota cap for workers.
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
/// Maximum fallback count for paced work.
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

/// Quota usage may exceed 100%. Only explicitly unmetered providers skip the cap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaReading {
    Known(u8),
    #[default]
    Unknown,
    Unmetered,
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
    /// A reading on the requested provider or host is unknown and the policy fails closed.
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

/// What to do when a reading on the requested provider or host is unknown.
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
    #[serde(deserialize_with = "deserialize_version")]
    pub schema_version: u32,
    /// Quota cap for workers. Usage at or above it fails.
    pub worker_quota_cap_pct: u8,
    /// Quota cap for background loops. Must not exceed `worker_quota_cap_pct`.
    pub background_quota_cap_pct: u8,
    /// RAM usage at or above this fails the RAM gate.
    pub ram_ceiling_pct: u8,
    /// CPU usage at or above this fails the CPU gate.
    pub cpu_ceiling_pct: u8,
    /// Delay returned when a RAM or CPU gate fails.
    pub resource_retry_after_secs: u64,
    /// Handling for an unknown reading on the requested provider or host.
    pub unknown_reading: UnknownReadingPolicy,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            schema_version: POLICY_EVAL_SCHEMA_VERSION,
            worker_quota_cap_pct: DEFAULT_WORKER_QUOTA_CAP_PCT,
            background_quota_cap_pct: DEFAULT_BACKGROUND_QUOTA_CAP_PCT,
            ram_ceiling_pct: DEFAULT_RAM_CEILING_PCT,
            cpu_ceiling_pct: DEFAULT_CPU_CEILING_PCT,
            resource_retry_after_secs: DEFAULT_RESOURCE_RETRY_AFTER_SECS,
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
    pub quota_pct: QuotaReading,
}

/// All providers in this evaluation share a host.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostReadings {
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
    #[serde(default)]
    pub host: HostReadings,
    /// Fallback providers in preference order.
    #[serde(default)]
    pub candidates: Vec<ProviderReadings>,
}

/// Stable identifier of a policy rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleId {
    OrchestratorExempt,
    OrchestratorAvailabilityRoute,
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
    Bypass,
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

/// The complete snapshot needed to replay a decision.
pub type ObservedReadings = EvaluationInput;

/// Serializable explanation of a decision, for UI rendering and replay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionTrace {
    #[serde(deserialize_with = "deserialize_version")]
    pub schema_version: u32,
    pub config: PolicyConfig,
    pub decision: Decision,
    /// The rule that decided.
    pub rule_id: RuleId,
    pub summary: String,
    pub observed_readings: ObservedReadings,
    pub evaluated_rules: Vec<RuleEvaluation>,
}

impl DecisionTrace {
    /// Check the schema and replay inputs using the same rules as evaluation.
    pub fn validate(&self) -> Result<(), PolicyEvalError> {
        validate_version(self.schema_version)?;
        self.config.validate()?;
        self.observed_readings.validate()
    }
}

/// Invalid config or input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyEvalError {
    UnsupportedSchemaVersion {
        version: u32,
    },
    /// A threshold is outside `MIN_THRESHOLD_PCT..=MAX_PCT`.
    ThresholdOutOfRange {
        field: &'static str,
        value: u8,
    },
    /// `background_quota_cap_pct` exceeds `worker_quota_cap_pct`.
    BackgroundCapAboveWorkerCap {
        background: u8,
        worker: u8,
    },
    /// `resource_retry_after_secs` is outside the allowed range.
    RetryAfterOutOfRange {
        value: u64,
    },
    /// A provider ID does not match the registry grammar.
    InvalidProviderId {
        provider: String,
    },
    /// A host percentage reading is above MAX_PCT.
    ReadingOutOfRange {
        metric: Metric,
        value: u8,
    },
    /// A candidate repeats another candidate or the requested provider.
    DuplicateProvider {
        provider: String,
    },
    /// More than `MAX_CANDIDATES` candidates.
    TooManyCandidates {
        count: usize,
    },
}

impl std::fmt::Display for PolicyEvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedSchemaVersion { version } => {
                write!(f, "unsupported policy schema version {version}")
            }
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
            Self::ReadingOutOfRange { metric, value } => write!(
                f,
                "host {} reading {value} exceeds {MAX_PCT}",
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

fn validate_version(version: u32) -> Result<(), PolicyEvalError> {
    if version == POLICY_EVAL_SCHEMA_VERSION {
        Ok(())
    } else {
        Err(PolicyEvalError::UnsupportedSchemaVersion { version })
    }
}

fn deserialize_version<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    let version = u32::deserialize(deserializer)?;
    validate_version(version).map_err(serde::de::Error::custom)?;
    Ok(version)
}

fn validate_provider_id(provider: &str) -> Result<(), PolicyEvalError> {
    if crate::providers::PROVIDER_ID.is_match(provider) {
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
        validate_version(self.schema_version)?;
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

    /// Orchestrators have no quota cap.
    pub const fn quota_cap_pct(&self, role: CallerRole) -> Option<u8> {
        match role {
            CallerRole::Orchestrator => None,
            CallerRole::Worker => Some(self.worker_quota_cap_pct),
            CallerRole::BackgroundLoop => Some(self.background_quota_cap_pct),
        }
    }
}

impl EvaluationInput {
    /// Orchestrators only need a valid requested ID. Their fallbacks are
    /// checked individually so a malformed candidate cannot block dispatch.
    pub fn validate(&self) -> Result<(), PolicyEvalError> {
        validate_provider_id(&self.requested.provider)?;
        if self.role == CallerRole::Orchestrator {
            return Ok(());
        }
        for (metric, reading) in [
            (Metric::RamPct, self.host.ram_pct),
            (Metric::CpuPct, self.host.cpu_pct),
        ] {
            if let Reading::Known(value) = reading
                && value > MAX_PCT
            {
                return Err(PolicyEvalError::ReadingOutOfRange { metric, value });
            }
        }
        if self.candidates.len() > MAX_CANDIDATES {
            return Err(PolicyEvalError::TooManyCandidates {
                count: self.candidates.len(),
            });
        }
        let mut seen = vec![self.requested.provider.as_str()];
        for candidate in &self.candidates {
            validate_provider_id(&candidate.provider)?;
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

/// The same quota check applies to the requested provider and every fallback.
fn quota_check(quota: QuotaReading, cap: u8) -> (RuleOutcome, String) {
    match quota {
        QuotaReading::Unmetered => (
            RuleOutcome::Bypass,
            "unmetered provider bypasses quota cap".into(),
        ),
        QuotaReading::Unknown => (RuleOutcome::Unknown, "quota_pct is unknown".into()),
        QuotaReading::Known(value) => percentage(Metric::QuotaPct, Reading::Known(value), cap),
    }
}

fn percentage(metric: Metric, reading: Reading<u8>, limit: u8) -> (RuleOutcome, String) {
    let label = metric.label();
    match reading {
        Reading::Known(value) if value >= limit => (
            RuleOutcome::Fail,
            format!("{label} {value}% is at or above the {limit}% limit"),
        ),
        Reading::Known(value) => (
            RuleOutcome::Pass,
            format!("{label} {value}% is below the {limit}% limit"),
        ),
        Reading::Unknown => (RuleOutcome::Unknown, format!("{label} is unknown")),
    }
}

struct Evaluation<'a> {
    config: &'a PolicyConfig,
    input: &'a EvaluationInput,
    rules: Vec<RuleEvaluation>,
}

impl Evaluation<'_> {
    fn record(
        &mut self,
        rule_id: RuleId,
        provider: Option<&str>,
        outcome: RuleOutcome,
        detail: impl Into<String>,
    ) {
        self.rules.push(RuleEvaluation {
            rule_id,
            provider: provider.map(str::to_owned),
            outcome,
            detail: detail.into(),
        });
    }

    fn finish(self, decision: Decision, rule_id: RuleId, summary: String) -> DecisionTrace {
        DecisionTrace {
            schema_version: POLICY_EVAL_SCHEMA_VERSION,
            config: self.config.clone(),
            decision,
            rule_id,
            summary,
            observed_readings: self.input.clone(),
            evaluated_rules: self.rules,
        }
    }

    fn orchestrator(mut self) -> DecisionTrace {
        self.record(
            RuleId::OrchestratorExempt,
            None,
            RuleOutcome::Bypass,
            "orchestrators bypass quota, host ceilings and unknown telemetry",
        );
        let requested = &self.input.requested;
        let name = &requested.provider;
        let summary = if requested.available == Reading::Known(false) {
            self.record(
                RuleId::ProviderAvailability,
                Some(name),
                RuleOutcome::Fail,
                "unavailable",
            );
            if let Some(candidate) = self.input.candidates.iter().find(|c| {
                c.available == Reading::Known(true)
                    && c.provider != *name
                    && crate::providers::PROVIDER_ID.is_match(&c.provider)
            }) {
                let provider = candidate.provider.clone();
                self.record(
                    RuleId::OrchestratorAvailabilityRoute,
                    Some(&provider),
                    RuleOutcome::Pass,
                    "first available alternative, pacing exempt",
                );
                let summary = format!("Route to {provider}: {name} is unavailable");
                return self.finish(
                    Decision::Route { provider },
                    RuleId::OrchestratorAvailabilityRoute,
                    summary,
                );
            }
            format!("Allow {name}: unavailable with no available fallback, orchestrator is exempt")
        } else {
            format!("Allow {name}: orchestrator is exempt from pacing")
        };
        self.finish(Decision::Allow, RuleId::OrchestratorExempt, summary)
    }

    fn eligible(&mut self, candidate: &ProviderReadings, cap: u8) -> bool {
        let provider = Some(candidate.provider.as_str());
        let (outcome, detail) = match candidate.available {
            Reading::Known(false) => (RuleOutcome::Fail, "unavailable".into()),
            Reading::Unknown => (RuleOutcome::Fail, "availability is unknown".into()),
            Reading::Known(true) => {
                let (quota, detail) = quota_check(candidate.quota_pct, cap);
                if quota == RuleOutcome::Bypass {
                    self.record(RuleId::QuotaCap, provider, quota, detail);
                    (RuleOutcome::Pass, "available and unmetered".into())
                } else if quota == RuleOutcome::Pass {
                    (RuleOutcome::Pass, "available and below quota cap".into())
                } else {
                    (RuleOutcome::Fail, detail)
                }
            }
        };
        self.record(RuleId::FallbackEligibility, provider, outcome, detail);
        outcome == RuleOutcome::Pass
    }

    fn delay(self, rule: RuleId, failure: &str) -> DecisionTrace {
        let retry_after_secs = self.config.resource_retry_after_secs;
        self.finish(
            Decision::Delay { retry_after_secs },
            rule,
            format!("Delay {retry_after_secs}s: host {failure}"),
        )
    }

    fn unknown(
        mut self,
        metric: Metric,
        source: &str,
        cap: u8,
        host_failure: Option<(RuleId, String)>,
    ) -> DecisionTrace {
        let why = format!("{source} {} is unknown", metric.label());
        let detail = match &self.config.unknown_reading {
            UnknownReadingPolicy::FailClosed => "policy fail_closed",
            UnknownReadingPolicy::FallbackRoute { provider } => {
                if let Some((rule, failure)) = host_failure {
                    return self.delay(rule, &failure);
                }
                match self
                    .input
                    .candidates
                    .iter()
                    .find(|c| &c.provider == provider)
                {
                    Some(candidate) if self.eligible(candidate, cap) => {
                        self.record(
                            RuleId::UnknownReading,
                            Some(provider),
                            RuleOutcome::Pass,
                            "configured fallback is eligible",
                        );
                        return self.finish(
                            Decision::Route {
                                provider: provider.clone(),
                            },
                            RuleId::UnknownReading,
                            format!("Route to {provider}: {why}"),
                        );
                    }
                    Some(_) => "configured fallback is ineligible",
                    None => "fallback provider is not among the candidates",
                }
            }
        };
        self.record(RuleId::UnknownReading, None, RuleOutcome::Fail, detail);
        self.finish(
            Decision::Hold {
                reason: HoldReason::UnknownReading { metric },
            },
            RuleId::UnknownReading,
            format!("Hold: {why}, {detail}"),
        )
    }

    fn paced(mut self, cap: u8) -> DecisionTrace {
        let input = self.input;
        let name = input.requested.provider.as_str();
        let availability = match input.requested.available {
            Reading::Known(true) => (RuleOutcome::Pass, "available".into()),
            Reading::Known(false) => (RuleOutcome::Fail, "unavailable".into()),
            Reading::Unknown => (RuleOutcome::Unknown, "availability is unknown".into()),
        };
        let gates = [
            (
                Metric::Availability,
                RuleId::ProviderAvailability,
                Some(name),
                availability,
            ),
            (
                Metric::QuotaPct,
                RuleId::QuotaCap,
                Some(name),
                quota_check(input.requested.quota_pct, cap),
            ),
            (
                Metric::RamPct,
                RuleId::RamCeiling,
                None,
                percentage(
                    Metric::RamPct,
                    input.host.ram_pct,
                    self.config.ram_ceiling_pct,
                ),
            ),
            (
                Metric::CpuPct,
                RuleId::CpuCeiling,
                None,
                percentage(
                    Metric::CpuPct,
                    input.host.cpu_pct,
                    self.config.cpu_ceiling_pct,
                ),
            ),
        ];

        // Collect all readings before resolving competing failures. A failed
        // availability gate must never hide an unknown quota or host reading.
        let mut unknown = None;
        let mut host_failure = None;
        let mut provider_failure = None;
        for (metric, rule, provider, (outcome, detail)) in gates {
            match outcome {
                RuleOutcome::Unknown => {
                    unknown.get_or_insert((metric, provider.unwrap_or("host")));
                }
                RuleOutcome::Fail if provider.is_none() => {
                    host_failure.get_or_insert((rule, detail.clone()));
                }
                RuleOutcome::Fail => {
                    provider_failure.get_or_insert((rule, detail.clone()));
                }
                RuleOutcome::Pass | RuleOutcome::Bypass => {}
            }
            self.record(rule, provider, outcome, detail);
        }

        if let Some((metric, source)) = unknown {
            return self.unknown(metric, source, cap, host_failure);
        }
        if let Some((rule, failure)) = host_failure {
            return self.delay(rule, &failure);
        }
        if let Some((rule, failure)) = provider_failure {
            if let Some(candidate) = input.candidates.iter().find(|c| self.eligible(c, cap)) {
                let provider = candidate.provider.clone();
                let summary = format!("Route to {provider}: {name} {failure}");
                return self.finish(
                    Decision::Route { provider },
                    RuleId::FallbackEligibility,
                    summary,
                );
            }
            let reason = if rule == RuleId::ProviderAvailability {
                HoldReason::ProviderUnavailable
            } else {
                HoldReason::QuotaCapReached
            };
            return self.finish(
                Decision::Hold { reason },
                rule,
                format!("Hold: {name} {failure} and no candidate is eligible"),
            );
        }

        self.record(
            RuleId::AllGatesPassed,
            Some(name),
            RuleOutcome::Pass,
            "all applicable gates passed",
        );
        self.finish(
            Decision::Allow,
            RuleId::AllGatesPassed,
            format!("Allow {name}: all applicable gates passed"),
        )
    }
}

/// Evaluate one snapshot. Pure: no I/O, no clock, no global state.
pub fn evaluate(
    config: &PolicyConfig,
    input: &EvaluationInput,
) -> Result<DecisionTrace, PolicyEvalError> {
    config.validate()?;
    input.validate()?;
    let eval = Evaluation {
        config,
        input,
        rules: Vec::new(),
    };
    Ok(match config.quota_cap_pct(input.role) {
        None => eval.orchestrator(),
        Some(cap) => eval.paced(cap),
    })
}

#[cfg(test)]
mod tests;
