//! Local process trees, independent of prompt and delegate occupancy.
//! Keep arguments transient and inspect only build/test launchers.
use std::collections::{HashMap, HashSet};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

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
        | "pytest" | "torchrun" => true,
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
                    Some("-c") | None => return false,
                    Some("-m" | "--") => break args.next(),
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
        count += 1;
        while let Some(id) = parent {
            if !seen.insert(id) {
                break;
            }
            let Some(&(next, ancestor_busy)) = rows.get(&id) else {
                break;
            };
            if ancestor_busy {
                count -= 1;
                break;
            }
            parent = next;
        }
    }
    Some(count)
}

pub(super) fn sample() -> Option<usize> {
    let mut system = System::new();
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
    if !launchers.is_empty() {
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&launchers),
            false,
            kind.with_cmd(UpdateKind::Always),
        );
        for pid in launchers {
            let p = system.process(pid)?;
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
