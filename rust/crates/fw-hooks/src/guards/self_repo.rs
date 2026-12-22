//! Self-repository and Orbis control-file protection helpers for `shell::inspect`.
#![forbid(unsafe_code)]

use super::{command_policy, directories, fetch_exec, shell::PARAM_PREFIX, windows_hardline};

enum Location {
    Ordinary,
    Controls,
    Claude,
    Grants,
}

/// Expects a normalized path.
fn location(path: &str) -> Location {
    if path
        .split('/')
        .any(|p| matches!(p, ".fleet-watch" | ".orbis" | "c-watchdog"))
    {
        Location::Controls
    } else if path.ends_with("/.claude") || path == ".claude" {
        Location::Claude
    } else if path.ends_with("/.collab/ref") || path == ".collab/ref" {
        Location::Grants
    } else {
        Location::Ordinary
    }
}

/// Whether a directory holds protected files.
pub(super) fn is_control_dir(path: &str) -> bool {
    let path = directories::normalize(path).to_ascii_lowercase();
    !matches!(location(path.trim_end_matches('/')), Location::Ordinary)
}

/// Whether a normalized path names a protected file or folder.
fn names_control(path: &str) -> bool {
    let (dir, leaf) = path.rsplit_once('/').unwrap_or(("", path));
    let name = leaf
        .split(':')
        .next()
        .unwrap_or("")
        .trim_end_matches(['.', ' ']);
    let glob = name.contains(['*', '?', '[']);
    matches!(
        name,
        ".fleet-watch" | ".orbis" | "c-watchdog" | ".claude" | "grants_approved.sha256"
    ) || (glob && name.starts_with("grant"))
        || matches!(location(path), Location::Grants)
        || match location(dir) {
            Location::Controls => true,
            Location::Claude => matches!(name, "settings.json" | "settings.local.json") || glob,
            Location::Grants => name == "grants.md" || glob,
            Location::Ordinary => false,
        }
}

/// Whether an argument names a protected file or folder, read in the directory `local`.
pub(super) fn protected(path: &str, local: Option<&str>) -> bool {
    let unwrapped = match windows_hardline::ps_param_value(path) {
        Some((_, val)) => val,
        None => path,
    };
    let path = directories::normalize(unwrapped);
    let path = path.trim_end_matches('/');
    if names_control(path) {
        return true;
    }
    let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
    let relative = !path.starts_with('/') && !dir.contains(':') && !path.starts_with("~/");
    let Some(local) = local.filter(|_| relative) else {
        return false;
    };
    let local = directories::normalize(local);
    matches!(location(local.trim_end_matches('/')), Location::Controls)
        || (!path.is_empty()
            && !path.starts_with(['~', '$', '%'])
            && names_control(
                directories::normalize(&format!("{local}/{path}")).trim_end_matches('/'),
            ))
}

/// Whether a command that can do more than read names a protected file or folder.
pub(super) fn names_controls(exe: &str, args: &[String], local: Option<&str>) -> bool {
    // The grants folder also holds ordinary notes, and later commands are read in it.
    let enters = directories::is_change(exe);
    !matches!(
        exe,
        "cat" | "get-content" | "gc" | "echo" | "printf" | "rg" | "grep" | "ls" | "git"
    ) && args.iter().any(|arg| {
        let folder = directories::resolve(local, arg);
        let grants = matches!(location(folder.trim_end_matches('/')), Location::Grants);
        protected(arg, local) && !(enters && grants)
    })
}

/// Files a download command writes. Arguments are already lowercase.
fn download_outputs<'a>(exe: &str, args: &'a [String]) -> Vec<&'a str> {
    if matches!(exe, "certutil" | "bitsadmin" | "start-bitstransfer") {
        return args.iter().map(String::as_str).collect();
    }
    let mut out = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let Some(flag) = arg.strip_prefix(PARAM_PREFIX) else {
            continue;
        };
        if let Some(long) = flag.strip_prefix('-') {
            let (name, value) = long
                .split_once('=')
                .map_or((long, None), |(n, v)| (n, Some(v)));
            if matches!(
                name,
                "output"
                    | "output-document"
                    | "output-dir"
                    | "output-file"
                    | "directory-prefix"
                    | "out"
                    | "dir"
            ) {
                out.extend(value.or_else(|| it.next().map(String::as_str)));
            }
            continue;
        }
        let (name, value) = flag
            .split_once(':')
            .map_or((flag, None), |(n, v)| (n, Some(v)));
        if name.len() >= 4 && "outfile".starts_with(name) {
            out.extend(value.or_else(|| it.next().map(String::as_str)));
            continue;
        }
        // `-o` may follow bundled switches and carry its value (`-fsslofile`).
        let takes_path: &[char] = if exe == "wget" {
            &['o', 'p', 'a']
        } else {
            &['o']
        };
        let switches = "fsslkgijnvaq0123456#rpbchx";
        if let Some(at) = flag.find(takes_path) {
            if flag[..at].chars().all(|c| switches.contains(c)) {
                match &flag[at + 1..] {
                    "" => out.extend(it.next().map(String::as_str)),
                    attached => out.push(attached),
                }
            }
        }
    }
    out
}

pub(super) fn is_dotnet_file_op(exe: &str) -> bool {
    matches!(
        windows_hardline::normalize_dotnet_exe(exe).as_ref(),
        "[io.file]::writealltext"
            | "[io.file]::writeallbytes"
            | "[io.file]::writealllines"
            | "[io.file]::appendalltext"
            | "[io.file]::delete"
            | "[io.file]::move"
            | "[io.file]::copy"
            | "[io.file]::replace"
            | "[io.directory]::delete"
    )
}

