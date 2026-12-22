//! Self-repository and Orbis control-file protection helpers for `shell::inspect`.
#![forbid(unsafe_code)]

use super::{
    command_context, command_policy, directories, fetch_exec, shell::PARAM_PREFIX,
    windows_hardline, wrappers,
};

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
    ) || is_dotnet_folder_op(exe)
}

/// Whether a .NET method deletes or moves a whole folder.
pub(super) fn is_dotnet_folder_op(exe: &str) -> bool {
    matches!(
        windows_hardline::normalize_dotnet_exe(exe).as_ref(),
        "[io.directory]::delete" | "[io.directory]::move"
    )
}

/// `args` are lowercase, and `raw_args` are the same arguments as written.
pub(super) fn self_repo_guard(
    exe: &str,
    args: &[String],
    raw_args: &[String],
    local: Option<&str>,
) -> bool {
    if exe == "pkill" {
        return args.iter().any(|a| command_policy::process_pattern(a));
    }
    if matches!(exe, "stop-process" | "taskkill" | "killall") {
        return args.iter().any(|a| command_policy::process_name(a));
    }
    writes_to(exe, args, &|path| protected(path, local))
        || replaces_grants(exe, args, raw_args, local)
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
type Transfer<'a> = (Vec<&'a str>, Option<&'a str>);

/// The operands as `mv` and `cp` read them, or `None` for options that they do not have. PowerShell
/// has aliases with the same names.
fn posix_transfer<'a>(exe: &str, args: &'a [String]) -> Option<Transfer<'a>> {
    let letters = match exe {
        "mv" => "bfhinuvTZ",
        "cp" => "abcdfgHilLnpPrRsTuvxXZ",
        _ => return None,
    };
    let mut sources = Vec::new();
    let mut to = None;
    let mut options = true;
    let mut it = args.iter().map(String::as_str);
    while let Some(arg) = it.next() {
        if !options || arg == "-" || !arg.starts_with('-') {
            sources.push(arg);
        } else if arg == "--" {
            options = false;
        } else if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = long
                .split_once('=')
                .map_or((long, None), |(name, value)| (name, Some(value)));
            if "target-directory".starts_with(name) {
                to = value.or_else(|| it.next());
            } else if name.len() > 1 && "suffix".starts_with(name) && value.is_none() {
                it.next();
            }
        } else {
            let value = command_context::short_value(arg, "tS");
            let flags = value.map_or(&arg[1..], |(option, attached)| {
                &arg[1..arg.len() - attached.len() - option.len_utf8()]
            });
            let parameter = arg.len() > 3
                && (windows_hardline::is_ps_path_param(&arg[1..].to_ascii_lowercase())
                    || windows_hardline::is_ps_non_path_value_flag(arg));
            if parameter || !flags.chars().all(|c| letters.contains(c)) {
                return None;
            }
            match value {
                Some(('t', "")) => to = it.next(),
                Some(('t', attached)) => to = Some(attached),
                Some((_, "")) => {
                    it.next();
                }
                _ => {}
            }
        }
    }
    if to.is_none() && sources.len() > 1 {
        to = sources.pop();
    }
    Some((sources, to))
}

/// The operands as PowerShell and cmd read them.
fn ps_transfer<'a>(exe: &str, args: &'a [String]) -> Transfer<'a> {
    let renames = matches!(exe, "ren" | "rename-item" | "rni");
    // Parameters can take the paths in any order, and the other operands fill what is left.
    let (mut named, mut operands) = (Vec::new(), Vec::new());
    let mut to = None;
    let mut it = args.iter().map(String::as_str);
    while let Some(arg) = it.next() {
        let option = arg.strip_prefix(windows_hardline::PS_DASH_PREFIX);
        let Some(option) = option.filter(|_| !windows_hardline::is_ps_array(arg)) else {
            operands.push(arg);
            continue;
        };
        let (key, value) = option
            .split_once(':')
            .map_or((option, None), |(key, value)| (key, Some(value)));
        let key = key.to_ascii_lowercase();
        let value = value.filter(|value| !value.is_empty());
        if (key.len() >= 3 && "destination".starts_with(&key))
            || (renames && !key.is_empty() && "newname".starts_with(&key))
        {
            to = value.or_else(|| it.next());
        } else if !key.is_empty() && windows_hardline::is_ps_path_param(&key) {
            named.extend(value.or_else(|| it.next()));
        } else if value.is_none() && windows_hardline::is_ps_non_path_value_flag(arg) {
            // An array value goes on after each closing comma.
            while it.next().is_some_and(|value| value.ends_with(',')) {}
        }
    }
    if to.is_none() && named.len() + operands.len() > 1 {
        to = operands.pop();
    }
    named.append(&mut operands);
    (named, to)
}

