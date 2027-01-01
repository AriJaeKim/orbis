//! Host memory pressure, read straight from the operating system.
//!
//! The reader never spawns a subprocess: it is meant to run while the machine is short of
//! memory. Windows uses `GlobalMemoryStatusEx`, Linux reads `/proc/meminfo`, and macOS
//! reads Mach host statistics. Unknown is `None`, never zero.

/// Used share of physical memory, in percent, at or above which pressure is `Warning`.
pub const WARNING_USED_PERCENT: f64 = 80.0;
/// Used share of physical memory, in percent, at or above which pressure is `Critical`.
pub const CRITICAL_USED_PERCENT: f64 = 90.0;

const PERCENT_SCALE: f64 = 100.0;

/// How short of physical memory the host is. An unknown reading is `Option::None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MemoryPressure {
    Normal,
    Warning,
    Critical,
}

/// One reading of host physical memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MemorySnapshot {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_percent: f64,
    pub pressure: MemoryPressure,
}

/// One reading of host commit memory (RAM + page/swap commit limit).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CommitSnapshot {
    pub used_bytes: u64,
    pub limit_bytes: u64,
    pub used_percent: f64,
}

/// Classifies a used percentage; anything outside `0..=100` or not finite is unknown.
pub fn classify_used_percent(used_percent: f64) -> Option<MemoryPressure> {
    if !used_percent.is_finite() || !(0.0..=PERCENT_SCALE).contains(&used_percent) {
        return None;
    }
    Some(if used_percent >= CRITICAL_USED_PERCENT {
        MemoryPressure::Critical
    } else if used_percent >= WARNING_USED_PERCENT {
        MemoryPressure::Warning
    } else {
        MemoryPressure::Normal
    })
}

/// Builds a snapshot from raw byte counts. A zero total or more available than total is unknown.
pub fn snapshot_from_bytes(total_bytes: u64, available_bytes: u64) -> Option<MemorySnapshot> {
    if total_bytes == 0 || available_bytes > total_bytes {
        return None;
    }
    let used = total_bytes - available_bytes;
    let used_percent = used as f64 / total_bytes as f64 * PERCENT_SCALE;
    let pressure = classify_used_percent(used_percent)?;
    Some(MemorySnapshot {
        total_bytes,
        available_bytes,
        used_percent,
        pressure,
    })
}

/// Parses `/proc/meminfo` text. Requires both `MemTotal` and `MemAvailable` (no `MemFree`
/// fallback, which would overstate pressure); values must be in `kB`.
pub fn parse_meminfo(text: &str) -> Option<MemorySnapshot> {
    const BYTES_PER_KIB: u64 = 1024;
    let field = |name: &str| -> Option<u64> {
        let rest = text
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
        let mut parts = rest.split_whitespace();
        let value: u64 = parts.next()?.parse().ok()?;
        match parts.next() {
            Some("kB") => value.checked_mul(BYTES_PER_KIB),
            _ => None,
        }
    };
    snapshot_from_bytes(field("MemTotal")?, field("MemAvailable")?)
}

/// Reads host memory now. `None` when the platform is unsupported or the read fails.
pub fn sample_memory() -> Option<MemorySnapshot> {
    platform::sample()
}

/// Builds a commit-memory snapshot from limit and used bytes. Zero limit fails closed.
pub fn commit_snapshot_from_bytes(limit_bytes: u64, used_bytes: u64) -> Option<CommitSnapshot> {
    if limit_bytes == 0 {
        return None;
    }
    let used_percent = (used_bytes as f64 / limit_bytes as f64 * PERCENT_SCALE).clamp(0.0, PERCENT_SCALE);
    if !used_percent.is_finite() {
        return None;
    }
    Some(CommitSnapshot {
        used_bytes,
        limit_bytes,
        used_percent,
    })
}