pub(super) fn self_repo_guard(exe: &str, args: &[String], local: Option<&str>) -> bool {
    if exe == "pkill" {
        return args.iter().any(|a| command_policy::process_pattern(a));
    }
    if matches!(exe, "stop-process" | "taskkill" | "killall") {
        return args.iter().any(|a| command_policy::process_name(a));
    }
    writes_to(exe, args, &|path| protected(path, local)) || replaces_grants(exe, args, local)
}

/// Whether a path is the folder around the grants folder, or a pattern in it that can match the
/// grants folder. The folder also holds ordinary notes.
pub(super) fn holds_grants(path: &str, local: Option<&str>) -> bool {
    let path = windows_hardline::ps_param_value(path).map_or(path, |(_, value)| value);
    let path = directories::normalize(&directories::resolve(local, path)).to_ascii_lowercase();
    let (dir, name) = split_name(path.trim_end_matches('/'));
    let matches_ref = || {
        let first = name.find(['*', '?', '[', '{'])?;
        let last = name.rfind(['*', '?', ']', '}'])?;
        Some("ref".starts_with(&name[..first]) && "ref".ends_with(name.get(last + 1..)?))
    };
    name.trim_end_matches(['.', ' ']) == ".collab"
        || (split_name(dir).1 == ".collab" && matches_ref().unwrap_or(false))
}

fn split_name(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// The sources and the destination of a move, a copy, or a rename.
fn transfer(args: &[String]) -> (Vec<&str>, Option<&str>) {
    let mut sources = Vec::new();
    let mut to = None;
    let mut it = args.iter().map(String::as_str);
    while let Some(arg) = it.next() {
        if let Some((key, value)) = windows_hardline::ps_param_value(arg) {
            if key.len() >= 3 && "destination".starts_with(&key) {
                to = Some(value);
            } else {
                sources.push(value);
            }
        } else if matches!(arg, "-t" | "--target-directory")
            || (arg.len() >= 4 && "-destination".starts_with(arg))
        {
            to = it.next();
        } else if let Some(dir) = arg
            .strip_prefix("--target-directory=")
            .or_else(|| arg.strip_prefix("-t"))
        {
            to = Some(dir);
        } else if !arg.starts_with('-') {
            sources.push(arg);
        }
    }
    if to.is_none() && sources.len() > 1 {
        to = sources.pop();
    }
    (sources, to)
}

/// Whether a command deletes, moves, or replaces the grants folder through the folder around it.
fn replaces_grants(exe: &str, args: &[String], local: Option<&str>) -> bool {
    let holds = |arg: &str| windows_hardline::ps_array_items(arg).any(|p| holds_grants(p, local));
    let any = || args.iter().any(|a| holds(a));
    match exe {
        "rm" | "rmdir" | "rd" | "unlink" | "del" | "erase" | "remove-item" | "ri" => any(),
        "find" => args.iter().any(|a| a == "-delete") && any(),
        "rsync" => {
            args.iter().any(|a| a.starts_with("--del")) && args.last().is_some_and(|a| holds(a))
        }
        "mv" | "move" | "move-item" | "mi" | "ren" | "rename" | "rename-item" | "rni" | "cp"
        | "copy" | "copy-item" | "cpi" => {
            let (sources, to) = transfer(args);
            let copies = matches!(exe, "cp" | "copy" | "copy-item" | "cpi");
            let is_ref = |path: &str| {
                let path = directories::normalize(path);
                split_name(path.trim_end_matches('/')).1 == "ref"
            };
            (!copies && sources.iter().any(|path| holds(path)))
                || (to.is_some_and(holds) && sources.into_iter().any(is_ref))
        }
        _ => is_dotnet_file_op(exe) && any(),
    }
}

/// Whether a command can change a file that `selects` accepts. Arguments are already lowercase.
pub(super) fn writes_to(exe: &str, args: &[String], selects: &dyn Fn(&str) -> bool) -> bool {
    if fetch_exec::is_fetch_command(exe) {
        return download_outputs(exe, args).into_iter().any(selects);
    }
    if is_dotnet_file_op(exe) {
        return args
            .iter()
            .any(|a| a.split([',', '\'', '"']).any(|p| selects(p.trim())));
    }
    if matches!(exe, "python" | "python3" | "py") {
        return args.iter().any(|a| {
            a.contains("open(")
                && a.split(['\'', '"']).any(selects)
                && a.split(['\'', '"'])
                    .any(|p| matches!(p, "a" | "w" | "wb" | "x"))
        });
    }
    if exe == "dd" {
        return args
            .iter()
            .filter_map(|a| a.strip_prefix("of="))
            .any(selects);
    }
    let write = matches!(
        exe,
        "rm" | "rmdir"
            | "rd"
            | "unlink"
            | "del"
            | "erase"
            | "mv"
            | "cp"
            | "move"
            | "copy"
            | "ren"
            | "rename"
            | "chmod"
            | "chown"
            | "truncate"
            | "shred"
            | "tee"
            | "touch"
            | "remove-item"
            | "ri"
            | "set-content"
            | "sc"
            | "add-content"
            | "ac"
            | "clear-content"
            | "out-file"
            | "move-item"
            | "copy-item"
            | "rename-item"
            | "new-item"
            | "set-item"
            | "icacls"
            | "ln"
            | "install"
    ) || (exe == "find" && args.iter().any(|a| a == "-delete"))
        || (matches!(exe, "sed" | "perl")
            && args.iter().any(|a| {
                a.starts_with("--in-place")
                    || a.strip_prefix('-')
                        .is_some_and(|flags| !flags.starts_with('-') && flags.contains('i'))
            }));
    write
        && args.iter().any(|p| {
            selects(p) || (p.contains(',') && windows_hardline::ps_array_items(p).any(selects))
        })
}
