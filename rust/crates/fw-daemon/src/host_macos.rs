use super::{CommitSnapshot, CpuTimes, MemorySnapshot, snapshot_from_bytes};
use std::sync::OnceLock;

#[allow(unsafe_code, reason = "reads the mach host port")]
fn host() -> libc::mach_port_t {
    // Each mach_host_self call acquires a send right. Share one for the process lifetime.
    static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
    // libc deprecated its binding in favor of a separate crate. Keep the
    // existing binding for this single call to the system API.
    #[allow(deprecated, reason = "libc deprecated this binding in favor of a separate crate")]
    // SAFETY: mach_host_self takes no arguments.
    *HOST.get_or_init(|| unsafe { libc::mach_host_self() })
}

#[allow(unsafe_code, reason = "reads memory counters through mach and sysctl")]
pub(super) fn sample() -> Option<MemorySnapshot> {
    let mut total = 0u64;
    let mut len = size_of_val(&total);
    let mut count = libc::HOST_VM_INFO64_COUNT;
    const REQUIRED_VM_INFO64_COUNT: u32 = ((std::mem::offset_of!(
        libc::vm_statistics64,
        compressor_page_count
    ) + size_of::<u32>())
        / size_of::<libc::integer_t>()) as u32;
    // SAFETY: the output buffers match hw.memsize and HOST_VM_INFO64. Check
    // both return codes and lengths before using the counters.
    let (page_size, vm) = unsafe {
        let mut vm: libc::vm_statistics64 = std::mem::zeroed();
        if libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&raw mut total).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
            || len != size_of::<u64>()
            || libc::host_statistics64(
                host(),
                libc::HOST_VM_INFO64,
                (&raw mut vm).cast(),
                &mut count,
            ) != libc::KERN_SUCCESS
            || count < REQUIRED_VM_INFO64_COUNT
        {
            return None;
        }
        (u64::try_from(libc::sysconf(libc::_SC_PAGESIZE)).ok()?, vm)
    };
    // Match Activity Monitor's app, wired and compressed memory accounting.
    let used_pages = u64::from(vm.internal_page_count.saturating_sub(vm.purgeable_count))
        + u64::from(vm.wire_count)
        + u64::from(vm.compressor_page_count);
    let used = used_pages.checked_mul(page_size)?;
    if used == 0 {
        return None;
    }
    snapshot_from_bytes(total, total.saturating_sub(used))
}

pub(super) fn sample_commit() -> Option<CommitSnapshot> {
    // Dynamic swap has no fixed Linux/Windows-style commit limit.
    None
}

#[allow(unsafe_code, reason = "reads CPU ticks through mach")]
pub(super) fn sample_cpu_times() -> Option<CpuTimes> {
    let mut ticks = [0u32; libc::CPU_STATE_MAX as usize];
    let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
    // SAFETY: HOST_CPU_LOAD_INFO returns CPU_STATE_MAX natural_t counters.
    let result = unsafe {
        libc::host_statistics(
            host(),
            libc::HOST_CPU_LOAD_INFO,
            ticks.as_mut_ptr().cast(),
            &mut count,
        )
    };
    if result != libc::KERN_SUCCESS || count as usize != ticks.len() {
        return None;
    }
    Some(CpuTimes {
        idle: u64::from(ticks[libc::CPU_STATE_IDLE as usize]),
        total: ticks.into_iter().map(u64::from).sum(),
    })
}

#[allow(unsafe_code, reason = "reads the monotonic clock through clock_gettime")]
pub(super) fn sample_uptime_s() -> Option<u64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the writable timespec is valid for the duration of the call.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
        return None;
    }
    u64::try_from(ts.tv_sec).ok()
}

#[test]
fn macos_live_host_counters_are_consistent() {
    let memory = sample().unwrap();
    assert!(memory.total_bytes > 0 && memory.available_bytes <= memory.total_bytes);
    assert!(sample_commit().is_none());
    let cpu = sample_cpu_times().unwrap();
    assert!(cpu.total > 0 && cpu.idle <= cpu.total);
    assert!(sample_uptime_s().is_some());
}
