//! Bounded literal command context. Never reads the host environment or filesystem.
#![forbid(unsafe_code)]
use super::{
    file_removal, git_commands, listings, normalized_tail, tool_commands, windows_hardline,
    wrappers, Failure,
};
use regex::Regex;
use std::sync::OnceLock;

pub(super) fn protected_path(raw: &str) -> bool {
    if windows_hardline::protected_root(raw) {
        return true;
    }
    let path = raw
        .trim_matches(['\'', '"'])
        .replace('\\', "/")
        .to_ascii_lowercase();
    let glob = |s: &str| s.contains(['*', '?', '[']);
    if path.starts_with("${") {
        if let Some(close) = path.find('}') {
            let var_expr = &path[..=close];
            let rest = &path[close + 1..];
            let rest_tail = normalized_tail(rest, false);
            let rest_first = rest_tail.split('/').next().unwrap_or("");
            let no_concrete_child = rest_first.is_empty() || glob(rest_first);
            let is_home_var = var_expr
                .strip_prefix("${home")
                .or_else(|| var_expr.strip_prefix("${userprofile"))
                .is_some_and(|t| t.starts_with(|c: char| !c.is_ascii_alphanumeric() && c != '_'));
            if is_home_var && no_concrete_child {
                return true;
            }
            // `${VAR:?}` aborts when VAR is unset or empty, so it cannot collapse to `/`.
            let checked = var_expr.split_once(":?").is_some_and(|(name, _)| {
                !name[2..].contains(|c: char| !c.is_alphanumeric() && c != '_')
            });
            if rest.starts_with('/') && no_concrete_child && !(checked && !rest.contains("..")) {
                return true;
            }
            return false;
        }
    }
    let tail = normalized_tail(&path, false);
    // macOS keeps `/etc`, `/var`, and `/tmp` in `/private`.
    let tail = match tail.strip_prefix("private/") {
        Some(rest) if path.starts_with('/') => rest,
        _ => tail.as_ref(),
    };
    let mut parts = tail.split('/');
    let first = parts.next().unwrap_or("");
    let second = parts.next();
    let no_child = second.is_none_or(glob);
    if path.starts_with('/') {
        return first.is_empty()
            || glob(first)
            || (no_child
                && (matches!(
                    first,
                    "home"
                        | "root"
                        | "etc"
                        | "usr"
                        | "var"
                        | "bin"
                        | "sbin"
                        | "boot"
                        | "lib"
                        | "lib64"
                        | "opt"
                        | "srv"
                        | "system"
                        | "library"
                        | "applications"
                        | "dev"
                        | "proc"
                        | "private"
                        | "sys"
                ) || drive(first)))
            || (matches!(first, "mnt" | "cygdrive")
                && second.is_some_and(drive)
                && parts.next().is_none_or(glob));
    }
    // `${EMPTY}/` or `$VAR/` expands to `/` when the variable is unset/empty.
    if first.starts_with('$') && path.ends_with('/') && no_child {
        return true;
    }
    (no_child
        && (first.starts_with('~')
            || matches!(
                first,
                "$home" | "${home}" | "$userprofile" | "${userprofile}"
            )
            || first.starts_with("${home")
            || first.starts_with("${userprofile")))
        || windows_hardline::is_drive_root(&path)
}

fn drive(v: &str) -> bool {
    v.len() == 1 && v.as_bytes()[0].is_ascii_alphabetic()
}

pub(super) fn device(path: &str) -> bool {
    static DEVICE: OnceLock<Regex> = OnceLock::new();
    path.starts_with('/') && DEVICE.get_or_init(||Regex::new(
        r"^(?:proc/sysrq-trigger|dev/(?:(?:sd|hd|x?vd)[a-z]+\d*|nvme\d+(?:n\d+)?(?:p\d+)?|mmcblk\d+(?:p\d+)?|r?disk\d+(?:s\d+)?|dm-\d+|md\d+|mapper/.+))$"
    ).unwrap()).is_match(&normalized_tail(path,false))
}

/// Parse a short-option cluster such as `-vt` or `-t/tmp`. Returns the first option that
/// takes a value with its attached text.
pub(super) fn short_value<'a>(arg: &'a str, takes_value: &str) -> Option<(char, &'a str)> {
    let flags = arg.strip_prefix('-').filter(|f| !f.starts_with('-'))?;
    let (at, opt) = flags
        .char_indices()
        .find(|(_, c)| takes_value.contains(*c))?;
    Some((opt, &flags[at + opt.len_utf8()..]))
}

