//! A read-only projection of the warm ledgers. No second controller or spend store.
use super::*;

const MAX_CU_PER_HOUR: f64 = 20.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuntimeInfo {
    pub runtime_id: String,
    pub tier: GpuTier,
    pub status: ColabRuntimeState,
    pub endpoint_url: Option<String>,
    pub endpoint_health: String,
    pub pinned: bool,
    pub lease_id: Option<String>,
    pub job: Option<String>,
    pub busy: Option<bool>,
    pub idle_timeout_s: Option<u64>,
    pub settled_cu: f64,
    pub committed_cu: Option<f64>,
    pub cu_per_hour: Option<f64>,
    pub teardown_verified: bool,
}

impl RuntimeInfo {
    pub(crate) fn active(&self) -> bool {
        self.status != ColabRuntimeState::Stopped
    }

    pub(crate) fn is_dispatch_ready_health(&self) -> bool {
        matches!(self.endpoint_health.as_str(), "ready" | "healthy")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuntimeFleet {
    pub max_concurrent_runtimes: u8,
    pub runtimes: Vec<RuntimeInfo>,
    pub cu_per_hour: Option<f64>,
    pub committed_cu: Option<f64>,
    pub active_workers: Option<usize>,
}

impl RuntimeFleet {
    pub(super) fn collect(limit: u8, runtimes: Vec<RuntimeInfo>, complete: bool) -> Self {
        let active = || runtimes.iter().filter(|r| r.active());
        let total = |field: fn(&RuntimeInfo) -> Option<f64>| {
            let total = active().map(field).sum::<Option<f64>>()?;
            (complete && total.is_finite()).then_some(total)
        };
        Self {
            max_concurrent_runtimes: limit,
            cu_per_hour: total(|r| r.cu_per_hour),
            committed_cu: total(|r| r.committed_cu),
            active_workers: complete.then(|| active().filter(|r| !r.pinned).count()),
            runtimes,
        }
    }

    pub(crate) fn has_headroom(&self, status: &ColabStatus) -> bool {
        self.cu_per_hour
            .is_some_and(|rate| (0.0..MAX_CU_PER_HOUR).contains(&rate))
            && matches!((status.daily_settled_cu,self.committed_cu,status.daily_cu_cap),
            (Some(spent),Some(reserved),Some(cap)) if spent + reserved < cap)
    }

    pub(crate) fn can_dispatch(&self, status: &ColabStatus, url: &str) -> bool {
        if !self
            .cu_per_hour
            .is_some_and(|rate| rate > 0. && rate <= MAX_CU_PER_HOUR)
        {
            return false;
        }
        let legacy =
            self.max_concurrent_runtimes == 1 && self.runtimes.iter().all(|r| r.lease_id.is_none());
        // Inference consumes an existing reservation. Only new starts need spare CU.
        let funded = matches!(
            (status.daily_settled_cu, self.committed_cu, status.daily_cu_cap),
            (Some(spent), Some(reserved), Some(cap)) if spent + reserved <= cap
        );
        self.runtimes.iter().any(|r| {
            let legacy_ready =
                legacy && matches!(r.endpoint_health.as_str(), "ready" | "healthy" | "unknown");
            let managed_ready = funded
                && r.lease_id.as_deref().is_some_and(|l| !l.is_empty())
                && r.is_dispatch_ready_health()
                && r.committed_cu.is_some();
            r.status == ColabRuntimeState::Running
                && (url.is_empty() || r.endpoint_url.as_deref() == Some(url))
                && (legacy_ready || managed_ready)
        })
    }

    pub(super) fn admit(&self, id: &str, status: &ColabStatus) -> Result<(), ColabError> {
        let active: Vec<_> = self.runtimes.iter().filter(|r| r.active()).collect();
        if active.iter().any(|r| r.runtime_id == id)
            || active.len() >= usize::from(self.max_concurrent_runtimes)
        {
            return Err(ColabError::Conflict(
                "runtime already active or concurrency limit reached".into(),
            ));
        }
        if !active.is_empty() {
            if active
                .iter()
                .any(|r| r.status != ColabRuntimeState::Running || r.lease_id.is_none())
                || !self
                    .cu_per_hour
                    .is_some_and(|rate| rate > 0. && rate < MAX_CU_PER_HOUR)
            {
                return Err(ColabError::CuBudgetUnknown);
            }
            let reserved = self.committed_cu.ok_or(ColabError::CuBudgetUnknown)?;
            let used = status.daily_settled_cu.ok_or(ColabError::CuBudgetUnknown)? + reserved;
            let cap = status.daily_cu_cap.ok_or(ColabError::CuBudgetUnknown)?;
            if used >= cap {
                return Err(ColabError::CuCapReached {
                    settled_cu: used,
                    cap_cu: cap,
                });
            }
        }
        Ok(())
    }

    pub(super) fn target(&self, id: &str, lease: &str) -> Result<&RuntimeInfo, ColabError> {
        self.runtimes
            .iter()
            .find(|r| {
                r.runtime_id == id
                    && !r.pinned
                    && r.active()
                    && r.lease_id.as_deref() == Some(lease)
                    && !lease.is_empty()
            })
            .ok_or_else(|| ColabError::Conflict("unknown, pinned or stale runtime lease".into()))
    }
}
