//! Side-effect-free multi-host refill planning from one capacity snapshot.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

pub const DEFAULT_RAM_LIMIT_PCT: f64 = 90.0;
const SPILLOVER_RAM_PCT: f64 = 75.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostCapacity {
    pub host_id: String,
    pub label: String,
    pub ram_used_pct: Option<f64>,
    #[serde(default = "default_ram_limit_pct")]
    pub ram_limit_pct: f64,
    #[serde(default)]
    pub cpu_used_pct: Option<f64>,
    /// None skips the CPU check.
    #[serde(default)]
    pub cpu_limit_pct: Option<f64>,
    /// With a limit, whether an unknown CPU reading blocks the host.
    #[serde(default = "default_require_known_cpu")]
    pub require_known_cpu: bool,
    /// Total physical RAM in the same units as work estimates.
    pub total_ram_mb: Option<u64>,
    pub active_jobs: Option<usize>,
    pub max_heavy_jobs: Option<usize>,
    pub online: bool,
    pub supports_rust: bool,
    pub supports_desktop: bool,
    pub supports_python: bool,
}

fn default_ram_limit_pct() -> f64 {
    DEFAULT_RAM_LIMIT_PCT
}

fn default_require_known_cpu() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkKind {
    Rust,
    Python,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItem {
    pub id: String,
    pub kind: WorkKind,
    pub requires_rust: bool,
    pub requires_desktop: bool,
    /// Higher values go first.
    pub priority: i32,
    pub estimated_ram_mb: u64,
}

/// The planner produces a preview for the indicated local host ID.
#[derive(Debug, Clone, Copy)]
pub struct ShadowMode<'a> {
    pub local_host_id: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assignment {
    pub work_id: String,
    pub host_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostRejection {
    Offline,
    UnknownRam,
    RamLimit,
    UnknownCpu,
    CpuLimit,
    UnknownJobCapacity,
    JobLimit,
    MissingCapability,
    UnknownTotalRam,
    ProjectedRamLimit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    InvalidWorkId,
    DuplicateWorkId,
    NoEligibleHost(BTreeMap<String, HostRejection>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedWork {
    pub work_id: String,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostHeadroom {
    pub projected_ram_used_pct: Option<f64>,
    /// Projected remaining slots, or None when either job count is unknown.
    pub remaining_job_slots: Option<usize>,
    pub blocked_by: Option<HostRejection>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct RefillPlan {
    pub assignments: Vec<Assignment>,
    pub skipped_reasons: Vec<SkippedWork>,
    pub host_headroom: BTreeMap<String, HostHeadroom>,
    pub invalid_host_ids: BTreeSet<String>,
}

impl HostCapacity {
    /// Whether the CPU limit stops new work. An unknown reading does
    /// when `require_known_cpu` is set.
    pub fn cpu_gated(&self) -> bool {
        self.cpu_limit_pct.is_some_and(|limit| {
            !(0.0..=100.0).contains(&limit)
                || self
                    .cpu_used_pct
                    .map_or(self.require_known_cpu, |used| !(0.0..limit).contains(&used))
        })
    }

    /// Free job slots, or the reason this host cannot take work.
    pub fn headroom(&self) -> HostHeadroom {
        let ram = self.ram_used_pct.filter(|pct| (0.0..=100.0).contains(pct));
        let slots = self
            .active_jobs
            .zip(self.max_heavy_jobs)
            .map(|(active, max)| max.saturating_sub(active));
        let blocked_by = if !self.online {
            Some(HostRejection::Offline)
        } else if ram.is_none() || !(0.0..=100.0).contains(&self.ram_limit_pct) {
            Some(HostRejection::UnknownRam)
        } else if ram.is_some_and(|used| used >= self.ram_limit_pct) {
            Some(HostRejection::RamLimit)
        } else if self.cpu_gated() {
            Some(if self.cpu_used_pct.is_some() {
                HostRejection::CpuLimit
            } else {
                HostRejection::UnknownCpu
            })
        } else {
            match slots {
                None => Some(HostRejection::UnknownJobCapacity),
                Some(0) => Some(HostRejection::JobLimit),
                Some(_) => None,
            }
        };
        HostHeadroom {
            projected_ram_used_pct: ram,
            remaining_job_slots: slots,
            blocked_by,
        }
    }

    fn project_ram(&self, headroom: &HostHeadroom, item: &WorkItem) -> Result<f64, HostRejection> {
        if let Some(reason) = headroom.blocked_by {
            return Err(reason);
        }
        if ((item.requires_rust || item.kind == WorkKind::Rust) && !self.supports_rust)
            || (item.requires_desktop && !self.supports_desktop)
            || (item.kind == WorkKind::Python && !self.supports_python)
        {
            return Err(HostRejection::MissingCapability);
        }
        let used = headroom
            .projected_ram_used_pct
            .ok_or(HostRejection::UnknownRam)?;
        if item.estimated_ram_mb == 0 {
            return Ok(used);
        }
        let total = self
            .total_ram_mb
            .filter(|total| *total > 0)
            .ok_or(HostRejection::UnknownTotalRam)?;
        let projected = used + 100.0 * item.estimated_ram_mb as f64 / total as f64;
        if projected >= self.ram_limit_pct {
            return Err(HostRejection::ProjectedRamLimit);
        }
        Ok(projected)
    }
}

/// Plan by descending priority, then ascending work ID. Each placement consumes
/// one job slot and reserves its estimated RAM for the rest of the batch.
/// Prefer local placement until projected local RAM exceeds 75% for Rust/Python
/// work. Remote hosts tie-break by ascending ID. Duplicate host and work IDs
/// are excluded. The caller must revalidate capacity before any live launch.
pub fn plan_refills(mode: ShadowMode<'_>, hosts: &[HostCapacity], work: &[WorkItem]) -> RefillPlan {
    let mut plan = RefillPlan::default();
    let mut by_id = BTreeMap::new();
    for host in hosts {
        if host.host_id.is_empty() || by_id.insert(host.host_id.as_str(), host).is_some() {
            plan.invalid_host_ids.insert(host.host_id.clone());
        }
    }
    by_id.retain(|id, _| !plan.invalid_host_ids.contains(*id));
    plan.host_headroom = by_id
        .iter()
        .map(|(&id, host)| (id.to_owned(), host.headroom()))
        .collect();

    let mut queued: Vec<_> = work.iter().collect();
    queued.sort_by_key(|item| (Reverse(item.priority), &item.id));
    let mut seen = BTreeSet::new();
    let duplicates: BTreeSet<_> = work
        .iter()
        .filter_map(|item| (!seen.insert(item.id.as_str())).then_some(item.id.as_str()))
        .collect();

    for item in queued {
        let reason = if item.id.is_empty() {
            SkipReason::InvalidWorkId
        } else if duplicates.contains(item.id.as_str()) {
            SkipReason::DuplicateWorkId
        } else {
            let prefer_remote = (item.requires_rust
                || matches!(item.kind, WorkKind::Rust | WorkKind::Python))
                && plan
                    .host_headroom
                    .get(mode.local_host_id)
                    .and_then(|h| h.projected_ram_used_pct)
                    .is_some_and(|pct| pct > SPILLOVER_RAM_PCT);
            let mut rejections = BTreeMap::new();
            let mut selected = None;
            for (&id, host) in &by_id {
                match host.project_ram(&plan.host_headroom[id], item) {
                    Ok(ram) => {
                        let is_local = id == mode.local_host_id;
                        let rank = (is_local == prefer_remote, id);
                        if selected.is_none_or(|(best, _)| rank < best) {
                            selected = Some((rank, ram));
                        }
                    }
                    Err(reason) => {
                        rejections.insert(id.to_owned(), reason);
                    }
                }
            }
            if let Some(((_, id), ram)) = selected {
                let headroom = plan.host_headroom.get_mut(id).expect("known host");
                headroom.projected_ram_used_pct = Some(ram);
                headroom.remaining_job_slots = headroom.remaining_job_slots.map(|slots| slots - 1);
                if headroom.remaining_job_slots == Some(0) {
                    headroom.blocked_by = Some(HostRejection::JobLimit);
                }
                plan.assignments.push(Assignment {
                    work_id: item.id.clone(),
                    host_id: id.to_owned(),
                });
                continue;
            }
            SkipReason::NoEligibleHost(rejections)
        };
        plan.skipped_reasons.push(SkippedWork {
            work_id: item.id.clone(),
            reason,
        });
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL: &str = "dev-host";
    const REMOTE: &str = "dev-host-2";

    fn host(id: &str, ram: f64) -> HostCapacity {
        HostCapacity {
            host_id: id.into(),
            label: id.into(),
            ram_used_pct: Some(ram),
            ram_limit_pct: DEFAULT_RAM_LIMIT_PCT,
            cpu_used_pct: None,
            cpu_limit_pct: None,
            require_known_cpu: true,
            total_ram_mb: Some(10_000),
            active_jobs: Some(0),
            max_heavy_jobs: Some(2),
            online: true,
            supports_rust: true,
            supports_desktop: true,
            supports_python: true,
        }
    }

    #[test]
    fn unknown_cpu_blocks_a_host_only_when_required() {
        let at = |cpu_used_pct, require_known_cpu| HostCapacity {
            cpu_used_pct,
            cpu_limit_pct: Some(85.0),
            require_known_cpu,
            ..host(LOCAL, 10.0)
        };
        assert_eq!(at(None, true).headroom().blocked_by, Some(HostRejection::UnknownCpu));
        assert_eq!(at(None, false).headroom().blocked_by, None);
        for bad in [85.0, f64::NAN] {
            assert_eq!(at(Some(bad), false).headroom().blocked_by, Some(HostRejection::CpuLimit));
        }
    }

    fn work(id: &str, kind: WorkKind, priority: i32) -> WorkItem {
        WorkItem {
            id: id.into(),
            kind,
            requires_rust: false,
            requires_desktop: false,
            priority,
            estimated_ram_mb: 100,
        }
    }

    fn plan(hosts: &[HostCapacity], work: &[WorkItem]) -> RefillPlan {
        plan_refills(
            ShadowMode {
                local_host_id: LOCAL,
            },
            hosts,
            work,
        )
    }

    #[test]
    fn blocks_offline_and_invalid_or_capped_ram() {
        let cases = [
            (Some(20.0), false, HostRejection::Offline),
            (None, true, HostRejection::UnknownRam),
            (Some(f64::NAN), true, HostRejection::UnknownRam),
            (Some(f64::INFINITY), true, HostRejection::UnknownRam),
            (Some(-1.0), true, HostRejection::UnknownRam),
            (Some(90.0), true, HostRejection::RamLimit),
            (Some(99.0), true, HostRejection::RamLimit),
        ];
        for (ram_used_pct, online, reason) in cases {
            let host = HostCapacity {
                ram_used_pct,
                online,
                ..host(LOCAL, 40.0)
            };
            let result = plan(&[host], &[work("job", WorkKind::Rust, 1)]);
            assert!(result.assignments.is_empty());
            assert_eq!(result.host_headroom[LOCAL].blocked_by, Some(reason));
            assert_eq!(
                result.skipped_reasons[0].reason,
                SkipReason::NoEligibleHost(BTreeMap::from([(LOCAL.into(), reason)]))
            );
        }
    }

    #[test]
    fn host_guard_cpu_limit_blocks_at_90_and_95_percent_and_when_unknown() {
        for limit in [90.0, 95.0] {
            for (cpu_used_pct, reason) in [
                (Some(limit - 0.1), None),
                (Some(limit), Some(HostRejection::CpuLimit)),
                (Some(100.0), Some(HostRejection::CpuLimit)),
                (Some(f64::NAN), Some(HostRejection::CpuLimit)),
                (None, Some(HostRejection::UnknownCpu)),
            ] {
                let host = HostCapacity {
                    cpu_used_pct,
                    cpu_limit_pct: Some(limit),
                    ..host(LOCAL, 40.0)
                };
                assert_eq!(host.headroom().blocked_by, reason, "{cpu_used_pct:?} of {limit}");
                assert_eq!(host.cpu_gated(), reason.is_some());
            }
        }
    }

    #[test]
    fn preserves_unknown_counts_and_enforces_job_limit() {
        for (active_jobs, max_heavy_jobs, remaining, reason) in [
            (None, Some(2), None, HostRejection::UnknownJobCapacity),
            (Some(0), None, None, HostRejection::UnknownJobCapacity),
            (Some(2), Some(2), Some(0), HostRejection::JobLimit),
            (Some(3), Some(2), Some(0), HostRejection::JobLimit),
        ] {
            let host = HostCapacity {
                active_jobs,
                max_heavy_jobs,
                ..host(LOCAL, 40.0)
            };
            let result = plan(&[host], &[work("job", WorkKind::Other, 1)]);
            assert!(result.assignments.is_empty());
            assert_eq!(result.host_headroom[LOCAL].remaining_job_slots, remaining);
            assert_eq!(result.host_headroom[LOCAL].blocked_by, Some(reason));
        }
    }

    #[test]
    fn enforces_rust_python_and_desktop_capabilities() {
        let local = HostCapacity {
            supports_rust: false,
            supports_python: false,
            supports_desktop: false,
            ..host(LOCAL, 30.0)
        };
        let jobs = [
            work("rust", WorkKind::Rust, 0),
            work("python", WorkKind::Python, 0),
            WorkItem {
                requires_desktop: true,
                ..work("desktop", WorkKind::Other, 0)
            },
            WorkItem {
                requires_rust: true,
                ..work("requires-rust", WorkKind::Other, 0)
            },
        ];
        let result = plan(&[local], &jobs);
        assert!(result.assignments.is_empty());
        assert_eq!(result.skipped_reasons.len(), jobs.len());
        assert!(result.skipped_reasons.iter().all(|skip| skip.reason
            == SkipReason::NoEligibleHost(BTreeMap::from([(
                LOCAL.into(),
                HostRejection::MissingCapability
            )]))));
    }

    #[test]
    fn orders_by_priority_then_id_and_reserves_slots() {
        let jobs = [
            work("a", WorkKind::Other, 0),
            work("c", WorkKind::Other, 5),
            work("b", WorkKind::Other, 5),
        ];
        let result = plan(&[host(LOCAL, 40.0)], &jobs);
        let ids: Vec<_> = result
            .assignments
            .iter()
            .map(|a| a.work_id.as_str())
            .collect();
        assert_eq!(ids, ["b", "c"]);
        assert_eq!(result.skipped_reasons[0].work_id, "a");
        assert_eq!(result.host_headroom[LOCAL].remaining_job_slots, Some(0));
    }

    #[test]
    fn spills_heavy_work_only_above_threshold_and_falls_back() {
        for kind in [WorkKind::Rust, WorkKind::Python] {
            for (ram, remote_ram, expected) in [
                (75.0, 25.0, LOCAL),
                (75.1, 25.0, REMOTE),
                (76.0, 90.0, LOCAL),
            ] {
                let result = plan(
                    &[host(LOCAL, ram), host(REMOTE, remote_ram)],
                    &[work("job", kind, 0)],
                );
                assert_eq!(result.assignments[0].host_id, expected);
            }
        }
        let result = plan(
            &[host(LOCAL, 80.0), host(REMOTE, 20.0)],
            &[work("job", WorkKind::Other, 0)],
        );
        assert_eq!(result.assignments[0].host_id, LOCAL);
    }

    #[test]
    fn charges_ram_per_assignment_and_rejects_at_projected_cap() {
        let result = plan(
            &[host(LOCAL, 88.0)],
            &[work("a", WorkKind::Other, 0), work("b", WorkKind::Other, 0)],
        );
        assert_eq!(result.assignments.len(), 1);
        assert_eq!(
            result.host_headroom[LOCAL].projected_ram_used_pct,
            Some(89.0)
        );
        assert_eq!(
            result.skipped_reasons[0].reason,
            SkipReason::NoEligibleHost(BTreeMap::from([(
                LOCAL.into(),
                HostRejection::ProjectedRamLimit
            )]))
        );
    }

    #[test]
    fn fails_closed_when_a_nonzero_estimate_cannot_be_converted() {
        let local = HostCapacity {
            total_ram_mb: None,
            ..host(LOCAL, 40.0)
        };
        let result = plan(&[local], &[work("job", WorkKind::Other, 0)]);
        assert!(result.assignments.is_empty());
        assert_eq!(
            result.skipped_reasons[0].reason,
            SkipReason::NoEligibleHost(BTreeMap::from([(
                LOCAL.into(),
                HostRejection::UnknownTotalRam
            )]))
        );
    }

    #[test]
    fn host_tie_break_and_plan_are_input_order_independent() {
        let mut hosts = [
            host("z-remote", 10.0),
            host(LOCAL, 77.0),
            host(REMOTE, 25.0),
        ];
        let mut jobs = [work("b", WorkKind::Rust, 0), work("a", WorkKind::Rust, 0)];
        let result = plan(&hosts, &jobs);
        assert_eq!(result.assignments[0].host_id, REMOTE);
        hosts.reverse();
        jobs.reverse();
        assert_eq!(result, plan(&hosts, &jobs));
    }

    #[test]
    fn excludes_ambiguous_host_and_work_ids() {
        let result = plan(
            &[host(LOCAL, 20.0), host(LOCAL, 30.0), host(REMOTE, 20.0)],
            &[
                work("duplicate", WorkKind::Other, 0),
                work("duplicate", WorkKind::Rust, 3),
                work("unique", WorkKind::Other, 0),
            ],
        );
        assert_eq!(result.invalid_host_ids, BTreeSet::from([LOCAL.into()]));
        assert_eq!(
            result.assignments,
            [Assignment {
                work_id: "unique".into(),
                host_id: REMOTE.into()
            }]
        );
        assert_eq!(result.skipped_reasons.len(), 2);
        assert!(
            result
                .skipped_reasons
                .iter()
                .all(|skip| skip.reason == SkipReason::DuplicateWorkId)
        );
    }

    #[test]
    fn missing_ram_limit_deserializes_to_ninety_percent() {
        let mut value = serde_json::to_value(host(LOCAL, 90.0)).unwrap();
        value.as_object_mut().unwrap().remove("ram_limit_pct");
        let decoded: HostCapacity = serde_json::from_value(value).unwrap();
        assert_eq!(decoded.ram_limit_pct, 90.0);
        assert_eq!(decoded.headroom().blocked_by, Some(HostRejection::RamLimit));
    }
}
