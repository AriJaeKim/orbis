// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! Per-process CPU/RSS sampling and bounded, chronological snapshot history.
#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::time::Instant;
use sysinfo::MINIMUM_CPU_UPDATE_INTERVAL;
#[cfg(not(windows))]
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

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

#[cfg(not(windows))]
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

#[cfg(not(windows))]
fn refresh(system: &mut System, pid: Pid) -> bool {
    // Keep the original Windows process handle pinned even across a missed refresh.
    // Only expose the cached row when this refresh actually observed the PID.
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        false,
        ProcessRefreshKind::nothing()
            .with_cpu()
            .with_memory()
            .without_tasks(),
    ) == 1
}

/// Tracks the process observed at attachment. On Windows and Linux the pinned handle
/// or proc directory still refers to the original process after numeric PID reuse.
pub struct ProcessSampler {
    identity: ProcessIdentity,
    #[cfg(windows)]
    handle: fw_core::windows_host::ProcessHandle,
    #[cfg(windows)]
    last_cpu_ticks_100ns: u64,
    #[cfg(not(windows))]
    cpu: System,
    last_refresh: Instant,
    #[cfg(target_os = "linux")]
    proc_dir: std::fs::File,
}

impl ProcessSampler {
    pub fn attach(pid: u32) -> Option<Self> {
        #[cfg(windows)]
        {
            let handle = fw_core::windows_host::ProcessHandle::open(pid).ok()?;
            let reading = handle.query().ok()?;
            if !reading.alive {
                return None;
            }
            let identity = ProcessIdentity {
                pid,
                start_time_ms: reading.start_time_ms,
            };
            Some(Self {
                identity,
                handle,
                last_cpu_ticks_100ns: reading.cpu_ticks_100ns,
                last_refresh: Instant::now(),
            })
        }
        #[cfg(not(windows))]
        {
            let pid = Pid::from_u32(pid);
            #[cfg(target_os = "linux")]
            let proc_dir = std::fs::File::open(format!("/proc/{pid}")).ok()?;
            let mut cpu = System::new();
            if !refresh(&mut cpu, pid) {
                return None;
            }
            let identity = ProcessIdentity::read(&cpu, pid)?;
            Some(Self {
                identity,
                cpu,
                last_refresh: Instant::now(),
                #[cfg(target_os = "linux")]
                proc_dir,
            })
        }
    }

    pub fn identity(&self) -> ProcessIdentity {
        self.identity
    }

