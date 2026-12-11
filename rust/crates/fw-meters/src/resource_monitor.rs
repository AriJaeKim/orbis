// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! Per-process CPU/RSS sampling and bounded, chronological snapshot history.
#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::time::Instant;
use sysinfo::{MINIMUM_CPU_UPDATE_INTERVAL, Pid, ProcessRefreshKind, ProcessesToUpdate, System};

const MS_PER_SECOND: u64 = 1_000;
pub const HISTORY_RETENTION_MS: u64 = 60 * 60 * MS_PER_SECOND;
pub const MAX_HISTORY_SNAPSHOTS: usize = 3_600;
pub const MAX_HISTORY_RETAINED_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProcessIdentity {
    pub pid: u32,
    /// Unix epoch milliseconds, at sysinfo's one-second resolution.
    pub start_time_ms: u64,
}

impl ProcessIdentity {
    fn read(system: &System, pid: Pid) -> Option<Self> {
        let seconds = system.process(pid)?.start_time();
        (seconds != 0).then_some(Self {
            pid: pid.as_u32(),
            start_time_ms: seconds.checked_mul(MS_PER_SECOND)?,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ProcessSample {
    pub identity: ProcessIdentity,
    /// One fully utilized logical CPU is 100 percent.
    pub cpu_percent: f32,
    pub resident_bytes: u64,
}

fn refresh(system: &mut System, pid: Pid, kind: ProcessRefreshKind) {
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, kind.without_tasks());
}

/// Tracks the process observed at attachment. Retain the sampler for its lifetime.
/// On Windows sysinfo keeps the original kernel process handle in the unrefreshed
/// identity table. On Linux the proc directory refers to the original process
/// even after its numeric PID has been reassigned.
pub struct ProcessSampler {
    identity: ProcessIdentity,
    cpu: System,
    last_refresh: Instant,
    #[cfg(windows)]
    _identity_table: System,
    #[cfg(target_os = "linux")]
    proc_dir: std::fs::File,
}

impl ProcessSampler {
    pub fn attach(pid: u32) -> Option<Self> {
        let pid = Pid::from_u32(pid);
        #[cfg(target_os = "linux")]
        let proc_dir = std::fs::File::open(format!("/proc/{pid}")).ok()?;
        let mut details = System::new();
        refresh(&mut details, pid, ProcessRefreshKind::nothing());
        let identity = ProcessIdentity::read(&details, pid)?;
        let mut cpu = System::new();
        refresh(&mut cpu, pid, ProcessRefreshKind::nothing().with_cpu());
        if ProcessIdentity::read(&cpu, pid)? != identity {
            return None;
        }
        Some(Self {
            identity,
            cpu,
            last_refresh: Instant::now(),
            #[cfg(windows)]
            _identity_table: details,
            #[cfg(target_os = "linux")]
            proc_dir,
        })
    }

    pub fn identity(&self) -> ProcessIdentity {
        self.identity
    }

    /// Blocks until the CPU baseline is old enough. Returns None if either
    /// refresh lost the process or its identity changed.
    pub fn sample(&mut self) -> Option<ProcessSample> {
        std::thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL.saturating_sub(self.last_refresh.elapsed()));
        let pid = Pid::from_u32(self.identity.pid);
        refresh(&mut self.cpu, pid, ProcessRefreshKind::nothing().with_cpu());
        self.last_refresh = Instant::now();
        let mut details = System::new();
        refresh(
            &mut details,
            pid,
            ProcessRefreshKind::nothing().with_memory(),
        );
        if ProcessIdentity::read(&self.cpu, pid)? != self.identity
            || ProcessIdentity::read(&details, pid)? != self.identity
        {
            return None;
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            // Lookup relative to the pinned directory after both reads. This
            // fails if the original process died, including same-second reuse.
            std::fs::metadata(format!("/proc/self/fd/{}/stat", self.proc_dir.as_raw_fd())).ok()?;
        }
        Some(ProcessSample {
            identity: self.identity,
            cpu_percent: self.cpu.process(pid)?.cpu_usage(),
            resident_bytes: details.process(pid)?.memory(),
        })
    }
}

#[derive(Debug)]
pub struct Snapshot {
    pub sampled_at_ms: u64,
    pub processes: Box<[ProcessSample]>,
}

impl Snapshot {
    fn bytes(&self) -> usize {
        size_of::<Self>() + size_of_val(self.processes.as_ref())
    }
}

#[derive(Default)]
pub struct History {
    snapshots: VecDeque<Snapshot>,
    retained_bytes: usize,
}

impl History {
    pub fn record(&mut self, snapshot: Snapshot) {
        self.record_with_limits(snapshot, MAX_HISTORY_SNAPSHOTS, MAX_HISTORY_RETAINED_BYTES);
    }

    fn record_with_limits(&mut self, snapshot: Snapshot, count: usize, bytes: usize) {
        let now = snapshot.sampled_at_ms;
        // A backward clock step invalidates the future tail.
        while self.snapshots.back().is_some_and(|s| s.sampled_at_ms > now) {
            self.retained_bytes -= self.snapshots.pop_back().unwrap().bytes();
        }
        self.retained_bytes += snapshot.bytes();
        self.snapshots.push_back(snapshot);
        let oldest = now.saturating_sub(HISTORY_RETENTION_MS);
        while self
            .snapshots
            .front()
            .is_some_and(|s| s.sampled_at_ms < oldest)
            || self.snapshots.len() > count
            || self.retained_bytes > bytes
        {
            self.retained_bytes -= self.snapshots.pop_front().unwrap().bytes();
        }
    }

    /// Inclusive window ending at now, oldest first.
    pub fn window(&self, now: u64, window_ms: u64) -> impl Iterator<Item = &Snapshot> {
        let range = now.saturating_sub(window_ms.min(HISTORY_RETENTION_MS))..=now;
        self.snapshots
            .iter()
            .filter(move |s| range.contains(&s.sampled_at_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(sampled_at_ms: u64, processes: usize) -> Snapshot {
        let sample = ProcessSample {
            identity: ProcessIdentity {
                pid: 1,
                start_time_ms: MS_PER_SECOND,
            },
            cpu_percent: 0.0,
            resident_bytes: 100,
        };
        Snapshot {
            sampled_at_ms,
            processes: vec![sample; processes].into_boxed_slice(),
        }
    }

    fn times(history: &History, now: u64, window: u64) -> Vec<u64> {
        history
            .window(now, window)
            .map(|s| s.sampled_at_ms)
            .collect()
    }

    #[test]
    fn count_and_bytes_evict_oldest() {
        let mut history = History::default();
        for t in 1..=3 {
            history.record_with_limits(snapshot(t, 0), 2, usize::MAX);
        }
        assert_eq!(times(&history, 3, 3), [2, 3]);
        let bytes = snapshot(4, 2).bytes();
        history.record_with_limits(snapshot(4, 2), 10, bytes);
        assert_eq!(times(&history, 4, 4), [4]);
        history.record_with_limits(snapshot(5, 3), 10, bytes);
        assert_eq!(history.retained_bytes, 0);
        assert!(history.snapshots.is_empty());
    }

    #[test]
    fn age_window_boundaries_and_clock_rollback() {
        let mut history = History::default();
        let now = HISTORY_RETENTION_MS + 2;
        for t in [1, 2, now] {
            history.record(snapshot(t, 0));
        }
        assert_eq!(history.snapshots.len(), 2);
        assert_eq!(times(&history, now, u64::MAX), [2, now]);
        assert_eq!(times(&history, now, 0), [now]);
        assert_eq!(times(&history, now - 1, u64::MAX), [2]);
        history.record(snapshot(3, 0));
        assert_eq!(times(&history, now, u64::MAX), [2, 3]);
    }

    #[test]
    fn samples_self_and_rejects_reused_pid() {
        let mut sampler = ProcessSampler::attach(std::process::id()).unwrap();
        let sample = sampler.sample().unwrap();
        assert_eq!(sample.identity.pid, std::process::id());
        assert!(sample.resident_bytes > 0);
        assert!(sample.cpu_percent.is_finite() && sample.cpu_percent >= 0.0);
        sampler.identity.start_time_ms -= MS_PER_SECOND;
        assert!(sampler.sample().is_none());
    }
}
