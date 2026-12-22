use super::*;
use crate::context_policy::DEFAULT_AUTO_COMPACT_THRESHOLD_PCT;
pub const WINDOW: usize = 32;
pub const MIN_SAMPLES: usize = 3;
const FAST_TTFT_MS: u64 = 1000;
const ACCEPT_THRESHOLD: f64 = 0.8;
const PERCENT: u64 = 100;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    pub context_window_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub supports_tools: Option<bool>,
    pub supports_vision: Option<bool>,
    pub supports_reasoning_effort: Option<bool>,
    pub supports_prompt_cache: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_effort_levels: Option<Vec<String>>,
}
impl Capabilities {
    pub(super) fn valid_effort_levels(levels: &[String]) -> bool {
        !levels.is_empty()
            && levels.iter().all(|s| {
                !s.is_empty()
                    && s == s.trim()
                    && !s
                        .chars()
                        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            })
    }
    pub(super) fn valid(&self) -> bool {
        self.context_window_tokens != Some(0)
            && self.max_output_tokens != Some(0)
            && self
                .supported_effort_levels
                .as_deref()
                .is_none_or(Self::valid_effort_levels)
    }
    pub(super) fn fill(&mut self, c: Self) {
        self.context_window_tokens = self.context_window_tokens.or(c.context_window_tokens);
        self.max_output_tokens = self.max_output_tokens.or(c.max_output_tokens);
        self.supports_tools = self.supports_tools.or(c.supports_tools);
        self.supports_vision = self.supports_vision.or(c.supports_vision);
        self.supports_reasoning_effort = self
            .supports_reasoning_effort
            .or(c.supports_reasoning_effort);
        self.supports_prompt_cache = self.supports_prompt_cache.or(c.supports_prompt_cache);
        if self.supports_reasoning_effort == Some(false) {
            self.supported_effort_levels = None;
        } else if self.supported_effort_levels.is_none() {
            self.supported_effort_levels = c.supported_effort_levels;
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostPreset {
    ApiPayPerToken,
    SubscriptionQuota,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Coding,
    Review,
    Research,
    Fast,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
}

/// Input includes cached tokens. Absent counters never contribute to denominators.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) worker: Option<worker::WorkerSample>,
    pub input_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub ttft_ms: Option<u64>,
    pub first_pass_accepted: Option<bool>,
    pub capabilities: Capabilities,
    pub cost_preset: Option<CostPreset>,
}
impl Observation {
    pub(super) fn valid(&self) -> bool {
        let mut persisted = self.capabilities.clone();
        persisted.supported_effort_levels = None;
        self.capabilities.valid()
            && self
                .cached_tokens
                .is_none_or(|n| self.input_tokens.is_some_and(|i| n <= i))
            && (self.worker.is_some()
                || self.ttft_ms.is_some()
                || self.first_pass_accepted.is_some()
                || persisted != Capabilities::default()
                || (self.input_tokens.is_some_and(|n| n > 0)
                    && (self.output_tokens.is_some() || self.cached_tokens.is_some())))
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub cache_hit_rate: Option<f64>,
    pub output_to_input_ratio: Option<f64>,
    pub ttft_ms_p50: Option<u64>,
    pub first_pass_accept_rate: Option<f64>,
    pub sample_count: usize,
    #[serde(default)]
    pub worker_success_rate: Option<f64>,
    #[serde(default)]
    pub worker_latency_ms_p50: Option<u64>,
    #[serde(default)]
    pub worker_502_count: Option<usize>,
    pub recommended_compact_threshold_tokens: Option<u64>,
    pub recommended_reasoning_effort: Option<Effort>,
    pub recommended_roles: Vec<Role>,
    pub recommended_cost_ratio_preset: Option<CostPreset>,
    pub pinned_by_user: bool,
}
impl Profile {
    pub(super) fn valid(&self, c: &Capabilities) -> bool {
        self.recommended_compact_threshold_tokens
            .is_none_or(|n| n > 0 && c.context_window_tokens.is_none_or(|v| n <= v))
            && [
                self.cache_hit_rate,
                self.first_pass_accept_rate,
                self.worker_success_rate,
            ]
            .into_iter()
            .flatten()
            .all(|x| (0.0..=1.0).contains(&x))
            && self
                .output_to_input_ratio
                .is_none_or(|x| x.is_finite() && x >= 0.0)
            && self
                .recommended_roles
                .iter()
                .enumerate()
                .all(|(i, r)| !self.recommended_roles[..i].contains(r))
    }
}
fn ratio(samples: &[Observation], counter: fn(&Observation) -> Option<u64>) -> Option<f64> {
    let (num, den) = samples
        .iter()
        .filter_map(|s| Some((counter(s)?, s.input_tokens?)))
        .filter(|(_, i)| *i > 0)
        .fold((0u128, 0u128), |(a, b), (n, i)| {
            (a + u128::from(n), b + u128::from(i))
        });
    (den > 0).then(|| num as f64 / den as f64)
}
// Only explicit billing identities seed a preset. A family alone says
// nothing about how a third-party router charges for a model.
pub(super) fn billing_default(provider: &str) -> Option<CostPreset> {
    if fw_core::providers::codex_api_id(provider).is_some()
        || provider == fw_core::providers::CODEX_API_T3
    {
        Some(CostPreset::ApiPayPerToken)
    } else if provider == "codex" {
        Some(CostPreset::SubscriptionQuota)
    } else {
        None
    }
}

impl Model {
    pub(super) fn observe(&mut self, obs: Observation) {
        if !self.efficiency_profile.pinned_by_user {
            let mut caps = obs.capabilities.clone();
            caps.fill(self.capabilities.clone());
            self.capabilities = caps;
        }
        if self.samples.len() == WINDOW {
            self.samples.remove(0);
        }
        self.samples.push(obs);
        self.probe_status = Status::Observed;
        self.provenance = Provenance::Observed;
        self.refresh();
    }
    pub(super) fn refresh(&mut self) {
        let samples = &self.samples;
        let p = &mut self.efficiency_profile;
        p.sample_count = samples.len();
        let workers: Vec<_> = samples.iter().filter_map(|s| s.worker.as_ref()).collect();
        p.worker_success_rate = (!workers.is_empty())
            .then(|| workers.iter().filter(|w| w.success).count() as f64 / workers.len() as f64);
        p.worker_502_count =
            (!workers.is_empty()).then(|| workers.iter().filter(|w| w.status == 502).count());
        let mut latencies: Vec<_> = workers.iter().filter_map(|w| w.latency_ms).collect();
        latencies.sort_unstable();
        p.worker_latency_ms_p50 = latencies
            .get(latencies.len().saturating_sub(1) / 2)
            .copied();
        p.cache_hit_rate = ratio(samples, |s| s.cached_tokens);
        p.output_to_input_ratio = ratio(samples, |s| s.output_tokens);
        let mut times: Vec<_> = samples.iter().filter_map(|s| s.ttft_ms).collect();
        times.sort_unstable();
        // Nearest-rank median.
        p.ttft_ms_p50 = times.get(times.len().saturating_sub(1) / 2).copied();
        let accepted: Vec<_> = samples
            .iter()
            .filter_map(|s| s.first_pass_accepted)
            .collect();
        p.first_pass_accept_rate = (!accepted.is_empty())
            .then(|| accepted.iter().filter(|&&v| v).count() as f64 / accepted.len() as f64);
        if p.pinned_by_user || p.sample_count < MIN_SAMPLES {
            return;
        }
        p.recommended_compact_threshold_tokens = self
            .capabilities
            .context_window_tokens
            .map(|v| {
                (u128::from(v) * u128::from(DEFAULT_AUTO_COMPACT_THRESHOLD_PCT)
                    / u128::from(PERCENT)) as u64
            })
            .filter(|&n| n > 0);
        p.recommended_cost_ratio_preset = samples
            .iter()
            .rev()
            .find_map(|s| s.cost_preset)
            .or_else(|| billing_default(&self.provider_id));
        p.recommended_roles.clear();
        let reliable = accepted.len() >= MIN_SAMPLES
            && p.first_pass_accept_rate
                .is_some_and(|r| r >= ACCEPT_THRESHOLD);
        if reliable {
            // Prioritize advisory review. Auto Policy controls adversarial review eligibility.
            p.recommended_roles.push(Role::Review);
            if self.capabilities.supports_tools == Some(true) {
                p.recommended_roles.push(Role::Coding)
            }
            p.recommended_roles.push(Role::Research);
        }
        if times.len() >= MIN_SAMPLES && p.ttft_ms_p50.is_some_and(|v| v <= FAST_TTFT_MS) {
            p.recommended_roles.push(Role::Fast)
        }
        p.recommended_reasoning_effort =
            (self.capabilities.supports_reasoning_effort == Some(true)).then_some(if reliable {
                Effort::Low
            } else {
                Effort::Medium
            });
    }
}
