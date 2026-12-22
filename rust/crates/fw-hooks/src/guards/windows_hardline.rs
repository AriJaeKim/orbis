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

fn switch(arg: &str, name: &str, min: usize) -> bool {
    let Some(flag) = arg.strip_prefix(shell::PARAM_PREFIX) else {
        return false;
    };
    let (key, value) = flag.split_once(':').unwrap_or((flag, ""));
    key.len() >= min
        && name.starts_with(&key.to_ascii_lowercase())
        && !value.eq_ignore_ascii_case("$false")
}
pub(super) fn is_ps_recurse_flag(arg: &str) -> bool {
    switch(arg, "recurse", 1)
}
pub(super) fn is_ps_force_flag(arg: &str) -> bool {
    switch(arg, "force", 2)
}

const PS_DASH_PREFIX: [char; 4] = ['-', '\u{2013}', '\u{2014}', '\u{2015}'];

/// Split a PowerShell `-Param:Value` token into `(lowercase_param, unquoted_value)`.
pub(super) fn ps_param_value(arg: &str) -> Option<(String, &str)> {
    let stripped = arg.strip_prefix(PS_DASH_PREFIX)?;
    let (key, val) = stripped.split_once(':')?;
    if !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Some((key.to_ascii_lowercase(), val.trim_matches(['\'', '"'])))
    } else {
        None
    }
}

pub(super) fn is_ps_path_param(key: &str) -> bool {
    key == "lp"
        || "path".starts_with(key)
        || (key.len() >= 3 && "literalpath".starts_with(key))
        || (key.len() >= 3 && "pspath".starts_with(key))
        || (key.len() >= 3 && "destination".starts_with(key))
        || (key.len() >= 4 && "filepath".starts_with(key))
}

fn is_ps_non_path_value_flag(arg: &str) -> bool {
    let Some(stripped) = arg.strip_prefix(PS_DASH_PREFIX) else {
        return false;
    };
    if stripped.contains(':') || stripped.is_empty() {
        return false;
    }
    let key = stripped.to_ascii_lowercase();
    matches!(key.as_str(), "ea" | "wa" | "ia" | "ov" | "ev" | "pv")
        || (key.len() >= 3
            && [
                "exclude",
                "include",
                "filter",
                "stream",
                "credential",
                "erroraction",
                "warningaction",
                "informationaction",
                "outvariable",
                "errorvariable",
                "pipelinevariable",
            ]
            .iter()
            .any(|name| name.starts_with(&key)))
}

fn is_cmd_slash_switch(arg: &str) -> bool {
    arg.starts_with('/')
        && arg.len() >= 2
        && arg[1..]
            .split('/')
            .all(|seg| seg.len() == 1 && seg.as_bytes()[0].is_ascii_alphabetic())
}