/// The operands of `rsync`, wherever its options are. It writes to the last one.
pub(super) fn rsync_operands(args: &[String]) -> Vec<&str> {
    const VALUES: &[&str] = &[
        "address",
        "backup-dir",
        "block-size",
        "bwlimit",
        "cc",
        "checksum-choice",
        "checksum-seed",
        "chmod",
        "chown",
        "compare-dest",
        "compress-choice",
        "compress-level",
        "compress-threads",
        "contimeout",
        "copy-as",
        "copy-dest",
        "debug",
        "early-input",
        "exclude",
        "exclude-from",
        "files-from",
        "filter",
        "groupmap",
        "iconv",
        "include",
        "include-from",
        "info",
        "link-dest",
        "log-file",
        "log-file-format",
        "log-format",
        "max-alloc",
        "max-delete",
        "max-size",
        "min-size",
        "modify-window",
        "only-write-batch",
        "out-format",
        "outbuf",
        "partial-dir",
        "password-file",
        "port",
        "protocol",
        "read-batch",
        "remote-option",
        "rsh",
        "rsync-path",
        "skip-compress",
        "sockopts",
        "stderr",
        "stop-after",
        "stop-at",
        "suffix",
        "temp-dir",
        "time-limit",
        "timeout",
        "usermap",
        "write-batch",
        "zc",
        "zl",
        "zt",
    ];
    let mut operands = Vec::new();
    let mut it = args.iter().map(String::as_str);
    while let Some(arg) = it.next() {
        if arg == "--" {
            operands.extend(it);
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            if VALUES.contains(&long) {
                it.next();
            }
        } else if arg.starts_with('-') {
            if matches!(command_context::short_value(arg, "efBMT@"), Some((_, ""))) {
                it.next();
            }
        } else {
            operands.push(arg);
        }
    }
    operands
}

/// Whether a command removes or empties the files that `find` or `xargs` gives it.
pub(super) fn removes_files(command: &[String]) -> bool {
    const REMOVES: &[&str] = &["rm", "rmdir", "unlink", "shred", "mv", "truncate"];
    let Some((program, rest)) = wrappers::peel_wrappers(command) else {
        return false;
    };
    let exe = windows_hardline::normalize_exe(program);
    // The script of a shell and the text of `env -S` have the command in one word.
    REMOVES.contains(&exe.as_str())
        || ((fetch_exec::is_shell_sink(&exe) || wrappers::is_command_carrier(&exe, rest))
            && rest.iter().any(|word| {
                word.to_ascii_lowercase()
                    .replace(r"\_", " ")
                    .split(|c: char| !(c.is_ascii_alphanumeric() || "-_.".contains(c)))
                    .any(|name| REMOVES.contains(&name))
            }))
}

/// Whether `find` starts at a folder that holds the grants, or at the current one, `local`.
pub(super) fn finds_grants(args: &[String], local: Option<&str>) -> bool {
    let roots = command_context::find_roots(args);
    roots.iter().any(|root| holds_grants(root, local))
        || (roots.is_empty() && holds_grants(".", local))
}

/// Whether `find` runs a command that removes what it finds in the grants folder.
fn find_removes(args: &[String], holds: &dyn Fn(&str) -> bool) -> bool {
    args.iter().enumerate().any(|(at, arg)| {
        if !matches!(arg.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            return false;
        }
        let command = args[at + 1..]
            .split(|word| matches!(word.as_str(), ";" | "+" | "\\"))
            .next()
            .unwrap_or(&[]);
        // Without a starting point, `find` starts in the current directory.
        removes_files(command)
            && (args[..at].iter().any(|a| holds(a))
                || (command_context::find_roots(args).is_empty() && holds(".")))
    })
}

/// Whether a command deletes, moves, or replaces the grants folder through the folder around it.
/// `raw_args` are the arguments with their case.
fn replaces_grants(exe: &str, args: &[String], raw_args: &[String], local: Option<&str>) -> bool {
    let holds = |arg: &str| windows_hardline::ps_array_items(arg).any(|p| holds_grants(p, local));
    let any = || args.iter().any(|a| holds(a));
    let is_ref = |path: &str| {
        windows_hardline::ps_array_items(path).any(|item| {
            let item = directories::normalize(item);
            split_name(item.trim_end_matches('/'))
                .1
                .eq_ignore_ascii_case("ref")
        })
    };
    match exe {
        "rm" | "rmdir" | "rd" | "unlink" | "del" | "erase" | "remove-item" | "ri" => any(),
        "find" => (args.iter().any(|a| a == "-delete") && any()) || find_removes(raw_args, &holds),
        "rsync" => {
            let operands = rsync_operands(raw_args);
            let Some((to, sources)) = operands.split_last() else {
                return false;
            };
            let deletes = |a: &String| a.starts_with("--del") && !a.starts_with("--dela");
            let moves =
                |a: &String| matches!(&**a, "--remove-source-files" | "--remove-sent-files");
            (args.iter().any(deletes) && holds(to))
                || (args.iter().any(moves) && sources.iter().any(|path| holds(path)))
                || (holds(to)
                    && sources
                        .iter()
                        .any(|path| !path.ends_with('/') && is_ref(path)))
        }
        // The operands can be a pattern and any number of names.
        "rename" if any() => true,
        "mv" | "move" | "move-item" | "mi" | "ren" | "rename" | "rename-item" | "rni" | "cp"
        | "copy" | "copy-item" | "cpi" => {
            let (sources, to) =
                posix_transfer(exe, raw_args).unwrap_or_else(|| ps_transfer(exe, raw_args));
            let copies = matches!(exe, "cp" | "copy" | "copy-item" | "cpi");
            // `mv --exchange` moves each of its operands to the other one.
            let exchanges = exe == "mv"
                && args
                    .iter()
                    .any(|a| a.len() > 2 && "--exchange".starts_with(a.as_str()));
            (!copies && sources.iter().any(|path| holds(path)))
                || (exchanges && to.is_some_and(holds))
                || (to.is_some_and(holds) && sources.into_iter().any(is_ref))
        }
        _ => is_dotnet_folder_op(exe) && any(),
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
