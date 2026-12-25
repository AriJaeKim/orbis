//! Host hardware (RAM, disk, CPU, uptime) probes for `/v1/live`.
use super::helpers::{GIB_BYTES, round_dp};
use crate::host::{
    CommitSnapshot, MemorySnapshot, sample_commit_memory, sample_cpu_pct, sample_disk,
    sample_memory, sample_uptime_s,
};
use fw_core::gpu_memory::{GpuReport, gpu_memory};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Host RAM metrics projected into `hardware.ram` (`None` when unavailable; never fabricated `0`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HardwareRamReport {
    pub used_gb: Option<f64>,
    pub avail_gb: Option<f64>,
    pub total_gb: Option<f64>,
    pub used_pct: Option<f64>,
    pub commit_used_gb: Option<f64>,
    pub commit_limit_gb: Option<f64>,
    pub commit_pct: Option<f64>,
}

/// Host primary disk metrics projected into `hardware.disk_c` (`None` when unavailable).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HardwareDiskReport {
    pub free_gb: Option<f64>,
    pub used_gb: Option<f64>,
    pub total_gb: Option<f64>,
    pub used_pct: Option<f64>,
}

/// Host CPU metrics projected into `hardware.cpu` (`None` when unavailable; never fabricated `0`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HardwareCpuReport {
    pub used_pct: Option<f64>,
    pub cores: Option<u64>,
}

/// Safe, bounded host hardware summary projected into `/v1/live`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HardwareReport {
    pub ram: HardwareRamReport,
    pub cpu: HardwareCpuReport,
    pub cpu_pct: Option<f64>,
    pub cpu_cores: Option<u64>,
    pub os_name: Option<String>,
    pub uptime_s: Option<u64>,
    pub disk_c: HardwareDiskReport,
    /// Display only. No gate or scheduler reads it.
    #[serde(default)]
    pub gpu: GpuReport,
}

/// Injectable host hardware prober for deterministic `/v1/live` projections.
pub trait HardwareProbeBackend: Send + Sync {
    fn probe_hardware(&self) -> HardwareReport;
}

/// Default zero-subprocess host hardware prober using OS memory/disk/CPU APIs (`None` when unavailable).
#[derive(Debug, Default, Clone)]
pub struct LocalHardwareProber;

/// Build [`HardwareRamReport`] from optional physical and commit memory samples,
/// falling back `commit_pct` to `used_pct` if commit memory isn't separately reported.
pub(crate) fn hardware_ram_from_samples(
    mem: Option<MemorySnapshot>,
    commit: Option<CommitSnapshot>,
) -> HardwareRamReport {
    let Some(snap) = mem else {
        return HardwareRamReport::default();
    };
    let used_bytes = snap.total_bytes.saturating_sub(snap.available_bytes);
    let used_pct = round_dp(snap.used_percent, 1);
    let (commit_used_gb, commit_limit_gb, commit_pct) = match commit {
        Some(c) => (
            round_dp(c.used_bytes as f64 / GIB_BYTES, 2),
            round_dp(c.limit_bytes as f64 / GIB_BYTES, 2),
            round_dp(c.used_percent, 1).or(used_pct),
        ),
        None => (None, None, used_pct),
    };
    HardwareRamReport {
        used_gb: round_dp(used_bytes as f64 / GIB_BYTES, 2),
        avail_gb: round_dp(snap.available_bytes as f64 / GIB_BYTES, 2),
        total_gb: round_dp(snap.total_bytes as f64 / GIB_BYTES, 2),
        used_pct,
        commit_used_gb,
        commit_limit_gb,
        commit_pct,
    }
}

impl HardwareProbeBackend for LocalHardwareProber {
    fn probe_hardware(&self) -> HardwareReport {
        let ram = hardware_ram_from_samples(sample_memory(), sample_commit_memory());

        let disk_root = if cfg!(windows) {
            Path::new("C:\\")
        } else {
            Path::new("/")
        };
        let disk_c = match sample_disk(disk_root) {
            Some(snap) => HardwareDiskReport {
                free_gb: round_dp(snap.free_bytes as f64 / GIB_BYTES, 1),
                used_gb: round_dp(snap.used_bytes as f64 / GIB_BYTES, 1),
                total_gb: round_dp(snap.total_bytes as f64 / GIB_BYTES, 1),
                used_pct: round_dp(snap.used_pct, 1),
            },
            None => HardwareDiskReport::default(),
        };

        let cpu_cores = std::thread::available_parallelism()
            .ok()
            .and_then(|n| u64::try_from(n.get()).ok());
        let cpu_pct = sample_cpu_pct();

        HardwareReport {
            ram,
            cpu: HardwareCpuReport {
                used_pct: cpu_pct,
                cores: cpu_cores,
            },
            cpu_pct,
            cpu_cores,
            os_name: Some(std::env::consts::OS.to_owned()),
            uptime_s: sample_uptime_s(),
            disk_c,
            gpu: gpu_memory(),
        }
    }
}