/// Options of GNU `find` in its expression that start like the `-f PATH` of BSD.
const FIND_F_TESTS: &[&str] = &[
    "-false",
    "-files0-from",
    "-flags",
    "-fls",
    "-follow",
    "-fprint",
    "-fprint0",
    "-fprintf",
    "-fstype",
];

/// The starting points of `find`, and the expression after them.
pub(super) fn find_parts(args: &[String]) -> (Vec<&str>, &[String]) {
    let mut roots = Vec::new();
    let mut start = 0;
    while let Some(flags) = args.get(start).and_then(|a| a.strip_prefix('-')) {
        if flags == "D" {
            start += 2;
            continue;
        }
        if flags.starts_with('O') {
            start += 1;
            continue;
        }
        // The options of GNU and BSD, where a path follows `f`.
        let (letters, path) = match flags.split_once('f') {
            Some((letters, path)) => (letters, Some(path)),
            None => (flags, None),
        };
        if flags.is_empty()
            || !letters.bytes().all(|b| b"EHLPXdsx".contains(&b))
            || FIND_F_TESTS.contains(&args[start].as_str())
        {
            break;
        }
        start += 1;
        match path {
            Some("") => {
                roots.extend(args.get(start).map(String::as_str));
                start += 1;
            }
            Some(path) => roots.push(path),
            None => {}
        }
    }
    start += usize::from(args.get(start).is_some_and(|a| a == "--"));
    let rest = args.get(start..).unwrap_or(&[]);
    let len = rest
        .iter()
        .position(|a| a.starts_with('-') || matches!(a.as_str(), "(" | "!" | "\\"))
        .unwrap_or(rest.len());
    roots.extend(rest[..len].iter().map(String::as_str));
    (roots, &rest[len..])
}

/// The starting points of `find`, which precede its expression.
pub(super) fn find_roots(args: &[String]) -> Vec<&str> {
    find_parts(args).0
}

pub(super) fn destructive(exe: &str, args: &[String]) -> bool {
    let has = |value: &str| args.iter().any(|a| a.eq_ignore_ascii_case(value));
    let root = || args.iter().any(|a| protected_path(a));
    // `find ~ -name '*.x' -exec mv {} dir` moves the files that a test selects.
    let removes = |at: usize, command: &[String]| {
        let program = wrappers::peel_wrappers(command)
            .map(|(program, _)| windows_hardline::normalize_exe(program));
        file_removal::removes_files(command, &file_removal::Given::default())
            && !(program.as_deref() == Some("mv")
                && listings::selects_names(find_parts(&args[..at]).1, false))
    };
    match exe {
        "cp" => args.last().is_some_and(|p| device(p)),
        "dd" => args
            .iter()
            .filter_map(|a| a.strip_prefix("of="))
            .any(device),
        "tee" | "shred" | "wipefs" | "blkdiscard" | "mke2fs" | "mkswap" => {
            args.iter().any(|a| device(a))
        }
        "sgdisk" | "parted" => {
            args.iter().any(|a| device(a))
                && (has("--zap-all") || has("mklabel") || has("mkpart") || has("rm"))
        }
        "find" => {
            find_roots(args).into_iter().any(protected_path)
                && (has("-delete")
                    || file_removal::find_commands(args).any(|(at, c)| removes(at, c)))
        }
        "unlink" => root(),
        "mv" => {
            let mut has_target_dir = false;
            let mut end_opts = false;
            let mut operands = Vec::new();
            let mut it = args.iter();
            while let Some(a) = it.next() {
                if !end_opts && a == "--" {
                    end_opts = true;
                } else if !end_opts && matches!(a.as_str(), "--target-directory" | "--suffix") {
                    has_target_dir |= a == "--target-directory";
                    it.next();
                } else if !end_opts && a.starts_with("--target-directory=") {
                    has_target_dir = true;
                } else if let Some((opt, attached)) = short_value(a, "tS").filter(|_| !end_opts) {
                    has_target_dir |= opt == 't';
                    if attached.is_empty() {
                        it.next();
                    }
                } else if !end_opts && a.starts_with('-') && a.len() > 1 {
                    continue;
                } else {
                    operands.push(a.as_str());
                }
            }
            let sources = if has_target_dir || operands.len() <= 1 {
                operands.as_slice()
            } else {
                &operands[..operands.len() - 1]
            };
            sources.iter().any(|p| protected_path(p))
        }
        "chmod" | "chown" => {
            root()
                && (has("--recursive")
                    || args.iter().any(|a| a.starts_with('-') && a.contains('R')))
        }
        "rsync" => {
            let has_delete = args.iter().any(|a| {
                let l = a.to_ascii_lowercase();
                l == "--del" || l == "--delete" || l.starts_with("--delete-")
            });
            if !has_delete {
                return false;
            }
            super::self_repo::rsync_operands(args)
                .last()
                .is_some_and(|dest| protected_path(dest))
        }
        "kill" => {
            let mut end_opts = false;
            let mut saw_flag = false;
            let mut it = args.iter().enumerate();
            while let Some((i, a)) = it.next() {
                if !end_opts && a == "--" {
                    end_opts = true;
                    continue;
                }
                if !end_opts && matches!(a.as_str(), "-l" | "-L" | "--list" | "--table") {
                    // Listing signal names sends nothing.
                    return false;
                }
                if !end_opts && matches!(a.as_str(), "-s" | "--signal" | "-n") {
                    saw_flag = true;
                    it.next();
                    continue;
                }
                if !end_opts && (a.starts_with("--signal=") || (a.starts_with("-s") && a.len() > 2))
                {
                    saw_flag = true;
                    continue;
                }
                if a == "1" {
                    return true;
                }
                if a == "-1" {
                    if end_opts || saw_flag || i > 0 || args.len() == 1 {
                        return true;
                    }
                    saw_flag = true;
                    continue;
                }
                if !end_opts && a.starts_with('-') {
                    saw_flag = true;
                }
            }
            false
        }
        "killall5" => true,
        "pkill" => has(".") || has(".*"),
        "systemctl" | "loginctl" => args.iter().any(|a| {
            matches!(
                a.trim_end_matches(".target"),
                "poweroff" | "halt" | "reboot" | "kexec"
            )
        }),
        _ => false,
    }
}

