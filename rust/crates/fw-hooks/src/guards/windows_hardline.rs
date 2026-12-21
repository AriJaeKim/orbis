//! Windows & PowerShell destructive command guards and per-statement `-WhatIf` validation.
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/detection/windows_hardline.py` and `approval/detection/patterns.py`.
#![forbid(unsafe_code)]

use super::{ansi_c, hardline::HardlineKind, shell};

pub(super) fn normalize_exe(word: &str) -> String {
    let trimmed = word.trim_matches(|c| matches!(c, '\'' | '"'));
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let lower = base.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
}

pub(super) fn is_ps_recurse_flag(arg: &str) -> bool {
    let lower = arg.to_ascii_lowercase();
    let Some(flag) = lower.strip_prefix('-') else {
        return false;
    };
    !flag.is_empty() && "recurse".starts_with(flag)
}

pub(super) fn is_ps_force_flag(arg: &str) -> bool {
    let lower = arg.to_ascii_lowercase();
    let Some(flag) = lower.strip_prefix('-') else {
        return false;
    };
    flag.len() >= 2 && "force".starts_with(flag)
}

/// Check whether a PowerShell command carries a literal narrowing `-Include` (e.g. `-Include *.tmp`).
pub(super) fn has_narrowing_ps_include(args: &[String]) -> bool {
    for (i, arg) in args.iter().enumerate() {
        let lower = arg.to_ascii_lowercase();
        if lower == "/s" || lower == "--" {
            return false;
        }
        let val = if let Some(rest) = lower.strip_prefix("-inc") {
            if let Some((_, v)) = rest.split_once(':') {
                Some(v.trim_matches(['\'', '"']))
            } else {
                args.get(i + 1).map(|s| s.trim_matches(['\'', '"']))
            }
        } else {
            None
        };
        if let Some(v) = val {
            if !v.is_empty()
                && !v.contains([',', '$', '`', ';', '&', '|', '(', ')'])
                && v.chars().any(|c| !matches!(c, '*' | '?' | '.'))
            {
                return true;
            }
        }
    }
    false
}

/// Check if a path operand targets a Windows drive root (`C:\`, `C:/`, `C:\*`, `C:/*.*`).
pub(super) fn is_drive_root(raw: &str) -> bool {
    let p = raw.trim_matches(['\'', '"']).replace('\\', "/");
    let p = p.strip_prefix("//?/").unwrap_or(&p);
    let bytes = p.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'/' {
        return false;
    }
    let tail = &p[3..];
    if tail.is_empty() {
        return true;
    }
    let without_glob = tail
        .strip_suffix("*.*")
        .unwrap_or(tail)
        .trim_end_matches('*');
    without_glob
        .split('/')
        .all(|seg| matches!(seg, "" | "." | ".."))
}

fn is_whatif_guarded_verb(verb: &str) -> bool {
    matches!(
        verb,
        "clear-disk"
            | "format-volume"
            | "restart-computer"
            | "stop-computer"
            | "remove-item"
            | "ri"
            | "rm"
            | "rd"
            | "rmdir"
    )
}

fn is_other_hardline_verb(verb: &str) -> bool {
    matches!(
        verb,
        "format"
            | "format.com"
            | "del"
            | "erase"
            | "mkfs"
            | "dd"
            | "kill"
            | "shutdown"
            | "reboot"
            | "halt"
            | "poweroff"
            | "init"
            | "telinit"
            | "systemctl"
            | "diskpart"
    ) || verb.starts_with("mkfs.")
}

fn strip_ps_comment(stmt: &str) -> &str {
    let bytes = stmt.as_bytes();
    let mut quote: Option<u8> = None;
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if matches!(b, b'\'' | b'"') {
            quote = Some(b);
        } else if b == b'#' {
            return &stmt[..i];
        }
    }
    stmt
}

