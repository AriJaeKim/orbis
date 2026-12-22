//! Bounded literal command context. Never reads the host environment or filesystem.
#![forbid(unsafe_code)]
use super::{normalized_tail, windows_hardline, Failure};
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

/// The starting points of `find`, which precede its expression.
fn find_roots(args: &[String]) -> &[String] {
    let mut start = 0;
    while let Some(a) = args.get(start) {
        match a.as_str() {
            "-H" | "-L" | "-P" => start += 1,
            "-D" => start += 2,
            _ if a.starts_with("-O") => start += 1,
            _ => break,
        }
    }
    let roots = args.get(start..).unwrap_or(&[]);
    let len = roots
        .iter()
        .position(|a| a.starts_with('-') || matches!(a.as_str(), "(" | "!" | "\\"))
        .unwrap_or(roots.len());
    &roots[..len]
}

pub(super) fn destructive(exe: &str, args: &[String]) -> bool {
    let has = |value: &str| args.iter().any(|a| a.eq_ignore_ascii_case(value));
    let root = || args.iter().any(|a| protected_path(a));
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
            find_roots(args).iter().any(|a| protected_path(a))
                && (has("-delete")
                    || args.iter().enumerate().any(|(i, a)| {
                        matches!(a.as_str(), "-exec" | "-execdir")
                            && args[i + 1..]
                                .iter()
                                .take_while(|t| !matches!(t.as_str(), ";" | "+" | "\\"))
                                .any(|t| {
                                    matches!(
                                        windows_hardline::normalize_exe(t).as_str(),
                                        "rm" | "shred" | "unlink"
                                    )
                                })
                    }))
        }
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
            let mut end_opts = false;
            let mut dest = None;
            let mut it = args.iter();
            while let Some(a) = it.next() {
                if !end_opts && a == "--" {
                    end_opts = true;
                } else if !end_opts
                    && matches!(
                        a.as_str(),
                        "--rsh"
                            | "--rsync-path"
                            | "--remote-option"
                            | "--block-size"
                            | "--partial-dir"
                            | "--max-delete"
                            | "--exclude"
                            | "--exclude-from"
                            | "--include"
                            | "--include-from"
                            | "--files-from"
                            | "--filter"
                            | "--max-size"
                            | "--min-size"
                            | "--bwlimit"
                            | "--chmod"
                            | "--chown"
                            | "--backup-dir"
                            | "--suffix"
                            | "--temp-dir"
                            | "--compare-dest"
                            | "--copy-dest"
                            | "--link-dest"
                            | "--log-file"
                            | "--out-format"
                            | "--port"
                            | "--timeout"
                            | "--address"
                            | "--password-file"
                            | "--iconv"
                            | "--usermap"
                            | "--groupmap"
                    )
                {
                    it.next();
                } else if let Some((_, attached)) = short_value(a, "eTfMB@").filter(|_| !end_opts) {
                    if attached.is_empty() {
                        it.next();
                    }
                } else if !end_opts && a.starts_with('-') && a.len() > 1 {
                    continue;
                } else {
                    dest = Some(a.as_str());
                }
            }
            dest.is_some_and(protected_path)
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

pub(super) fn expand(words: &[String]) -> Result<Vec<String>, Failure> {
    let mut out = Vec::new();
    let mut remaining = 65536usize;
    for word in words {
        if let Some((prefix, rest)) = word.split_once('{') {
            if let Some((items, suffix)) = rest.split_once('}') {
                if items.contains(',') && !prefix.ends_with('$') {
                    for choice in items.split(',') {
                        remaining = remaining
                            .checked_sub(prefix.len() + choice.len() + suffix.len() + 1)
                            .ok_or(Failure::ParserBudgetExceeded)?;
                        if out.len() >= 4096 {
                            return Err(Failure::ParserBudgetExceeded);
                        }
                        let expanded = format!("{prefix}{choice}{suffix}");
                        if !expanded.is_empty() {
                            out.push(expanded);
                        }
                    }
                    continue;
                }
            }
        }
        out.push(word.clone());
    }
    Ok(out)
}