/// Parses Linux `/proc/meminfo` commit fields (`CommitLimit` and `Committed_AS`, in `kB`).
pub fn parse_meminfo_commit(text: &str) -> Option<CommitSnapshot> {
    const BYTES_PER_KIB: u64 = 1024;
    let field = |name: &str| -> Option<u64> {
        let rest = text
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
        let mut parts = rest.split_whitespace();
        let value: u64 = parts.next()?.parse().ok()?;
        match parts.next() {
            Some("kB") => value.checked_mul(BYTES_PER_KIB),
            _ => None,
        }
    };
    commit_snapshot_from_bytes(field("CommitLimit")?, field("Committed_AS")?)
}

/// Reads host commit memory now. `None` when unsupported or unavailable.
pub fn sample_commit_memory() -> Option<CommitSnapshot> {
    platform::sample_commit()
}

/// The scheduler and RAG retain their independent, on-demand RAM ceiling check.
pub(crate) fn ram_percent() -> Option<f64> {
    sample_memory().map(|sample| sample.used_percent)
}

/// Cumulative CPU time counters (`idle` and `total` ticks in platform-consistent units).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuTimes {
    pub idle: u64,
    pub total: u64,
}

/// Computes host CPU usage percent from two cumulative [`CpuTimes`] samples.
///
/// Returns `None` when the elapsed total time is zero, wraps backwards, or `idle` delta
/// exceeds `total` delta; never fabricates `0` on invalid/unmeasurable deltas.
pub fn cpu_used_percent_from_deltas(prev: CpuTimes, cur: CpuTimes) -> Option<f64> {
    let total_delta = cur.total.checked_sub(prev.total)?;
    if total_delta == 0 {
        return None;
    }
    let idle_delta = cur.idle.checked_sub(prev.idle)?;
    if idle_delta > total_delta {
        return None;
    }
    let busy = total_delta - idle_delta;
    let pct = ((busy as f64 / total_delta as f64) * PERCENT_SCALE * 10.0).round() / 10.0;
    let clamped = pct.clamp(0.0, PERCENT_SCALE);
    Some(if clamped == 0.0 { 0.0 } else { clamped })
}

/// Parses the aggregate `cpu ` line from `/proc/stat`.
pub fn parse_proc_stat_cpu(text: &str) -> Option<CpuTimes> {
    let line = text.lines().find(|line| line.starts_with("cpu "))?;
    let mut fields = line.split_whitespace().skip(1);
    let user: u64 = fields.next()?.parse().ok()?;
    let nice: u64 = fields.next()?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    let idle: u64 = fields.next()?.parse().ok()?;
    let iowait: u64 = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut total = user
        .checked_add(nice)?
        .checked_add(system)?
        .checked_add(idle)?
        .checked_add(iowait)?;
    for extra in fields.take(5) {
        let val: u64 = extra.parse().ok()?;
        total = total.checked_add(val)?;
    }
    let total_idle = idle.checked_add(iowait)?;
    Some(CpuTimes {
        idle: total_idle,
        total,
    })
}

/// Maximum age of a valid CPU counter delta before `sample_cpu_pct` expires to `None`.
pub const CPU_SAMPLE_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(15);

#[derive(Default)]
struct CpuSampleState {
    prev: Option<CpuTimes>,
    last_pct: Option<(f64, std::time::Instant)>,
}

static CPU_SAMPLE_STATE: std::sync::Mutex<CpuSampleState> =
    std::sync::Mutex::new(CpuSampleState {
        prev: None,
        last_pct: None,
    });

fn sample_cpu_reading_at(
    state: &mut CpuSampleState,
    cur: CpuTimes,
    now: std::time::Instant,
) -> Option<(f64, std::time::Instant)> {
    let Some(prev) = state.prev else {
        state.prev = Some(cur);
        return None;
    };
    let regressed = cur.total < prev.total
        || cur.idle < prev.idle
        || (cur.idle - prev.idle) > (cur.total - prev.total);
    if regressed {
        state.prev = Some(cur);
        state.last_pct = None;
        return None;
    }
    if cur.total > prev.total {
        return match cpu_used_percent_from_deltas(prev, cur) {
            Some(pct) => {
                state.prev = Some(cur);
                state.last_pct = Some((pct, now));
                Some((pct, now))
            }
            None => {
                state.prev = Some(cur);
                state.last_pct = None;
                None
            }
        };
    }
    if let Some((pct, sampled_at)) = state.last_pct
        && now.saturating_duration_since(sampled_at) < CPU_SAMPLE_MAX_AGE
    {
        return Some((pct, sampled_at));
    }
    state.last_pct = None;
    None
}

