//! Local process trees, independent of prompt and delegate occupancy.
//! Keep arguments transient and inspect only build/test launchers.
use std::collections::{HashMap, HashSet};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// The route, session service and failover state that one refill attempt launches with.
pub(crate) struct RefillContext<'a> {
    pub(crate) svc: &'a crate::runner::SessionService,
    pub(crate) provider: &'a str,
    pub(crate) model: &'a str,
    pub(crate) effort: Option<crate::dispatch_eval::EffortLevel>,
    /// The `updated_at` stamp the item must still have.
    pub(crate) revision: &'a str,
    pub(crate) failover: Option<&'a crate::workload_balancer::WorkloadBalancer>,
    pub(crate) peer: Option<&'a dyn super::peer::PeerLaunch>,
}

fn launcher(name: &str) -> bool {
    matches!(name, "cargo" | "cargo-clippy" | "node" | "java" | "dotnet")
        || name
            .strip_prefix("python")
            .is_some_and(|v| v.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
}

pub(super) fn heavy(name: &str, args: &[String]) -> bool {
    let has = |choices: &[&str]| args.iter().any(|arg| choices.contains(&arg.as_str()));
    match name {
        "rustc" | "cl" | "msbuild" | "ninja" | "cmake" | "nvcc" | "ffmpeg" | "llama-bench"
        | "pytest" | "torchrun" | "blender" => true,
        "cargo" | "cargo-clippy" => {
            has(&["build", "check", "test", "clippy", "bench", "run", "rustc"])
        }
        "dotnet" => has(&["build", "test", "publish"]),
        "java" => args
            .iter()
            .any(|a| a.ends_with("GradleWrapperMain") || a.ends_with("GradleMain")),
        "node" => {
            args.iter().any(|a| {
                a.split(['/', '\\']).any(|part| {
                    matches!(
                        part,
                        "vitest" | "jest" | "webpack" | "tsc" | "vite" | "vite.js" | "jest.js"
                    )
                })
            }) || (args.iter().any(|a| a.ends_with("npm-cli.js")) && has(&["build", "test"]))
        }
        n if n.starts_with("python") => {
            let mut args = args.iter().map(String::as_str);
            let target = loop {
                match args.next() {
                    None => return false,
                    Some("-m" | "--") => break args.next(),
                    Some(flag) if flag.starts_with("-m") => break flag.strip_prefix("-m"),
                    Some(flag) if flag.starts_with("-c") => return false,
                    Some("-W" | "-X" | "--check-hash-based-pycs") => {
                        args.next();
                    }
                    Some(flag) if flag.starts_with('-') && flag != "-" => continue,
                    script => break script,
                }
            };
            matches!(
                target.and_then(|a| a.rsplit(['/', '\\']).next()),
                Some("verify.py" | "pytest" | "unittest" | "train.py" | "torchrun")
            )
        }
        _ => false,
    }
}

pub(super) fn roots(rows: &HashMap<u32, (Option<u32>, bool)>) -> Option<usize> {
    let mut count = 0;
    for (&pid, &(mut parent, busy)) in rows {
        if !busy {
            continue;
        }
        let mut seen = HashSet::from([pid]);
        let mut lowest_busy = pid;
        let mut has_busy_parent = false;
        while let Some(id) = parent {
            if id == pid {
                // Only cycle members return to themselves. Keep the lowest busy PID.
                has_busy_parent = lowest_busy != pid;
                break;
            }
            if !seen.insert(id) {
                break;
            }
            let Some(&(next, ancestor_busy)) = rows.get(&id) else {
                break;
            };
            if ancestor_busy {
                has_busy_parent = true;
                lowest_busy = lowest_busy.min(id);
            }
            parent = next;
        }
        count += usize::from(!has_busy_parent);
    }
    Some(count)
}

#[test]
fn slot_refill_blender_is_heavy_even_without_arguments() {
    assert!(heavy("blender", &[]));
    assert!(!heavy("blender-launcher", &[]));
}

type Jobs = HashMap<u32, (Option<u32>, bool)>;

#[cfg(not(windows))]
fn snapshot(system: &mut System) -> Option<(Jobs, Vec<sysinfo::Pid>)> {
    let kind = ProcessRefreshKind::nothing().without_tasks();
    if system.refresh_processes_specifics(ProcessesToUpdate::All, true, kind) == 0 {
        return None;
    }
    let mut rows = HashMap::new();
    let mut launchers = vec![];
    for (&pid, p) in system.processes() {
        let name = p.name().to_string_lossy().to_ascii_lowercase();
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        if launcher(name) {
            launchers.push(pid);
        }
        rows.insert(
            pid.as_u32(),
            (p.parent().map(|id| id.as_u32()), heavy(name, &[])),
        );
    }
    Some((rows, launchers))
}

// sysinfo opens an individual process handle and asks for creation time for
// every Windows PID, even with ProcessRefreshKind::nothing(). Read names and
// parent IDs directly from the same Toolhelp snapshot, then ask sysinfo for
// command lines only for the launcher PIDs. Keep no handles between ticks.
#[cfg(windows)]
#[allow(unsafe_code, reason = "walks the process snapshot through Win32")]
fn snapshot(_: &mut System) -> Option<(Jobs, Vec<sysinfo::Pid>)> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
    // The pinned windows-sys features omit Diagnostics::ToolHelp.
    #[repr(C)]
    struct ProcessEntry {
        size: u32,
        usage: u32,
        pid: u32,
        heap: usize,
        module: u32,
        threads: u32,
        parent: u32,
        priority: i32,
        flags: u32,
        name: [u16; 260],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
        fn Process32FirstW(handle: HANDLE, entry: *mut ProcessEntry) -> i32;
        fn Process32NextW(handle: HANDLE, entry: *mut ProcessEntry) -> i32;
    }
    const TH32CS_SNAPPROCESS: u32 = 2;
    // SAFETY: no pointer arguments. A successful call transfers one handle.
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if handle == INVALID_HANDLE_VALUE { return None; }
    // SAFETY: the snapshot is uniquely owned and closed by CloseHandle.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(handle) };
    // SAFETY: PROCESSENTRY32W contains only integers and a fixed WCHAR array.
    let mut entry: ProcessEntry = unsafe { std::mem::zeroed() };
    entry.size = std::mem::size_of::<ProcessEntry>() as u32;
    // SAFETY: the live snapshot and sized output record cover the entire call.
    if unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) } == 0 { return None; }
    let mut rows = Jobs::new();
    let mut launchers = Vec::new();
    loop {
        let end = entry.name.iter().position(|&c| c == 0)?;
        let name = String::from_utf16_lossy(&entry.name[..end]).to_ascii_lowercase();
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        if launcher(name) {
            launchers.push(sysinfo::Pid::from_u32(entry.pid));
        }
        rows.insert(entry.pid, ((entry.parent != 0).then_some(entry.parent), heavy(name, &[])));
        // SAFETY: same owned handle and sized output record as Process32FirstW.
        if unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) } == 0 {
            // SAFETY: read the error immediately following the failed call.
            return (unsafe { GetLastError() } == ERROR_NO_MORE_FILES).then_some((rows, launchers));
        }
    }
}

