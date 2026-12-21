//! Bounded literal command context. Never reads the host environment or filesystem.
#![forbid(unsafe_code)]
use super::{normalized_tail, windows_hardline, Failure};
use regex::Regex;
use std::sync::OnceLock;

pub(super) fn protected_path(raw: &str) -> bool {
    let path = raw
        .trim_matches(['\'', '"'])
        .replace('\\', "/")
        .to_ascii_lowercase();
    let tail = normalized_tail(&path, false);
    let mut parts = tail.split('/');
    let first = parts.next().unwrap_or("");
    let second = parts.next();
    let glob = |s: &str| s.contains(['*', '?', '[']);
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
    (no_child
        && (first.starts_with('~')
            || matches!(
                first,
                "$home" | "${home}" | "$userprofile" | "${userprofile}"
            )))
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
            root()
                && (has("-delete")
                    || ((has("-exec") || has("-execdir"))
                        && args
                            .iter()
                            .any(|a| matches!(a.as_str(), "rm" | "shred" | "unlink"))))
        }
        "mv" => args
            .iter()
            .find(|a| !a.starts_with('-'))
            .is_some_and(|p| protected_path(p)),
        "chmod" | "chown" => {
            root()
                && (has("--recursive")
                    || args.iter().any(|a| a.starts_with('-') && a.contains('R')))
        }
        "rsync" => has("--delete") && args.last().is_some_and(|a| protected_path(a)),
        "kill" => args
            .iter()
            .enumerate()
            .any(|(i, a)| a == "1" || (a == "-1" && (i > 0 || args.len() == 1))),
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
    COMMENT
        .get_or_init(|| Regex::new(r"(?s)<#.*?#>").unwrap())
        .replace_all(&folded, " ")
        .replace("`", "")
        .replace('^', "")
        .replace("'+'", "")
        .replace("\"+\"", "")
}

pub(super) fn fork_loop(text: &str) -> bool {
    static FORK: OnceLock<Regex> = OnceLock::new();
    FORK.get_or_init(|| {
        Regex::new(r"(\w+)\s*\(\)\s*\{\s*(\w+)\s*\|\s*(\w+)\s*&\s*\}\s*;\s*(\w+)").unwrap()
    })
    .captures_iter(text)
    .any(|cap| (2..=4).all(|n| cap[n] == cap[1]))
}

pub(super) fn embedded(exe: &str, args: &[String]) -> Result<Vec<String>, ()> {
    if exe == "git" {
        return Ok(args
            .windows(2)
            .filter(|a| a[0] == "-c" && a[1].starts_with("alias."))
            .filter_map(|a| a[1].split_once("=!").map(|(_, v)| v.to_owned()))
            .collect());
    }
    if !matches!(
        exe,
        "python" | "python3" | "py" | "pypy" | "perl" | "awk" | "ruby" | "php"
    ) {
        return Ok(Vec::new());
    }
    static CALL: OnceLock<Regex> = OnceLock::new();
    let call = CALL.get_or_init(|| {
        Regex::new(r#"(?i)\b(system|exec|popen|rmtree)\s*\(\s*['"]([^'"]+)['"]"#).unwrap()
    });
    args.iter()
        .flat_map(|a| call.captures_iter(a))
        .map(|cap| {
            if cap[1].eq_ignore_ascii_case("rmtree") {
                return if protected_path(&cap[2]) {
                    Err(())
                } else {
                    Ok(String::new())
                };
            }
            Ok(cap[2].to_owned())
        })
        .collect()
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
    args.iter()
        .map(|a| {
            if !a.starts_with(['-', '/', '\\', '$', '~']) && !a.contains(':') && root.len() <= 128 {
                format!("{root}/{a}")
            } else {
                a.clone()
            }
        })
        .collect()
}