/// Verify per raw PowerShell statement that `-WhatIf` genuinely previews every guarded
/// destructive cmdlet and never exempts any other destructive statement in a chained command.
pub(super) fn whatif_preview_is_real(raw_command: &str) -> bool {
    let mut saw_guarded = false;
    for stmt in raw_command.split([
        '\r', '\n', '\u{0085}', '\u{2028}', '\u{2029}', ';', '&', '|',
    ]) {
        let trimmed = stmt.trim();
        if trimmed.is_empty() {
            continue;
        }
        let active = strip_ps_comment(trimmed);
        let tokens: Vec<&str> = active.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }
        if tokens.iter().any(|t| {
            let v = normalize_exe(t.trim_matches(['"', '\'', '(', ')']));
            is_other_hardline_verb(&v)
        }) {
            return false;
        }
        let guarded_indices: Vec<usize> = tokens
            .iter()
            .enumerate()
            .filter_map(|(idx, t)| {
                let v = normalize_exe(t.trim_matches(['"', '\'', '(', ')']));
                is_whatif_guarded_verb(&v).then_some(idx)
            })
            .collect();
        if guarded_indices.is_empty() {
            continue;
        }
        saw_guarded = true;
        if guarded_indices.len() > 1 {
            return false;
        }
        let tail = &tokens[guarded_indices[0] + 1..];
        if tail.iter().any(|t| {
            t.trim_matches(['"', '\''])
                .to_ascii_lowercase()
                .starts_with("-whatif:")
        }) {
            return false;
        }
        let Some(pos) = tail.iter().position(|t| {
            t.trim_end_matches(['"', '\''])
                .eq_ignore_ascii_case("-whatif")
        }) else {
            return false;
        };
        if pos > 0 && tail[pos - 1].ends_with(',') {
            return false;
        }
        if tail
            .iter()
            .any(|t| t.contains("$(") || t.contains('`') || t.starts_with('@'))
        {
            return false;
        }
    }
    saw_guarded
}

/// Allow only concrete workspace-relative targets. Unknown providers, expansions,
/// parent traversal and absent operands retain the conservative recursive-delete rule.
pub(super) fn relative_targets(args: &[String]) -> bool {
    let mut seen = false;
    for arg in args {
        let path = arg.replace('\\', "/").to_ascii_lowercase();
        if path.starts_with('-') || matches!(path.as_str(), "/s" | "/q" | "/f") {
            continue;
        }
        if path.starts_with('/')
            || path.contains([':', '$', '%', '~', '`', ',', '*', '?'])
            || path.split('/').any(|part| part == "..")
            || path.split('/').all(|part| matches!(part, "" | "."))
        {
            return false;
        }
        seen = true;
    }
    seen
}

fn protected_root(arg: &str) -> bool {
    if is_drive_root(arg) {
        return true;
    }
    let path = arg.replace('\\', "/").to_ascii_lowercase();
    let root = path.trim_end_matches(['/', '*']);
    if root.is_empty() && path.starts_with('/') {
        return true;
    }
    let root = root.strip_prefix("//?/").unwrap_or(root);
    let root = root.split_once(":/").map_or(root, |(_, tail)| tail);
    matches!(
        root,
        "~" | "$home"
            | "$env:userprofile"
            | "%userprofile%"
            | "%systemroot%"
            | "$env:systemroot"
            | "windows"
            | "windows/system32"
            | "users"
            | "program files"
            | "program files (x86)"
    )
}