    /// Blocks until the CPU baseline is old enough. Returns None if the
    /// refresh lost the process or its identity changed.
    pub fn sample(&mut self) -> Option<ProcessSample> {
        std::thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL.saturating_sub(self.last_refresh.elapsed()));
        #[cfg(windows)]
        {
            let now = Instant::now();
            let elapsed_s = now.saturating_duration_since(self.last_refresh).as_secs_f64();
            let reading = self.handle.query().ok()?;
            self.last_refresh = now;
            if !reading.alive || reading.start_time_ms != self.identity.start_time_ms {
                return None;
            }
            let delta_ticks = reading.cpu_ticks_100ns.saturating_sub(self.last_cpu_ticks_100ns);
            self.last_cpu_ticks_100ns = reading.cpu_ticks_100ns;
            let cpu_percent = if elapsed_s > 0.0 {
                ((delta_ticks as f64 / 10_000_000.0) / elapsed_s * 100.0) as f32
            } else {
                0.0
            };
            if !cpu_percent.is_finite() {
                return None;
            }
            Some(ProcessSample {
                identity: self.identity,
                cpu_percent: cpu_percent.max(0.0),
                resident_bytes: reading.resident_bytes,
            })
        }
        #[cfg(not(windows))]
        {
            let pid = Pid::from_u32(self.identity.pid);
            let observed = refresh(&mut self.cpu, pid);
            self.last_refresh = Instant::now();
            if !observed || ProcessIdentity::read(&self.cpu, pid)? != self.identity {
                return None;
            }
            #[cfg(target_os = "linux")]
            {
                use std::os::fd::AsRawFd;
                // Lookup relative to the pinned directory after refresh. This
                // fails if the original process died, including same-second reuse.
                std::fs::metadata(format!("/proc/self/fd/{}/stat", self.proc_dir.as_raw_fd()))
                    .ok()?;
            }
            let process = self.cpu.process(pid)?;
            Some(ProcessSample {
                identity: self.identity,
                cpu_percent: process.cpu_usage(),
                resident_bytes: process.memory(),
            })
        }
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
        self.expire(now);
        while self.snapshots.len() > count || self.retained_bytes > bytes {
            self.retained_bytes -= self.snapshots.pop_front().unwrap().bytes();
        }
    }

    /// Advance the inclusive retention window even when collection failed.
    pub fn expire(&mut self, now: u64) {
        let oldest = now.saturating_sub(HISTORY_RETENTION_MS);
        while self
            .snapshots
            .front()
            .is_some_and(|s| s.sampled_at_ms < oldest)
        {
            self.retained_bytes -= self.snapshots.pop_front().unwrap().bytes();
        }
    }

    /// After a missed sample the clock may have stepped behind the newest row.
    pub fn latest_at(&self, now: u64) -> Option<&Snapshot> {
        let latest = self.snapshots.back()?;
        let sample = if latest.sampled_at_ms <= now {
            latest
        } else {
            let end = self.snapshots.partition_point(|s| s.sampled_at_ms <= now);
            self.snapshots.get(end.checked_sub(1)?)?
        };
        (now - sample.sampled_at_ms <= HISTORY_RETENTION_MS).then_some(sample)
    }

    /// Inclusive window ending at now, oldest first.
    pub fn window(&self, now: u64, window_ms: u64) -> impl Iterator<Item = &Snapshot> {
        let oldest = now.saturating_sub(window_ms.min(HISTORY_RETENTION_MS));
        let start = self.snapshots.partition_point(|s| s.sampled_at_ms < oldest);
        let end = self.snapshots.partition_point(|s| s.sampled_at_ms <= now);
        self.snapshots.range(start..end)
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
    fn missed_samples_expire_rows_and_respect_clock_rollback() {
        let mut history = History::default();
        for t in [5, 10, 10, 15] {
            history.record(snapshot(t, 1));
        }
        let latest = |h: &History, now| h.latest_at(now).map(|s| s.sampled_at_ms);
        assert_eq!(latest(&history, 4), None);
        assert_eq!(latest(&history, 12), Some(10));
        history.expire(HISTORY_RETENTION_MS + 15);
        assert_eq!(latest(&history, HISTORY_RETENTION_MS + 15), Some(15));
        assert_eq!(history.retained_bytes, snapshot(15, 1).bytes());
        history.expire(HISTORY_RETENTION_MS + 16);
        assert_eq!(latest(&history, HISTORY_RETENTION_MS + 16), None);
        assert_eq!(history.retained_bytes, 0);
    }

    #[test]
    fn wrapped_window_includes_duplicate_boundaries() {
        let mut h = History::default();
        for n in 0..10_000 {
            h.record(snapshot(n / 2, 0));
        }
        assert_eq!(times(&h, 4998, 1), [4997, 4997, 4998, 4998]);
        assert_eq!(times(&h, 4999, 0), [4999, 4999]);
        assert!(times(&h, 0, 0).is_empty());
    }

    #[test]
    #[ignore = "manual timing comparison"]
    fn timing_history_window() {
        use std::hint::black_box;
        let mut h = History::default();
        for n in 1..=MAX_HISTORY_SNAPSHOTS as u64 {
            h.record(snapshot(n, 0));
        }
        let run = |query: &dyn Fn(u64) -> usize| {
            let start = Instant::now();
            for _ in 0..10_000 {
                assert_eq!(
                    black_box(query(black_box(MAX_HISTORY_SNAPSHOTS as u64))),
                    10
                );
            }
            start.elapsed()
        };
        let linear = run(&|now| {
            h.snapshots
                .iter()
                .filter(|s| (now - 9..=now).contains(&s.sampled_at_ms))
                .count()
        });
        let indexed = run(&|now| h.window(now, 9).count());
        eprintln!("10k windows: linear {linear:?}, indexed {indexed:?}");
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