/// Non-blocking host CPU usage percentage and the timestamp of its last valid counter delta.
///
/// Expires readings once `CPU_SAMPLE_MAX_AGE` elapses without a new valid counter delta, and
/// invalidates cached readings immediately on counter regression/reset.
pub(crate) fn sample_cpu_reading() -> Option<(f64, std::time::Instant)> {
    let cur = platform::sample_cpu_times()?;
    let mut guard = CPU_SAMPLE_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sample_cpu_reading_at(&mut guard, cur, std::time::Instant::now())
}

/// Non-blocking host CPU usage percentage sample.
///
/// The first call records a baseline and returns `None`; subsequent calls return the
/// percentage since the previous sample (or the most recent non-zero-delta sample while it
/// remains within `CPU_SAMPLE_MAX_AGE`). Never blocks or fabricates `0` when unavailable.
pub fn sample_cpu_pct() -> Option<f64> {
    sample_cpu_reading().map(|(pct, _)| pct)
}

/// This computer's name, or `local` when the OS does not report one.
pub fn name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| sysinfo::System::host_name().unwrap_or_else(|| "local".into()))
}

/// Reads host uptime in whole seconds, or `None` when unavailable.
pub fn sample_uptime_s() -> Option<u64> {
    platform::sample_uptime_s()
}

/// One reading of filesystem capacity for a mounted volume.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiskSnapshot {
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
    pub used_pct: f64,
}

/// Builds a [`DiskSnapshot`] from raw total and free byte counts.
///
/// Zero total or `free_bytes > total_bytes` fails closed with `None` (never fabricates `0`).
pub fn disk_snapshot_from_bytes(total_bytes: u64, free_bytes: u64) -> Option<DiskSnapshot> {
    if total_bytes == 0 || free_bytes > total_bytes {
        return None;
    }
    let used_bytes = total_bytes - free_bytes;
    let raw_pct = used_bytes as f64 / total_bytes as f64 * PERCENT_SCALE;
    if !raw_pct.is_finite() {
        return None;
    }
    let used_pct = ((raw_pct * 10.0).round() / 10.0).clamp(0.0, PERCENT_SCALE);
    let used_pct = if used_pct == 0.0 { 0.0 } else { used_pct };
    Some(DiskSnapshot {
        total_bytes,
        free_bytes,
        used_bytes,
        used_pct,
    })
}

/// Reads total/free/used disk capacity on the volume holding `dir`, or `None` when unavailable.
#[cfg(windows)]
#[allow(unsafe_code, reason = "reads free space through GetDiskFreeSpaceExW")]
pub fn sample_disk(dir: &std::path::Path) -> Option<DiskSnapshot> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    if dir.as_os_str().is_empty() {
        return None;
    }
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free_bytes_avail = 0u64;
    let mut total_bytes = 0u64;
    let mut total_free_bytes = 0u64;
    // SAFETY: `wide` is NUL-terminated and outlives the call; all three out-pointers are valid.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_bytes_avail,
            &mut total_bytes,
            &mut total_free_bytes,
        )
    };
    if ok == 0 {
        return None;
    }
    disk_snapshot_from_bytes(total_bytes, free_bytes_avail)
}

/// Reads total/free/used disk capacity on the volume holding `dir`, or `None` when unavailable.
#[cfg(unix)]
#[allow(unsafe_code, reason = "reads free space through statvfs")]
pub fn sample_disk(dir: &std::path::Path) -> Option<DiskSnapshot> {
    use std::os::unix::ffi::OsStrExt;

    if dir.as_os_str().is_empty() {
        return None;
    }
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is NUL-terminated; `stat` is read only after `statvfs` returns 0.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `statvfs` succeeded, so `stat` is initialized.
    let stat = unsafe { stat.assume_init() };
    #[allow(
        clippy::unnecessary_cast,
        clippy::useless_conversion,
        reason = "statvfs field widths differ across Unix targets"
    )]
    let frsize = stat.f_frsize as u64;
    #[allow(
        clippy::unnecessary_cast,
        clippy::useless_conversion,
        reason = "statvfs field widths differ across Unix targets"
    )]
    let total_bytes = (stat.f_blocks as u64).checked_mul(frsize)?;
    #[allow(
        clippy::unnecessary_cast,
        clippy::useless_conversion,
        reason = "statvfs field widths differ across Unix targets"
    )]
    let free_bytes = (stat.f_bavail as u64).checked_mul(frsize)?;
    disk_snapshot_from_bytes(total_bytes, free_bytes)
}