pub(super) fn windows_variant(raw: &str) -> String {
    static COMMENT: OnceLock<Regex> = OnceLock::new();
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
    let cleaned = COMMENT
        .get_or_init(|| Regex::new(r"(?s)<#.*?#>").unwrap())
        .replace_all(&folded, " ")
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

fn is_interpreter_name(exe: &str) -> bool {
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

fn extract_quoted_list(list_src: &str) -> String {
    static ITEM: OnceLock<Regex> = OnceLock::new();
    ITEM.get_or_init(|| Regex::new(STRING).unwrap())
        .captures_iter(list_src)
        .map(|c| string_group(&c, 1).to_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn embedded(exe: &str, args: &[String]) -> Result<Vec<String>, ()> {
    if exe == "git" {
        return Ok(args
            .windows(2)
            .filter(|a| a[0] == "-c" && a[1].starts_with("alias."))
            .filter_map(|a| a[1].split_once("=!").map(|(_, v)| v.to_owned()))
            .collect());
    }
    if exe == "find" {
        let mut out = Vec::new();
        for (i, a) in args.iter().enumerate() {
            if matches!(a.as_str(), "-exec" | "-execdir") {
                let slice: Vec<String> = args[i + 1..]
                    .iter()
                    .take_while(|t| !matches!(t.as_str(), ";" | "+" | "\\"))
                    .cloned()
                    .collect();
                if let Some((prog, rest)) = super::hardline::peel_wrappers(&slice) {
                    let inner_exe = windows_hardline::normalize_exe(prog);
                    if let Ok(cmd) = super::protected_branches::shell_command(&inner_exe, rest) {
                        if !cmd.is_empty() {
                            out.push(cmd);
                            continue;
                        }
                    }
                    out.push(slice.join(" "));
                }
            }
        }
        return Ok(out);
    }
    if !is_interpreter_name(exe) {
        return Ok(Vec::new());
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
    let mut out = Vec::new();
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

pub(super) fn scope_args(exe: &str, args: &[String], cwd: Option<&str>) -> Vec<String> {
    let Some(cwd) = cwd.filter(|c| protected_path(c) || windows_hardline::is_drive_root(c)) else {
        return args.to_vec();
    };
    if !matches!(
        exe,
        "rm" | "remove-item"
            | "rd"
            | "ri"
            | "rmdir"
            | "del"
            | "find"
            | "chmod"
            | "chown"
            | "mv"
            | "rsync"
    ) {
        return args.to_vec();
    }
    let root = cwd.trim_end_matches(['/', '\\']);
    let implied = (exe == "find" && find_roots(args).is_empty()).then(|| format!("{root}/"));
    implied
        .into_iter()
        .chain(args.iter().map(|a| {
            if a.contains(',') && !a.starts_with(['-', '/', '\\', '$', '~', ',']) {
                // Scope every element of a PowerShell array operand.
                return a
                    .split(',')
                    .map(|item| {
                        if item.is_empty()
                            || item.starts_with(['/', '\\', '$', '~'])
                            || item.contains(':')
                        {
                            item.to_owned()
                        } else {
                            format!("{root}/{item}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(",");
            }
            if !a.starts_with(['-', '/', '\\', '$', '~']) && !a.contains(':') && root.len() <= 128 {
                format!("{root}/{a}")
            } else {
                a.clone()
            }
        }))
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

/// tmux accepts any unambiguous prefix of a command name.
pub(super) fn is_send_keys(command: &str) -> bool {
    command == "send" || (command.len() > 5 && "send-keys".starts_with(command))
}

/// The text that `tmux send-keys` types into a pane. Keys are sent without separators.
pub(super) fn typed_keys(args: &[String]) -> String {
    let mut typed = String::new();
    let mut options = true;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if options && a == "--" {
            options = false;
        } else if options && a.starts_with('-') && a.len() > 1 {
            if short_value(a, "Nct").is_some_and(|(_, attached)| attached.is_empty()) {
                it.next();
            }
        } else {
            options = false;
            match a.to_ascii_lowercase().as_str() {
                "enter" | "kpenter" | "c-m" | "c-j" | "^m" | "^j" => typed.push('\n'),
                "space" => typed.push(' '),
                "tab" => typed.push('\t'),
                _ => typed.push_str(a),
            }
        }
    }
    typed
}

pub(super) fn parse_tmux_command(args: &[String]) -> super::Checked<String> {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        let a = args[i].as_str();
        if matches!(a, "-c" | "-f" | "-L" | "-S" | "-T") {
            i += 2;
        } else if matches!(
            a,
            "-2" | "-8" | "-C" | "-D" | "-l" | "-N" | "-u" | "-v" | "-V"
        ) {
            i += 1;
        } else {
            return Err(Failure::Invalid);
        }
    }
    let Some(sub) = args.get(i).map(String::as_str) else {
        return Ok(String::new());
    };
    if is_send_keys(sub) {
        return Ok(typed_keys(&args[i + 1..]));
    }
    if !matches!(
        sub,
        "new"
            | "new-session"
            | "neww"
            | "new-window"
            | "splitw"
            | "split-window"
            | "respawnp"
            | "respawn-pane"
            | "respawnw"
            | "respawn-window"
            | "run"
            | "run-shell"
    ) {
        return Ok(String::new());
    }
    i += 1;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') {
            break;
        }
        if matches!(
            a,
            "-c" | "-e" | "-f" | "-F" | "-l" | "-n" | "-p" | "-s" | "-t" | "-x" | "-y" | "-Z"
        ) {
            i += 2;
            if i > args.len() {
                return Err(Failure::Invalid);
            }
        } else if a.starts_with('-')
            && !a.starts_with("--")
            && a[1..].bytes().all(|b| b"AdDEPXabhvkIC".contains(&b))
        {
            i += 1;
        } else {
            return Err(Failure::Invalid);
        }
    }
    Ok(args[i..].join(" "))
}

pub(super) fn parse_start_process_command(args: &[String]) -> super::Checked<String> {
    let mut filepath: Option<String> = None;
    let mut arglist: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if let Some(stripped) = a.strip_prefix(['-', '\u{2013}', '\u{2014}', '\u{2015}']) {
            let (key_raw, attached) = match stripped.split_once(':') {
                Some((k, v)) => (k, Some(v)),
                None => (stripped, None),
            };
            let key = key_raw.to_ascii_lowercase();
            if key.is_empty() {
                return Err(Failure::Invalid);
            }
            let take_val = |idx: &mut usize| -> super::Checked<String> {
                if let Some(v) = attached {
                    Ok(v.trim_matches(['\'', '"']).to_owned())
                } else {
                    *idx += 1;
                    args.get(*idx).cloned().ok_or(Failure::Invalid)
                }
            };
            if key == "fp" || (key.len() >= 4 && "filepath".starts_with(&key)) {
                filepath = Some(take_val(&mut i)?);
            } else if key == "args" || (!key.is_empty() && "argumentlist".starts_with(&key)) {
                arglist.push(take_val(&mut i)?);
                // An array value continues past each trailing comma.
                while arglist.last().is_some_and(|v| v.ends_with(',')) && i + 1 < args.len() {
                    i += 1;
                    arglist.push(args[i].clone());
                }
            } else if matches!(
                key.as_str(),
                "verb" | "wd" | "ws" | "ea" | "wa" | "ov" | "ev"
            ) || [
                "workingdirectory",
                "windowstyle",
                "credential",
                "redirectstandarderror",
                "redirectstandardinput",
                "redirectstandardoutput",
                "environment",
                "erroraction",
                "warningaction",
                "outvariable",
                "errorvariable",
            ]
            .iter()
            .any(|f| key.len() >= 3 && f.starts_with(&key))
            {
                let _ = take_val(&mut i)?;
            } else if matches!(key.as_str(), "vb" | "db")
                || [
                    "wait",
                    "nonewwindow",
                    "passthru",
                    "useenvironment",
                    "loaduserprofile",
                    "whatif",
                    "confirm",
                    "verbose",
                    "debug",
                ]
                .iter()
                .any(|f| key.len() >= 2 && f.starts_with(&key))
            {
                // boolean switch
            } else {
                return Err(Failure::Invalid);
            }
        } else if filepath.is_none() {
            filepath = Some(a.to_owned());
        } else {
            arglist.push(a.to_owned());
        }
        i += 1;
    }
    let mut parts = Vec::new();
    if let Some(fp) = filepath {
        parts.push(fp);
    }
    // The elements of an argument array are joined with spaces.
    parts.extend(arglist.iter().map(|a| a.replace(',', " ")));
    Ok(parts.join(" "))
}

/// Whether `start` is used as the PowerShell alias of `Start-Process` rather than the cmd
/// builtin, which takes `/switches` and an optional title.
pub(super) fn is_start_process_alias(args: &[String]) -> bool {
    !args
        .first()
        .is_some_and(|a| a.starts_with('/') || a.is_empty())
        && args.iter().any(|a| {
            // Only the PowerShell alias takes an argument array.
            (a.contains(',') && !a.contains("://"))
                || a.strip_prefix(['-', '\u{2013}', '\u{2014}', '\u{2015}'])
                    .is_some_and(|flag| {
                        let key = flag.split(':').next().unwrap_or("").to_ascii_lowercase();
                        key == "args"
                            || (key.len() >= 2 && "argumentlist".starts_with(&key))
                            || (key.len() >= 4 && "filepath".starts_with(&key))
                    })
        })
}