pub(super) use super::brace_expand::{expand, readings};

pub(super) fn windows_variant(raw: &str) -> String {
    static CALL_LIT: OnceLock<Regex> = OnceLock::new();
    let folded: String = raw
        .replace("`\r\n", "")
        .replace("`\n", "")
        .chars()
        .map(|c| match c {
            '‘' | '’' => '\'',
            '“' | '”' => '"',
            '–' | '—' | '―' => '-',
            c if c.is_whitespace() && !c.is_ascii() => ' ',
            _ => c,
        })
        .collect();
    let cleaned = super::ps_text::strip_glued_comments(&folded)
        .unwrap_or_else(|| super::ps_text::strip_block_comments(&folded).into_owned())
        .replace("`", "")
        .replace('^', "")
        .replace("'+'", "")
        .replace("\"+\"", "");
    // `@('a','b')` passes the same operands as `a,b`.
    static ARRAY: OnceLock<Regex> = OnceLock::new();
    let cleaned = ARRAY
        .get_or_init(|| Regex::new(r"@\(([^()|;&]*)\)").unwrap())
        .replace_all(&cleaned, "$1");
    CALL_LIT
        .get_or_init(|| Regex::new(r#"&\s*\(\s*['"]([^'"]+)['"]\s*\)"#).unwrap())
        .replace_all(&cleaned, "$1")
        .into_owned()
}

pub(super) fn fork_loop(text: &str) -> bool {
    static FORK: OnceLock<Regex> = OnceLock::new();
    FORK.get_or_init(|| {
        Regex::new(r"(\w+)\s*\(\)\s*\{\s*(\w+)\s*\|\s*(\w+)\s*&\s*\}\s*;\s*(\w+)").unwrap()
    })
    .captures_iter(text)
    .any(|cap| (2..=4).all(|n| cap[n] == cap[1]))
}

pub(super) fn is_interpreter_name(exe: &str) -> bool {
    matches!(
        exe,
        "node" | "deno" | "bun" | "py" | "pypy" | "perl" | "awk" | "ruby" | "php"
    ) || exe
        .strip_prefix("python")
        .is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
}

/// A quoted string in Python or JavaScript source, including template literals.
const STRING: &str = r#"(?:'([^']*)'|"([^"]*)"|`([^`]*)`)"#;

/// The text of a [`STRING`] match whose groups start at `first`.
fn string_group<'a>(cap: &regex::Captures<'a>, first: usize) -> &'a str {
    (first..first + 3)
        .find_map(|n| cap.get(n))
        .map_or("", |m| m.as_str())
}