/// Unsupported platforms fail closed with `None`.
#[cfg(not(any(windows, unix)))]
pub fn sample_disk(_dir: &std::path::Path) -> Option<DiskSnapshot> {
    None
}

#[cfg(windows)]
mod platform {
    use super::{
        CommitSnapshot, CpuTimes, MemorySnapshot, commit_snapshot_from_bytes, snapshot_from_bytes,
    };
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::{
        GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
    };
    use windows_sys::Win32::System::Threading::GetSystemTimes;

    fn filetime_to_u64(ft: FILETIME) -> u64 {
        (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
    }

    #[allow(unsafe_code, reason = "reads memory totals through Win32")]
    pub(super) fn sample() -> Option<MemorySnapshot> {
        // SAFETY: MEMORYSTATUSEX is plain data; all-zero is a valid value before the call.
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = u32::try_from(std::mem::size_of::<MEMORYSTATUSEX>()).ok()?;
        // SAFETY: `status` is a live, correctly sized buffer with dwLength set as required.
        if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
            return None;
        }
        snapshot_from_bytes(status.ullTotalPhys, status.ullAvailPhys)
    }

    #[allow(unsafe_code, reason = "reads commit totals through Win32")]
    pub(super) fn sample_commit() -> Option<CommitSnapshot> {
        // SAFETY: MEMORYSTATUSEX is plain data; all-zero is a valid value before the call.
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = u32::try_from(std::mem::size_of::<MEMORYSTATUSEX>()).ok()?;
        // SAFETY: `status` is a live, correctly sized buffer with dwLength set as required.
        if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
            return None;
        }
        let used = status.ullTotalPageFile.saturating_sub(status.ullAvailPageFile);
        commit_snapshot_from_bytes(status.ullTotalPageFile, used)
    }

    #[allow(unsafe_code, reason = "reads CPU times through GetSystemTimes")]
    pub(super) fn sample_cpu_times() -> Option<CpuTimes> {
        // SAFETY: FILETIME is plain data; all-zero is valid before GetSystemTimes writes it.
        let mut idle: FILETIME = unsafe { std::mem::zeroed() };
        // SAFETY: as above, all-zero is a valid FILETIME.
        let mut kernel: FILETIME = unsafe { std::mem::zeroed() };
        // SAFETY: as above, all-zero is a valid FILETIME.
        let mut user: FILETIME = unsafe { std::mem::zeroed() };
        // SAFETY: all three pointers refer to live stack FILETIME structs.
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return None;
        }
        let idle_ticks = filetime_to_u64(idle);
        // On Windows, GetSystemTimes kernel time includes idle time.
        let total_ticks = filetime_to_u64(kernel).checked_add(filetime_to_u64(user))?;
        Some(CpuTimes {
            idle: idle_ticks,
            total: total_ticks,
        })
    }

    #[allow(unsafe_code, reason = "reads uptime through GetTickCount64")]
    pub(super) fn sample_uptime_s() -> Option<u64> {
        // SAFETY: GetTickCount64 takes no arguments and returns monotonic ms since boot.
        Some(unsafe { GetTickCount64() } / 1000)
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{
        CommitSnapshot, CpuTimes, MemorySnapshot, parse_meminfo, parse_meminfo_commit,
        parse_proc_stat_cpu,
    };

    pub(super) fn sample() -> Option<MemorySnapshot> {
        parse_meminfo(&std::fs::read_to_string("/proc/meminfo").ok()?)
    }

    pub(super) fn sample_commit() -> Option<CommitSnapshot> {
        parse_meminfo_commit(&std::fs::read_to_string("/proc/meminfo").ok()?)
    }

    pub(super) fn sample_cpu_times() -> Option<CpuTimes> {
        parse_proc_stat_cpu(&std::fs::read_to_string("/proc/stat").ok()?)
    }

    pub(super) fn sample_uptime_s() -> Option<u64> {
        let text = std::fs::read_to_string("/proc/uptime").ok()?;
        let secs: f64 = text.split_whitespace().next()?.parse().ok()?;
        (secs.is_finite() && secs >= 0.0).then_some(secs.trunc() as u64)
    }
}