#[cfg(windows)]
#[test]
fn slot_refill_process_snapshot_includes_this_worker_and_its_parent() {
    let (rows, _) = snapshot(&mut System::new()).unwrap();
    assert!(rows[&std::process::id()].0.is_some());
}

pub(crate) fn sample() -> Option<usize> {
    let mut system = System::new();
    let (mut rows, launchers) = snapshot(&mut system)?;
    if !launchers.is_empty() {
        let kind = ProcessRefreshKind::nothing().without_tasks();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&launchers),
            true,
            kind.with_cmd(UpdateKind::Always),
        );
        for pid in launchers {
            let Some(p) = system.process(pid) else {
                rows.remove(&pid.as_u32());
                continue;
            };
            let name = p.name().to_string_lossy().to_ascii_lowercase();
            rows.get_mut(&pid.as_u32())?.1 =
                launcher_busy(name.strip_suffix(".exe").unwrap_or(&name), p.cmd())?;
        }
    }
    roots(&rows)
}

pub(super) fn launcher_busy(name: &str, cmd: &[std::ffi::OsString]) -> Option<bool> {
    // An unreadable command line is distinct from a launcher with no arguments.
    let (_, args) = cmd.split_first()?;
    let args: Vec<_> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    Some(heavy(name, &args))
}
