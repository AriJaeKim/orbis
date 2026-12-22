use super::*;
use std::{sync::mpsc, time::Duration};
pub const MAX_PROBE_TOKENS: u64 = 512;
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_PROBES_PER_HOUR: usize = 4;

#[derive(Clone, Copy, Debug)]
pub struct Budget {
    pub max_tokens: u64,
    pub timeout: Duration,
}

/// Implementations must enforce both limits at the transport, including prompt
/// tokens. The registry also limits caller wait and rejects over-budget reports.
pub trait ModelProbeRunner: Send + Sync + std::fmt::Debug {
    /// True only for runners verifying an exact model ID without inference.
    fn catalog_only(&self) -> bool {
        false
    }
    fn run(&self, provider: &str, id: &str, budget: Budget) -> Result<Observation>;
}
impl ModelRegistry {
    pub fn probe_pending(&self, provider: Option<&str>, now: DateTime<Utc>) -> Result<Model> {
        if self.runner.is_none() {
            return Err(Error::NoRunner);
        }
        let target = self
            .list()?
            .into_iter()
            .find(|m| {
                m.source == Source::AutoIngested
                    && m.probe_status == Status::Pending
                    && !m.efficiency_profile.pinned_by_user
                    && provider.is_none_or(|p| p == m.provider_id)
            })
            .ok_or(Error::Missing)?;
        self.probe(&target.model_id, Some(&target.provider_id), now)
    }

    pub fn probe(&self, id: &str, provider: Option<&str>, now: DateTime<Utc>) -> Result<Model> {
        let runner = self.runner.clone().ok_or(Error::NoRunner)?;
        // Reserve before any I/O. Failed attempts count across daemon restarts.
        let target = self.edit(|doc| {
            let m = &doc.models[doc.index(id, provider)?];
            doc.attempts
                .retain(|t| now - *t < chrono::Duration::hours(1));
            if doc.attempts.len() >= MAX_PROBES_PER_HOUR {
                return Err(Error::Budget);
            }
            doc.attempts.push(now);
            Ok(m.clone())
        })?;
        let (tx, rx) = mpsc::sync_channel(1);
        let catalog_only = runner.catalog_only();
        let name = target.model_id.clone();
        let provider = target.provider_id.clone();
        std::thread::Builder::new()
            .spawn(move || {
                let result = runner.run(
                    &provider,
                    &name,
                    Budget {
                        max_tokens: MAX_PROBE_TOKENS,
                        timeout: PROBE_TIMEOUT,
                    },
                );
                let _ = tx.send(result);
            })
            .map_err(|_| Error::Unavailable)?;
        let obs = rx
            .recv_timeout(PROBE_TIMEOUT)
            .map_err(|_| Error::Failed)??;
        let total = obs
            .input_tokens
            .zip(obs.output_tokens)
            .and_then(|(i, o)| i.checked_add(o))
            .ok_or(Error::Failed)?;
        if total > MAX_PROBE_TOKENS {
            return Err(Error::Budget);
        }
        if (catalog_only && (total != 0 || !obs.capabilities.valid()))
            || (!catalog_only && !obs.valid())
        {
            return Err(Error::Failed);
        }
        self.edit(|doc| {
            let i = doc.index(id, Some(&target.provider_id))?;
            let m = &mut doc.models[i];
            if m.discovered_at != target.discovered_at {
                return Err(Error::Conflict);
            }
            if catalog_only {
                if !m.efficiency_profile.pinned_by_user && m.source != Source::UserCustom {
                    let mut caps = obs.capabilities;
                    caps.fill(m.capabilities.clone());
                    m.capabilities = caps;
                    m.refresh();
                }
                m.probe_status = Status::Observed;
            } else {
                m.observe(obs);
            }
            Ok(m.clone())
        })
    }
}
