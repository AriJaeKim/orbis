use super::*;
use crate::dispatch_eval::{ProviderKind, TaskKind};
use crate::model_drift::routing::{GatewayHealth, gateway_health};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkerOutcome {
    pub http_status: u16,
    pub success: bool,
    pub accepted: Option<bool>,
    pub latency_ms: Option<u64>,
    pub input_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

impl WorkerOutcome {
    pub(crate) fn valid(&self) -> bool {
        (200..600).contains(&self.http_status)
            && (!self.success || self.http_status < 300)
            && (self.success || self.accepted != Some(true))
            && self
                .cached_tokens
                .is_none_or(|c| self.input_tokens.is_some_and(|i| c <= i))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct WorkerSample {
    pub run: String,
    pub kind: TaskKind,
    pub at_ms: i64,
    pub status: u16,
    pub success: bool,
    pub latency_ms: Option<u64>,
}

#[derive(Clone, Default, Debug, PartialEq)]
pub(crate) struct Feedback {
    pub health: HashMap<ProviderKind, GatewayHealth>,
    pub quality: HashMap<(ProviderKind, String), (usize, usize)>,
}

impl Feedback {
    pub fn load(dir: &std::path::Path, kind: TaskKind, now: DateTime<Utc>) -> Self {
        let mut result = Self::default();
        let mut statuses: HashMap<_, Vec<_>> = HashMap::new();
        let Ok(models) = ModelRegistry::new(dir).list() else {
            return result;
        };
        for model in models {
            let Some(provider) = ProviderKind::ALL
                .into_iter()
                .find(|p| p.as_str() == model.provider_id || catalog_provider(p.as_str()) == model.provider_id)
            else {
                continue;
            };
            let mut count = 0;
            let mut passed = 0;
            for sample in model.samples {
                if let Some(worker) = sample.worker {
                    statuses
                        .entry(provider)
                        .or_default()
                        .push((worker.at_ms, worker.status));
                    if worker.kind == kind {
                        count += 1;
                        passed += usize::from(
                            worker.success && sample.first_pass_accepted != Some(false),
                        );
                    }
                }
            }
            if count >= MIN_SAMPLES {
                result
                    .quality
                    .insert((provider, model.model_id), (passed, count));
            }
        }
        for (provider, mut events) in statuses {
            result.health.insert(
                provider,
                gateway_health(&mut events, now.timestamp_millis()),
            );
        }
        result
    }

    pub fn score(&self, provider: ProviderKind, model: &str) -> Option<u32> {
        let &(passed, count) = self.quality.get(&(provider, model.to_owned()))?;
        const BASIS_POINTS: usize = 10_000;
        Some((passed * BASIS_POINTS / count) as u32)
    }
}

pub(crate) fn catalog_provider(provider: &str) -> &str {
    match provider {
        "claude" => "claudeAgent",
        "agy" | "gemini" => "antigravity",
        "codex_2" => "codex_api",
        other => other,
    }
}

impl Document {
    fn execution_model(&mut self, provider: &str, model: &str, at: DateTime<Utc>) -> Result<&mut Model> {
        let provider = catalog_provider(provider);
        let index = match self.index(model, Some(provider)) {
            Ok(i) => i,
            Err(Error::Missing) => {
                self.models.push(Model::new(provider, model, at));
                self.models.len() - 1
            }
            Err(e) => return Err(e),
        };
        Ok(&mut self.models[index])
    }
}

impl ModelRegistry {
    /// A successful execution confirms identity even when no usage was returned.
    /// Never turn wall time into TTFT or a CLI exit into an HTTP status.
    pub(crate) fn record_completion(
        &self,
        provider: &str,
        model: &str,
        usage: Option<&Value>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let provider = catalog_provider(provider);
        if !valid_id(provider) || !valid_id(model) || [provider, model].iter().any(|s| {
            s.eq_ignore_ascii_case("auto") || s.eq_ignore_ascii_case("unknown")
        }) || crate::model_catalog_routes::is_denied_model(model) {
            return Err(Error::Invalid);
        }
        let count = |key: &str| usage?.get(key)?.as_u64();
        let input = count("input_tokens").or_else(|| count("prompt_tokens"));
        let cached = count("cached_input_tokens").or_else(|| count("cache_read_tokens"));
        let obs = Observation {
            input_tokens: input,
            output_tokens: count("output_tokens").or_else(|| count("completion_tokens")),
            cached_tokens: cached.filter(|&n| input.is_some_and(|i| n <= i)),
            ..Default::default()
        };
        self.edit(|doc| {
            let entry = doc.execution_model(provider, model, now)?;
            if obs.valid() {
                entry.observe(obs);
            } else {
                entry.probe_status = Status::Observed;
                entry.provenance = Provenance::Observed;
            }
            Ok(())
        })
    }

    pub(crate) fn record_worker(
        &self,
        run: &str,
        provider: ProviderKind,
        model: &str,
        kind: TaskKind,
        at_ms: i64,
        outcome: &WorkerOutcome,
    ) -> Result<()> {
        if !outcome.valid() || !valid_id(model) {
            return Err(Error::Invalid);
        }
        let at = DateTime::from_timestamp_millis(at_ms).ok_or(Error::Invalid)?;
        self.edit(|doc| {
            let entry = doc.execution_model(provider.as_str(), model, at)?;
            if entry
                .samples
                .iter()
                .any(|s| s.worker.as_ref().is_some_and(|w| w.run == run))
            {
                return Ok(());
            }
            entry.observe(Observation {
                worker: Some(WorkerSample {
                    run: run.into(),
                    kind,
                    at_ms,
                    status: outcome.http_status,
                    success: outcome.success,
                    latency_ms: outcome.latency_ms,
                }),
                input_tokens: outcome.input_tokens,
                cached_tokens: outcome.cached_tokens,
                output_tokens: outcome.output_tokens,
                first_pass_accepted: outcome.accepted,
                ..Default::default()
            });
            Ok(())
        })
    }
}
