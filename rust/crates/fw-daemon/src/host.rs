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

/// Host CPU utilization reading paired with its monotonic and wall-clock timestamps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CpuReading {
    pub pct: f64,
    pub sampled_at: std::time::Instant,
    pub observed_at_ms: u64,
}

/// Outcome of a non-blocking host CPU counter probe tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CpuProbeOutcome {
    /// Fresh delta or cached delta within `CPU_SAMPLE_MAX_AGE`, retaining original timestamps.
    Sample(CpuReading),
    /// First tick recorded baseline cumulative counters; no delta is measurable yet.
    Baseline,
    /// Cumulative counters have not advanced within `CPU_SAMPLE_MAX_AGE` (no OS failure).
    Stalled,
    /// OS counter read failed, regressed backwards, or reported `idle_delta > total_delta`.
    Error,
}

#[derive(Default)]
struct CpuSampleState {
    prev: Option<CpuTimes>,
    last_pct: Option<CpuReading>,
}

static CPU_SAMPLE_STATE: std::sync::Mutex<CpuSampleState> =
    std::sync::Mutex::new(CpuSampleState {
        prev: None,
        last_pct: None,
    });

fn probe_cpu_reading_at(
    state: &mut CpuSampleState,
    cur: Option<CpuTimes>,
    now: std::time::Instant,
    now_ms: u64,
) -> CpuProbeOutcome {
    let Some(cur) = cur else {
        state.last_pct = None;
        return CpuProbeOutcome::Error;
    };
    let Some(prev) = state.prev else {
        state.prev = Some(cur);
        return CpuProbeOutcome::Baseline;
    };
    let regressed = cur.total < prev.total
        || cur.idle < prev.idle
        || (cur.idle - prev.idle) > (cur.total - prev.total);
    if regressed {
        state.prev = Some(cur);
        state.last_pct = None;
        return CpuProbeOutcome::Error;
    }
    if cur.total > prev.total {
        return match cpu_used_percent_from_deltas(prev, cur) {
            Some(pct) => {
                let reading = CpuReading {
                    pct,
                    sampled_at: now,
                    observed_at_ms: now_ms,
                };
                state.prev = Some(cur);
                state.last_pct = Some(reading);
                CpuProbeOutcome::Sample(reading)
            }
            None => {
                state.prev = Some(cur);
                state.last_pct = None;
                CpuProbeOutcome::Error
            }
        };
    }
    if let Some(reading) = state.last_pct
        && now.saturating_duration_since(reading.sampled_at) < CPU_SAMPLE_MAX_AGE
    {
        return CpuProbeOutcome::Sample(reading);
    }
    state.last_pct = None;
    CpuProbeOutcome::Stalled
}

#[cfg(test)]
fn sample_cpu_reading_at(
    state: &mut CpuSampleState,
    cur: CpuTimes,
    now: std::time::Instant,
) -> Option<(f64, std::time::Instant)> {
    match probe_cpu_reading_at(state, Some(cur), now, 0) {
        CpuProbeOutcome::Sample(r) => Some((r.pct, r.sampled_at)),
        _ => None,
    }
}

/// Non-blocking host CPU probe outcome with original delta `observed_at_ms`.
pub(crate) fn probe_cpu_reading(now: std::time::Instant, now_ms: u64) -> CpuProbeOutcome {
    let cur = platform::sample_cpu_times();
    let mut guard = CPU_SAMPLE_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    probe_cpu_reading_at(&mut guard, cur, now, now_ms)
}

/// Non-blocking host CPU usage percentage and the timestamp of its last valid counter delta.
///
/// Expires readings once `CPU_SAMPLE_MAX_AGE` elapses without a new valid counter delta, and
/// invalidates cached readings immediately on counter regression/reset.
pub(crate) fn sample_cpu_reading() -> Option<(f64, std::time::Instant)> {
    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    match probe_cpu_reading(std::time::Instant::now(), now_ms) {
        CpuProbeOutcome::Sample(r) => Some((r.pct, r.sampled_at)),
        _ => None,
    }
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
mod tests;