#[cfg(target_os = "macos")]
#[path = "host_macos.rs"]
mod platform;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod platform {
    use super::{CommitSnapshot, CpuTimes, MemorySnapshot};

    pub(super) fn sample() -> Option<MemorySnapshot> {
        None
    }

    pub(super) fn sample_commit() -> Option<CommitSnapshot> {
        None
    }

    pub(super) fn sample_cpu_times() -> Option<CpuTimes> {
        None
    }

    pub(super) fn sample_uptime_s() -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_threshold_boundaries() {
        assert_eq!(classify_used_percent(0.0), Some(MemoryPressure::Normal));
        assert_eq!(classify_used_percent(79.9), Some(MemoryPressure::Normal));
        assert_eq!(classify_used_percent(80.0), Some(MemoryPressure::Warning));
        assert_eq!(classify_used_percent(89.9), Some(MemoryPressure::Warning));
        assert_eq!(classify_used_percent(90.0), Some(MemoryPressure::Critical));
        assert_eq!(classify_used_percent(100.0), Some(MemoryPressure::Critical));
    }

    #[test]
    fn out_of_range_percent_is_unknown() {
        for bad in [-0.1, 100.1, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(classify_used_percent(bad), None, "{bad}");
        }
    }

    #[test]
    fn zero_total_or_impossible_available_fails_closed() {
        assert_eq!(snapshot_from_bytes(0, 0), None);
        assert_eq!(snapshot_from_bytes(0, 5), None);
        assert_eq!(snapshot_from_bytes(10, 11), None);
    }

    #[test]
    fn snapshot_computes_used_percent_and_pressure() {
        let snap = snapshot_from_bytes(1000, 200).unwrap();
        assert_eq!(snap.used_percent, 80.0);
        assert_eq!(snap.pressure, MemoryPressure::Warning);
        let snap = snapshot_from_bytes(1000, 1000).unwrap();
        assert_eq!(snap.used_percent, 0.0);
        assert_eq!(snap.pressure, MemoryPressure::Normal);
        let snap = snapshot_from_bytes(1000, 0).unwrap();
        assert_eq!(snap.used_percent, 100.0);
        assert_eq!(snap.pressure, MemoryPressure::Critical);
    }

    #[test]
    fn parses_valid_meminfo() {
        let text = "MemTotal:       16000000 kB\nMemFree:         1000000 kB\n\
                    MemAvailable:    1200000 kB\nBuffers:          100 kB\n";
        let snap = parse_meminfo(text).unwrap();
        assert_eq!(snap.total_bytes, 16_000_000 * 1024);
        assert_eq!(snap.available_bytes, 1_200_000 * 1024);
        assert_eq!(snap.pressure, MemoryPressure::Critical);
    }

    #[test]
    fn meminfo_without_mem_available_is_unknown() {
        assert_eq!(
            parse_meminfo("MemTotal: 16000000 kB\nMemFree: 1000000 kB\n"),
            None
        );
    }