/// Check Windows/PowerShell destructive commands at command position.
pub(super) fn check_windows_command(
    exe: &str,
    args: &[String],
    lower_args: &[String],
    whatif_ok: bool,
) -> Option<HardlineKind> {
    if whatif_ok && is_whatif_guarded_verb(exe) && !lower_args.iter().any(|a| a == "/s") {
        return None;
    }
    if matches!(exe, "remove-item" | "ri") {
        let has_rec = args.iter().any(|a| is_ps_recurse_flag(a));
        let has_force = args.iter().any(|a| is_ps_force_flag(a));
        if has_rec && !has_narrowing_ps_include(args) && args.iter().any(|a| protected_root(a)) {
            return Some(HardlineKind::WindowsDestructive);
        }
        if has_rec && has_force && !relative_targets(args) {
            return Some(HardlineKind::WindowsDestructive);
        }
        return None;
    }
    if matches!(exe, "rd" | "rmdir" | "del" | "erase") {
        let has_slash_s = lower_args.iter().any(|a| a == "/s");
        let has_slash_q = lower_args.iter().any(|a| a == "/q");
        let has_slash_f = lower_args.iter().any(|a| a == "/f");
        let has_rec = has_slash_s || args.iter().any(|a| is_ps_recurse_flag(a));
        let has_force = args.iter().any(|a| is_ps_force_flag(a));
        if has_rec && !has_narrowing_ps_include(args) && args.iter().any(|a| protected_root(a)) {
            return Some(HardlineKind::WindowsDestructive);
        }
        if matches!(exe, "rd" | "rmdir")
            && !relative_targets(args)
            && ((has_slash_s && has_slash_q) || (has_rec && has_force && !whatif_ok))
        {
            return Some(HardlineKind::WindowsDestructive);
        }
        if matches!(exe, "del" | "erase")
            && ((has_slash_s && (has_slash_f || has_slash_q))
                || (has_rec && has_force && !whatif_ok))
        {
            return Some(HardlineKind::WindowsDestructive);
        }
        return None;
    }
    match exe {
        "format-volume" | "diskpart" => Some(HardlineKind::WindowsDestructive),
        "format" | "format.com" => lower_args
            .iter()
            .any(|a| {
                a.len() >= 2 && a.as_bytes()[0].is_ascii_alphabetic() && a.as_bytes()[1] == b':'
            })
            .then_some(HardlineKind::WindowsDestructive),
        "clear-disk" | "stop-computer" | "restart-computer" => {
            (!whatif_ok).then_some(HardlineKind::WindowsDestructive)
        }
        "cipher" if lower_args.iter().any(|a| a == "/w" || a.starts_with("/w:")) => {
            Some(HardlineKind::WindowsDestructive)
        }
        "vssadmin"
            if lower_args.windows(2).any(|w| {
                matches!(
                    (w[0].as_str(), w[1].as_str()),
                    ("delete", "shadows" | "shadowstorage") | ("resize", "shadowstorage")
                )
            }) =>
        {
            Some(HardlineKind::WindowsDestructive)
        }
        "wmic"
            if lower_args.iter().any(|a| a == "shadowcopy")
                && lower_args.iter().any(|a| a == "delete") =>
        {
            Some(HardlineKind::WindowsDestructive)
        }
        "wbadmin" if lower_args.iter().any(|a| a == "delete") => {
            Some(HardlineKind::WindowsDestructive)
        }
        "bcdedit"
            if lower_args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "/set"
                        | "/delete"
                        | "/deletevalue"
                        | "/import"
                        | "/bootsequence"
                        | "/default"
                        | "/displayorder"
                )
            }) =>
        {
            Some(HardlineKind::WindowsDestructive)
        }
        _ => None,
    }
}

pub(super) fn extract_encoded_ps_payload(args: &[String]) -> Option<String> {
    let idx = args.iter().position(|a| {
        let flag = a
            .trim_start_matches(shell::PARAM_PREFIX)
            .split([':', '='])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        flag.len() < a.len()
            && !flag.is_empty()
            && (flag == "ec" || "encodedcommand".starts_with(&flag))
    })?;
    args.get(idx + 1)
        .and_then(|val| ansi_c::decode_powershell_base64(val))
}

pub(super) fn extract_windows_carrier_payload(exe: &str, args: &[String]) -> Option<String> {
    if matches!(exe, "cmd" | "cmd.exe") {
        for (i, arg) in args.iter().enumerate() {
            if !arg.starts_with('/') {
                break;
            }
            if let Some(pos) = arg
                .as_bytes()
                .windows(2)
                .position(|pair| pair[0] == b'/' && matches!(pair[1], b'c' | b'C' | b'k' | b'K'))
            {
                let mut body = arg[pos + 2..].to_owned();
                if !body.is_empty() {
                    body.push(' ');
                }
                body.push_str(&args[i + 1..].join(" "));
                return (!body.is_empty()).then_some(body);
            }
        }
        return None;
    }
    if matches!(exe, "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe") {
        let mut rest = args;
        while let Some((arg, tail)) = rest.split_first() {
            let low = arg.to_ascii_lowercase();
            let flag = low.trim_start_matches(shell::PARAM_PREFIX);
            if flag.len() == low.len() {
                let joined = rest.join(" ");
                return (!joined.is_empty()).then_some(joined);
            }
            if matches!(flag, "f" | "fi" | "fil" | "file") {
                return None;
            }
            if matches!(
                flag,
                "c" | "co" | "com" | "comm" | "comma" | "comman" | "command"
            ) {
                let joined = tail.join(" ");
                return (!joined.is_empty()).then_some(joined);
            }
            if flag.starts_with("ep:")
                || flag.starts_with("executionpolicy:")
                || matches!(
                    flag,
                    "nop"
                        | "noprofile"
                        | "nol"
                        | "nologo"
                        | "noni"
                        | "noninteractive"
                        | "noe"
                        | "noexit"
                        | "sta"
                        | "mta"
                )
            {
                rest = tail;
            } else if matches!(
                flag,
                "ep" | "executionpolicy"
                    | "w"
                    | "windowstyle"
                    | "inputformat"
                    | "outputformat"
                    | "workingdirectory"
                    | "version"
            ) {
                rest = tail.get(1..)?;
            } else {
                return None;
            }
        }
    }
    None
}