/// Extract target path operands from PowerShell/cmd delete commands, unwrapping `-Path:val` /
/// `-LiteralPath:val` and skipping values belonging to non-path flags like `-Exclude x`.
pub(super) fn ps_target_operands(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if let Some((key, val)) = ps_param_value(arg) {
            if is_ps_path_param(&key) && !val.is_empty() {
                out.push(val);
            }
            i += 1;
            continue;
        }
        if is_ps_non_path_value_flag(arg) {
            i += 2;
            continue;
        }
        if let Some(stripped) = arg.strip_prefix(PS_DASH_PREFIX) {
            let key = stripped.to_ascii_lowercase();
            if !key.is_empty() && is_ps_path_param(&key) {
                if let Some(next) = args.get(i + 1) {
                    out.push(next.as_str());
                }
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if is_cmd_slash_switch(arg) {
            i += 1;
            continue;
        }
        out.push(arg);
        i += 1;
    }
    out
}

/// Check whether a PowerShell command carries a literal narrowing `-Include` (e.g. `-Include *.tmp`
/// or a concrete filename without wildcards/character classes).
pub(super) fn has_narrowing_ps_include(args: &[String]) -> bool {
    if args
        .iter()
        .any(|a| a.eq_ignore_ascii_case("/s") || a == "--")
    {
        return false;
    }
    for (i, arg) in args.iter().enumerate() {
        let Some(stripped) = arg.strip_prefix(PS_DASH_PREFIX) else {
            continue;
        };
        let lower = stripped.to_ascii_lowercase();
        let (key, attached) = match lower.split_once(':') {
            Some((k, v)) => (k, Some(v)),
            None => (lower.as_str(), None),
        };
        if key.len() < 3 || !"include".starts_with(key) {
            continue;
        }
        let val = match attached {
            Some(v) => Some(v.trim_matches(['\'', '"'])),
            None => args.get(i + 1).map(|s| s.trim_matches(['\'', '"'])),
        };
        if let Some(v) = val {
            if v.is_empty() || v.contains([',', '$', '`', ';', '&', '|', '(', ')', '[', ']', '?']) {
                continue;
            }
            let literal_ext = v.strip_prefix("*.").is_some_and(|ext| {
                !ext.is_empty()
                    && ext
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            });
            let literal_name =
                !v.contains('*') && v.bytes().any(|b| b.is_ascii_alphanumeric());
            if literal_ext || literal_name {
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
            | "remove-partition"
            | "initialize-disk"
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
        if pos > 0
            && (tail[pos - 1].ends_with(',')
                || is_ps_non_path_value_flag(tail[pos - 1])
                || tail[pos - 1]
                    .strip_prefix(PS_DASH_PREFIX)
                    .is_some_and(|k| !k.is_empty() && is_ps_path_param(&k.to_ascii_lowercase())))
        {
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
    for raw in ps_target_operands(args) {
        let path = raw
            .trim_matches(['\'', '"'])
            .replace('\\', "/")
            .to_ascii_lowercase();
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

/// Normalize MSYS (`/c/...`), WSL (`/mnt/c/...`), Cygwin (`/cygdrive/c/...`), and
/// PowerShell `-Path:...` forms into a canonical lowercase slash-separated path.
pub(super) fn normalize_windows_path(arg: &str) -> String {
    let unwrapped = match ps_param_value(arg) {
        Some((key, val)) if is_ps_path_param(&key) => val,
        _ => arg,
    };
    let path = unwrapped
        .trim_matches(['\'', '"'])
        .replace('\\', "/")
        .to_ascii_lowercase();
    let stripped = path
        .strip_prefix("//?/")
        .or_else(|| path.strip_prefix("//./"))
        .unwrap_or(&path);
    for prefix in ["/mnt/", "/cygdrive/", "/"] {
        if let Some(rest) = stripped.strip_prefix(prefix) {
            let b = rest.as_bytes();
            if b.first().is_some_and(u8::is_ascii_alphabetic)
                && (b.len() == 1 && prefix != "/" || b.get(1) == Some(&b'/'))
            {
                let drive = b[0] as char;
                let tail = rest.get(2..).unwrap_or("");
                return format!("{drive}:/{tail}");
            }
        }
    }
    stripped.to_owned()
}

pub(super) fn protected_root(arg: &str) -> bool {
    let path = normalize_windows_path(arg);
    if is_drive_root(&path) {
        return true;
    }
    let root = path.trim_end_matches(['/', '*']);
    if root.is_empty() && path.starts_with('/') {
        return true;
    }
    if !root.starts_with(['~', '$', '%', '/']) && !root.contains(":/") {
        return false;
    }
    let root = super::normalized_tail(root.split_once(":/").map_or(root, |(_, tail)| tail), true);
    let root = root.as_str();
    matches!(
        root,
        "~" | "$home"
            | "$env:userprofile"
            | "%userprofile%"
            | "%systemroot%"
            | "$env:systemroot"
            | "windows"
            | "programdata"
            | "$userprofile"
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
    if whatif_ok
        && is_whatif_guarded_verb(exe)
        && !lower_args
            .iter()
            .any(|a| a.starts_with('/') && a.split('/').any(|f| f == "s"))
    {
        return None;
    }
    if matches!(exe, "remove-item" | "ri") {
        let has_rec = args.iter().any(|a| is_ps_recurse_flag(a));
        let has_force = args.iter().any(|a| is_ps_force_flag(a));
        if has_rec
            && !has_narrowing_ps_include(args)
            && ps_target_operands(args)
                .iter()
                .any(|a| protected_root(a))
        {
            return Some(HardlineKind::WindowsDestructive);
        }
        if has_rec && has_force && !relative_targets(args) {
            return Some(HardlineKind::WindowsDestructive);
        }
        return None;
    }
    if matches!(exe, "rd" | "rmdir" | "del" | "erase") {
        let has_slash_s = lower_args
            .iter()
            .any(|a| a.starts_with('/') && a.split('/').any(|f| f == "s"));
        let has_slash_q = lower_args
            .iter()
            .any(|a| a.starts_with('/') && a.split('/').any(|f| f == "q"));
        let has_slash_f = lower_args
            .iter()
            .any(|a| a.starts_with('/') && a.split('/').any(|f| f == "f"));
        let has_rec = has_slash_s || args.iter().any(|a| is_ps_recurse_flag(a));
        let has_force = args.iter().any(|a| is_ps_force_flag(a));
        if has_rec
            && !has_narrowing_ps_include(args)
            && ps_target_operands(args)
                .iter()
                .any(|a| protected_root(a))
        {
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
        "remove-partition" | "initialize-disk" | "format-volume" | "diskpart" => {
            Some(HardlineKind::WindowsDestructive)
        }
        "diskshadow" | "robocopy" | "reagentc" | "wevtutil"
            if lower_args.iter().any(|a| {
                matches!(
                    (exe, a.as_str()),
                    ("diskshadow", "/s")
                        | ("robocopy", "/mir" | "/purge")
                        | ("reagentc", "/disable")
                        | ("wevtutil", "cl" | "clear-log")
                )
            }) =>
        {
            Some(HardlineKind::WindowsDestructive)
        }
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
            if lower_args
                .iter()
                .any(|a| matches!(a.as_str(), "shadowcopy" | "win32_shadowcopy"))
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

/// Inspect args for a PowerShell `-EncodedCommand` / `-ec` / `-enc` flag (inline after `:`/`=`
/// or as the next argument). Returns `None` if no encoded flag is present, `Some(Some(decoded))`
/// if present and validly decoded, or `Some(None)` if present with a missing/undecodable payload.
pub(super) fn find_encoded_ps_arg(args: &[String]) -> Option<Option<String>> {
    for (i, a) in args.iter().enumerate() {
        let Some(stripped) = a.strip_prefix(shell::PARAM_PREFIX) else {
            continue;
        };
        let (key, inline) = match stripped.split_once([':', '=']) {
            Some((k, v)) => (k, Some(v)),
            None => (stripped, None),
        };
        let flag = key.to_ascii_lowercase();
        if !flag.is_empty() && (flag == "ec" || "encodedcommand".starts_with(&flag)) {
            let raw_val = match inline {
                Some(v) if !v.is_empty() => Some(v),
                Some(_) => None,
                None => args.get(i + 1).map(String::as_str),
            };
            return Some(raw_val.and_then(ansi_c::decode_powershell_base64));
        }
    }
    None
}

pub(super) fn extract_encoded_ps_payload(args: &[String]) -> Option<String> {
    find_encoded_ps_arg(args).flatten()
}

pub(super) fn extract_windows_carrier_payload(exe: &str, args: &[String]) -> Option<String> {
    if matches!(exe, "cmd" | "cmd.exe") {
        for (i, arg) in args.iter().enumerate() {
            if !arg.starts_with('/') {
                break;
            }
            if let Some(pos) = arg.as_bytes().windows(2).position(|pair| {
                pair[0] == b'/' && matches!(pair[1], b'c' | b'C' | b'k' | b'K' | b'r' | b'R')
            }) {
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
    None
}

pub(super) enum PsInvocation<'a> {
    Command(&'a [String]),
    File(&'a [String]),
    Encoded,
}
pub(super) fn ps_invocation(mut rest: &[String]) -> super::Checked<PsInvocation<'_>> {
    use super::Failure::Invalid;
    while let Some((arg, tail)) = rest.split_first() {
        let Some(flag) = arg.strip_prefix(shell::PARAM_PREFIX) else {
            return Ok(PsInvocation::Command(rest));
        };
        let low = flag.to_ascii_lowercase();
        let key = low.split([':', '=']).next().ok_or(Invalid)?;
        if key.is_empty() {
            return Err(Invalid);
        }
        if "file".starts_with(key) {
            return Ok(PsInvocation::File(tail));
        }
        if "command".starts_with(key) || key == "cwa" || key == "commandwithargs" {
            return Ok(PsInvocation::Command(tail));
        }
        if key == "ec" || "encodedcommand".starts_with(key) {
            return Ok(PsInvocation::Encoded);
        }
        if [
            "noprofile",
            "nologo",
            "noninteractive",
            "noexit",
            "sta",
            "mta",
        ]
        .iter()
        .any(|s| s.starts_with(key))
        {
            rest = tail;
        } else if key == "ep"
            || [
                "executionpolicy",
                "windowstyle",
                "inputformat",
                "outputformat",
                "workingdirectory",
                "version",
            ]
            .iter()
            .any(|s| s.starts_with(key))
        {
            rest = if key.len() == low.len() {
                tail.get(1..).ok_or(Invalid)?
            } else {
                tail
            };
        } else {
            return Err(Invalid);
        }
    }
    Err(Invalid)
}