pub(super) fn extract_quoted_list(list_src: &str) -> String {
    static ITEM: OnceLock<Regex> = OnceLock::new();
    ITEM.get_or_init(|| Regex::new(STRING).unwrap())
        .captures_iter(list_src)
        .map(|c| string_group(&c, 1).to_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn embedded(exe: &str, args: &[String]) -> Result<Vec<String>, ()> {
    if matches!(exe, "npm" | "npm.cmd") {
        return Ok(super::supply_chain::npm_scripts(args));
    }
    if matches!(exe, "git" | "git-for-each-repo") {
        let aliases = args.windows(2).filter(|a| {
            // Git compares the section and key names without case.
            a[0] == "-c"
                && a[1]
                    .get(..6)
                    .is_some_and(|key| key.eq_ignore_ascii_case("alias."))
        });
        let mut out: Vec<String> = aliases
            .filter_map(|a| a[1].split_once("=!").map(|(_, v)| v.to_owned()))
            .collect();
        out.extend(git_commands::carried(exe, args));
        return Ok(out);
    }
    if exe.starts_with("git-") {
        return Ok(git_commands::carried(exe, args));
    }
    if exe == "find" {
        let mut out = Vec::new();
        for (_, slice) in file_removal::find_commands(args) {
            if let Some((prog, rest)) = wrappers::peel_wrappers(slice) {
                let inner_exe = windows_hardline::normalize_exe(prog);
                match wrappers::shell_command(&inner_exe, rest) {
                    Ok(cmd) if !cmd.is_empty() => out.push(cmd),
                    _ => out.push(slice.join(" ")),
                }
            }
        }
        return Ok(out);
    }
    let mut out = tool_commands::carried(exe, args);
    if !is_interpreter_name(exe) {
        return Ok(out);
    }
    static CALL: OnceLock<Regex> = OnceLock::new();
    static ARGV_LIST: OnceLock<Regex> = OnceLock::new();
    static NODE_SPAWN: OnceLock<Regex> = OnceLock::new();
    let call = CALL.get_or_init(|| {
        Regex::new(&format!(
            r"(?i)\b(system|exec|execsync|execfile|execfilesync|popen|rmtree|rmsync|rmdirsync|rm|rmdir|removesync|remove|call|check_call|check_output|run|spawn|spawnsync)\s*\(\s*{STRING}"
        ))
        .unwrap()
    });
    let argv_list = ARGV_LIST.get_or_init(|| {
        Regex::new(concat!(
            r#"(?i)\b(?:run|popen|call|check_call|check_output|execfile|execfilesync|"#,
            r#"spawn|spawnsync)\s*\(\s*\[([^\]]+)\]"#
        ))
        .unwrap()
    });
    let node_spawn = NODE_SPAWN.get_or_init(|| {
        Regex::new(&format!(
            r"(?i)\b(?:execfile|execfilesync|spawn|spawnsync)\s*\(\s*{STRING}\s*,\s*\[([^\]]+)\]"
        ))
        .unwrap()
    });
    for a in args {
        for cap in call.captures_iter(a) {
            let value = string_group(&cap, 2);
            let name = cap[1].to_ascii_lowercase();
            if name.starts_with("rm") || name.starts_with("remove") {
                // Node and Deno removals need an explicit recursive option.
                if (name == "rmtree" || a.contains("recursive")) && protected_path(value) {
                    return Err(());
                }
            } else if !value.is_empty() {
                out.push(value.to_owned());
            }
        }
        for cap in argv_list.captures_iter(a) {
            let joined = extract_quoted_list(&cap[1]);
            if !joined.is_empty() {
                out.push(joined);
            }
        }
        for cap in node_spawn.captures_iter(a) {
            let rest = extract_quoted_list(&cap[4]);
            if !rest.is_empty() {
                out.push(format!("{} {rest}", string_group(&cap, 1)));
            }
        }
    }
    Ok(out)
}

/// The longest directory that relative operands are joined to.
const MAX_DIRECTORY: usize = 1 << 12;

/// The arguments of a command that can delete or change many files, with the relative operands
/// that can lead to a protected folder joined to the directory `cwd`.
pub(super) fn scope_args(exe: &str, args: &[String], cwd: Option<&str>) -> Vec<String> {
    let scoped = matches!(
        exe,
        "rm" | "remove-item"
            | "rd"
            | "ri"
            | "rmdir"
            | "del"
            | "erase"
            | "find"
            | "chmod"
            | "chown"
            | "mv"
            | "rsync"
    );
    let Some(cwd) = cwd.filter(|c| scoped && c.len() <= MAX_DIRECTORY) else {
        return args.to_vec();
    };
    let split;
    let args = if windows_hardline::is_cmd_delete(exe) {
        split = windows_hardline::split_cmd_switches(args);
        &split
    } else {
        args
    };
    let root = cwd.trim_end_matches(['/', '\\']);
    let at_root =
        root.len() <= 128 && (protected_path(cwd) || windows_hardline::is_drive_root(cwd));
    let place = |item: &str| {
        if item.is_empty()
            || item.starts_with(['-', '/', '\\', '$', '~', '%'])
            || item.contains(':')
        {
            item.to_owned()
        } else if item.split(['/', '\\']).any(|part| part == "..") {
            super::directories::resolve(Some(cwd), item)
        } else if at_root {
            format!("{root}/{item}")
        } else {
            item.to_owned()
        }
    };
    // An absolute element of a PowerShell array stays as it is.
    let place_all = |text: &str| text.split(',').map(place).collect::<Vec<_>>().join(",");
    // A comma in `--exclude=a,b` separates no paths. PowerShell commands have no such options.
    let posix = matches!(exe, "find" | "chmod" | "chown" | "mv" | "rsync");
    let is_option = |text: &str| {
        posix
            && text.starts_with("--")
            && text
                .split(',')
                .next()
                .is_some_and(|head| head.contains('='))
    };
    let ordered: Vec<String>;
    let mut args = args;
    if exe == "find" {
        // The path in `-f/x` is a starting point, too.
        let (roots, expression) = find_parts(args);
        // A root such as `-a` needs the option again, to be no part of the expression. The option
        // has to come before any plain root, so then each root gets it.
        let named = roots
            .iter()
            .any(|root| root.starts_with('-') || matches!(*root, "(" | "!" | "\\"));
        ordered = roots
            .into_iter()
            .flat_map(|root| named.then_some("-f").into_iter().chain([root]))
            .map(str::to_owned)
            .chain(expression.iter().cloned())
            .collect();
        args = &ordered;
    }
    let implied =
        (at_root && exe == "find" && find_roots(args).is_empty()).then(|| format!("{root}/"));
    implied
        .into_iter()
        .chain(
            args.iter()
                .map(|arg| match windows_hardline::ps_param_value(arg) {
                    Some((key, value)) if windows_hardline::is_ps_path_param(&key) => {
                        format!("-{key}:{}", place_all(value))
                    }
                    Some(_) if !windows_hardline::is_ps_array(arg) => arg.clone(),
                    _ if is_option(arg) => arg.clone(),
                    _ => place_all(arg),
                }),
        )
        .collect()
}

pub(super) fn parse_watch_command(args: &[String]) -> super::Checked<String> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') {
            break;
        }
        if matches!(a, "-n" | "--interval" | "-q" | "--equexit") {
            i += 2;
            if i > args.len() {
                return Err(Failure::Invalid);
            }
            continue;
        }
        if a.starts_with("--interval=")
            || a.starts_with("--equexit=")
            || a.starts_with("--differences=")
            || (a.starts_with("-n") && a.len() > 2)
            || (a.starts_with("-q") && a.len() > 2)
        {
            i += 1;
            continue;
        }
        if matches!(
            a,
            "-b" | "--beep"
                | "-c"
                | "--color"
                | "-C"
                | "--no-color"
                | "-d"
                | "--differences"
                | "-e"
                | "--errexit"
                | "-g"
                | "--chgexit"
                | "-p"
                | "--precise"
                | "-r"
                | "--no-rerun"
                | "-t"
                | "--no-title"
                | "-w"
                | "--no-wrap"
                | "-x"
                | "--exec"
        ) {
            i += 1;
            continue;
        }
        return Err(Failure::Invalid);
    }
    Ok(args[i..].join(" "))
}