    #[test]
    fn malformed_or_zero_meminfo_is_unknown() {
        for text in [
            "",
            "MemTotal: abc kB\nMemAvailable: 10 kB\n",
            "MemTotal: 100\nMemAvailable: 10\n",
            "MemTotal: 100 MB\nMemAvailable: 10 MB\n",
            "MemTotal: 0 kB\nMemAvailable: 0 kB\n",
            "MemTotal: 100 kB\nMemAvailable: 200 kB\n",
            "MemTotal: 18446744073709551615 kB\nMemAvailable: 1 kB\n",
            "MemTotalX: 100 kB\nMemAvailable: 10 kB\n",
        ] {
            assert_eq!(parse_meminfo(text), None, "{text:?}");
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn live_sample_reports_plausible_memory() {
        let snap = sample_memory().expect("host memory must be readable on this platform");
        assert!(snap.total_bytes > 0);
        assert!(snap.available_bytes <= snap.total_bytes);
        assert!((0.0..=100.0).contains(&snap.used_percent));
        assert_eq!(
            classify_used_percent(snap.used_percent),
            Some(snap.pressure)
        );
        let commit = sample_commit_memory().expect("commit memory must be readable on this platform");
        assert!(commit.limit_bytes > 0);
        assert!((0.0..=100.0).contains(&commit.used_percent));
    }

    #[test]
    fn commit_memory_parsers_validate_and_clamp() {
        assert_eq!(commit_snapshot_from_bytes(0, 100), None);
        let c = commit_snapshot_from_bytes(1000, 400).unwrap();
        assert_eq!(c.used_bytes, 400);
        assert_eq!(c.limit_bytes, 1000);
        assert_eq!(c.used_percent, 40.0);

        let over = commit_snapshot_from_bytes(1000, 1500).unwrap();
        assert_eq!(over.used_percent, 100.0);

        let meminfo = "CommitLimit:    2000000 kB\nCommitted_AS:   1000000 kB\n";
        let parsed = parse_meminfo_commit(meminfo).unwrap();
        assert_eq!(parsed.limit_bytes, 2_000_000 * 1024);
        assert_eq!(parsed.used_bytes, 1_000_000 * 1024);
        assert_eq!(parsed.used_percent, 50.0);

        assert_eq!(parse_meminfo_commit("CommitLimit: 0 kB\nCommitted_AS: 10 kB\n"), None);
        assert_eq!(parse_meminfo_commit("CommitLimit: 100 kB\n"), None);
    }

    #[test]
    fn cpu_delta_computes_percent_and_rejects_zero_or_invalid_deltas() {
        assert_eq!(
            cpu_used_percent_from_deltas(
                CpuTimes { idle: 100, total: 200 },
                CpuTimes { idle: 150, total: 400 },
            ),
            Some(75.0)
        );
        assert_eq!(
            cpu_used_percent_from_deltas(
                CpuTimes { idle: 100, total: 200 },
                CpuTimes { idle: 200, total: 300 },
            ),
            Some(0.0)
        );
        assert_eq!(
            cpu_used_percent_from_deltas(
                CpuTimes { idle: 100, total: 200 },
                CpuTimes { idle: 100, total: 300 },
            ),
            Some(100.0)
        );
        // Zero delta, backwards wrap, or idle > total must never fabricate 0.
        assert_eq!(
            cpu_used_percent_from_deltas(
                CpuTimes { idle: 100, total: 200 },
                CpuTimes { idle: 100, total: 200 },
            ),
            None
        );
        assert_eq!(
            cpu_used_percent_from_deltas(
                CpuTimes { idle: 100, total: 300 },
                CpuTimes { idle: 100, total: 200 },
            ),
            None
        );
        assert_eq!(
            cpu_used_percent_from_deltas(
                CpuTimes { idle: 100, total: 200 },
                CpuTimes { idle: 300, total: 300 },
            ),
            None
        );
    }

    #[test]
    fn proc_stat_cpu_parser_handles_valid_and_malformed_lines() {
        let stat = "cpu  100 20 30 800 50 0 0 0 0 0\ncpu0 50 10 15 400 25 0 0 0 0 0\n";
        let parsed = parse_proc_stat_cpu(stat).unwrap();
        assert_eq!(parsed.idle, 850);
        assert_eq!(parsed.total, 1000);
        assert_eq!(parse_proc_stat_cpu("intr 1 2 3\n"), None);
        assert_eq!(parse_proc_stat_cpu("cpu  bad 1 2 3\n"), None);
    }

    #[test]
    fn sample_cpu_expires_from_last_delta_and_invalidates_resets() {
        let mut state = CpuSampleState::default();
        let t0 = std::time::Instant::now();
        // Baseline returns None.
        assert_eq!(sample_cpu_reading_at(&mut state, CpuTimes { idle: 100, total: 200 }, t0), None);
        // Valid delta at t=0 establishes reading timestamp t0.
        let r0 = sample_cpu_reading_at(&mut state, CpuTimes { idle: 150, total: 400 }, t0).unwrap();
        assert_eq!((r0.0, r0.1), (75.0, t0));
        // Frozen counters at 5 s and 10 s keep original timestamp t0.
        for secs in [5, 10] {
            let at = t0 + std::time::Duration::from_secs(secs);
            let r = sample_cpu_reading_at(&mut state, CpuTimes { idle: 150, total: 400 }, at).unwrap();
            assert_eq!((r.0, r.1), (75.0, t0));
        }
        // At 15 s without a new delta, CPU expires to None.
        assert_eq!(
            sample_cpu_reading_at(&mut state, CpuTimes { idle: 150, total: 400 }, t0 + CPU_SAMPLE_MAX_AGE),
            None
        );
        // Fresh reading followed by counter regression invalidates immediately, then recovers.
        let t2 = t0 + std::time::Duration::from_secs(20);
        assert_eq!(
            sample_cpu_reading_at(&mut state, CpuTimes { idle: 200, total: 500 }, t2).map(|(p, _)| p),
            Some(50.0)
        );
        let t3 = t2 + std::time::Duration::from_secs(1);
        assert_eq!(sample_cpu_reading_at(&mut state, CpuTimes { idle: 10, total: 50 }, t3), None);
        let t4 = t3 + std::time::Duration::from_secs(1);
        assert_eq!(
            sample_cpu_reading_at(&mut state, CpuTimes { idle: 35, total: 100 }, t4),
            Some((50.0, t4))
        );
        // Idle regression while total increases must invalidate cached CPU and rebaseline.
        let t5 = t4 + std::time::Duration::from_secs(1);
        assert_eq!(sample_cpu_reading_at(&mut state, CpuTimes { idle: 20, total: 150 }, t5), None);
        let t6 = t5 + std::time::Duration::from_secs(1);
        assert_eq!(sample_cpu_reading_at(&mut state, CpuTimes { idle: 20, total: 150 }, t6), None);
        let t7 = t6 + std::time::Duration::from_secs(1);
        assert_eq!(
            sample_cpu_reading_at(&mut state, CpuTimes { idle: 45, total: 200 }, t7),
            Some((50.0, t7))
        );
        // idle_delta > total_delta must also invalidate cached CPU and rebaseline.
        let t8 = t7 + std::time::Duration::from_secs(1);
        assert_eq!(sample_cpu_reading_at(&mut state, CpuTimes { idle: 100, total: 210 }, t8), None);
        let t9 = t8 + std::time::Duration::from_secs(1);
        assert_eq!(sample_cpu_reading_at(&mut state, CpuTimes { idle: 100, total: 210 }, t9), None);
    }

    #[test]
    fn disk_snapshot_validates_bounds_and_live_sample_reads_primary_volume() {
        assert_eq!(disk_snapshot_from_bytes(0, 0), None);
        assert_eq!(disk_snapshot_from_bytes(0, 10), None);
        assert_eq!(disk_snapshot_from_bytes(100, 101), None);

        let snap = disk_snapshot_from_bytes(1000, 250).unwrap();
        assert_eq!(snap.total_bytes, 1000);
        assert_eq!(snap.free_bytes, 250);
        assert_eq!(snap.used_bytes, 750);
        assert_eq!(snap.used_pct, 75.0);

        let empty_path_snap = sample_disk(std::path::Path::new(""));
        assert_eq!(empty_path_snap, None);

        #[cfg(any(windows, unix))]
        {
            let root = if cfg!(windows) {
                std::path::Path::new("C:\\")
            } else {
                std::path::Path::new("/")
            };
            let live = sample_disk(root).expect("primary volume disk stats must be readable");
            assert!(live.total_bytes > 0);
            assert!(live.free_bytes <= live.total_bytes);
            assert_eq!(live.used_bytes + live.free_bytes, live.total_bytes);
            assert!((0.0..=100.0).contains(&live.used_pct));
        }
    }
}
