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

/// Strip an optional `system.` namespace from a lowercase .NET static call
/// (`[system.io.file]::delete` -> `[io.file]::delete`).
pub(super) fn normalize_dotnet_exe(exe: &str) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = exe.strip_prefix("[system.") {
        std::borrow::Cow::Owned(format!("[{rest}"))
    } else {
        std::borrow::Cow::Borrowed(exe)
    }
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
        || (!key.is_empty() && "literalpath".starts_with(key))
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
/// Array operands (`a,b`) yield each element, since a comma never joins one unquoted path.
pub(super) fn ps_target_operands(args: &[String]) -> Vec<&str> {
    ps_raw_operands(args)
        .into_iter()
        .flat_map(ps_array_items)
        .collect()
}

pub(super) fn ps_array_items(word: &str) -> impl Iterator<Item = &str> {
    word.split(',')
        .map(|item| item.trim().trim_matches(['\'', '"']))
        .filter(|item| !item.is_empty())
}

fn ps_raw_operands(args: &[String]) -> Vec<&str> {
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
            i += 1;
            // An array value continues past each trailing comma.
            while args.get(i).is_some_and(|v| v.ends_with(',')) {
                i += 1;
            }
            i += 1;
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

/// Check whether a PowerShell command carries a narrowing `-Include` extension (`-Include *.tmp`).
/// A name such as `-Include Windows` selects a whole protected directory, so it never narrows.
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
            if literal_ext {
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

fn is_whatif_guarded_verb(verb: &str, ps: bool) -> bool {
    const CMDLETS: &[&str] = &[
        "clear-disk", "remove-partition", "initialize-disk", "format-volume",
        "restart-computer", "stop-computer", "remove-item", "remove-ciminstance", "ri",
    ];
    CMDLETS.contains(&verb) || (ps && matches!(verb, "rm" | "rd" | "rmdir"))
}

fn is_other_hardline_verb(verb: &str) -> bool {
    const OTHER: &[&str] = &[
        "format", "format.com", "del", "erase", "mkfs", "dd", "kill", "shutdown",
        "reboot", "halt", "poweroff", "init", "telinit", "systemctl", "diskpart",
        "bcdedit", "vssadmin", "wbadmin", "wmic", "cipher", "robocopy", "reagentc",
        "wevtutil", "diskshadow",
    ];
    OTHER.contains(&verb) || verb.starts_with("mkfs.")
}

struct PsToken {
    text: String,
    quoted: bool,
}

/// Split PowerShell text into statements of quote-aware tokens. Comments are dropped.
/// Tracks PowerShell here-strings (`@'...'@` and `@"..."@`, including attached to named
/// params like `-Exclude:@'\n...\n'@`) and returns `None` for any unterminated quote.
fn ps_statements(raw: &str) -> Option<Vec<Vec<PsToken>>> {
    let mut statements = Vec::new();
    let mut tokens: Vec<PsToken> = Vec::new();
    let mut token: Option<PsToken> = None;
    let mut quote = None;
    let mut here: Option<char> = None;
    let mut comment = false;
    let mut line_start = true;
    let is_nl = |c: char| matches!(c, '\r' | '\n' | '\u{0085}' | '\u{2028}' | '\u{2029}');
    let quote_kind = |c: char| match c {
        '\'' | '\u{2018}'..='\u{201b}' => Some('\''),
        '"' | '\u{201c}'..='\u{201e}' => Some('"'),
        _ => None,
    };
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        let newline = is_nl(c);
        let at_start = line_start;
        line_start = newline;
        if comment && !newline {
            continue;
        }
        comment = false;
        let kind = quote_kind(c);
        if let Some(hq) = here {
            if at_start && kind == Some(hq) && chars.peek() == Some(&'@') {
                here = None;
                chars.next();
            } else if let Some(t) = &mut token {
                t.text.push(c);
            }
            continue;
        }
        if quote.is_some() {
            if quote == Some('"') && c == '`' {
                if let Some(esc) = chars.next() {
                    if let Some(t) = &mut token {
                        t.text.push(c);
                        t.text.push(esc);
                    }
                }
            } else if kind == quote {
                quote = None;
            } else if let Some(t) = &mut token {
                t.text.push(c);
            }
            continue;
        }
        let separator = newline || matches!(c, ';' | '&' | '|');
        if c == '#' {
            comment = true;
        }
        if separator || comment || c.is_whitespace() {
            tokens.extend(token.take());
            if separator && !tokens.is_empty() {
                statements.push(std::mem::take(&mut tokens));
            }
            continue;
        }
        if c == '@' {
            let mut look = chars.clone();
            if let (Some(q), Some(after)) = (look.next().and_then(quote_kind), look.next()) {
                if is_nl(after) {
                    chars.next();
                    let current = token.get_or_insert_with(|| PsToken {
                        text: String::new(),
                        quoted: false,
                    });
                    current.quoted = true;
                    here = Some(q);
                    continue;
                }
            }
        }
        let current = token.get_or_insert_with(|| PsToken {
            text: String::new(),
            quoted: false,
        });
        if kind.is_some() {
            current.quoted = true;
            quote = kind;
        } else {
            current.text.push(c);
        }
    }
    if quote.is_some() || here.is_some() {
        return None;
    }
    tokens.extend(token);
    if !tokens.is_empty() {
        statements.push(tokens);
    }
    Some(statements)
}

/// Verify per raw PowerShell statement that `-WhatIf` genuinely previews every guarded
/// destructive cmdlet and never exempts any other destructive statement in a chained command.
/// Text inside quotes is a value, so a quoted `-WhatIf` previews nothing.
pub(super) fn whatif_preview_is_real(raw_command: &str, ps: bool) -> bool {
    let Some(statements) = ps_statements(raw_command) else {
        return false;
    };
    let mut saw_guarded = false;
    for tokens in &statements {
        let verb = |t: &PsToken| normalize_exe(t.text.trim_matches(['(', ')']));
        if tokens.iter().any(|t| is_other_hardline_verb(&verb(t))) {
            return false;
        }
        let mut guarded = tokens
            .iter()
            .enumerate()
            .filter(|(_, t)| is_whatif_guarded_verb(&verb(t), ps))
            .map(|(i, _)| i);
        let Some(first) = guarded.next() else {
            continue;
        };
        saw_guarded = true;
        if guarded.next().is_some() {
            return false;
        }
        let tail = &tokens[first + 1..];
        if tail
            .iter()
            .any(|t| t.text.to_ascii_lowercase().starts_with("-whatif:"))
        {
            return false;
        }
        let Some(pos) = tail
            .iter()
            .position(|t| !t.quoted && t.text.eq_ignore_ascii_case("-whatif"))
        else {
            return false;
        };
        if tail[..pos]
            .iter()
            .any(|t| !t.quoted && matches!(t.text.as_str(), "--" | "--%"))
        {
            return false;
        }
        if pos > 0 {
            let before = tail[pos - 1].text.as_str();
            if before.ends_with(',')
                || is_ps_non_path_value_flag(before)
                || before
                    .strip_prefix(PS_DASH_PREFIX)
                    .is_some_and(|k| !k.is_empty() && is_ps_path_param(&k.to_ascii_lowercase()))
            {
                return false;
            }
        }
        if tail
            .iter()
            .any(|t| t.text.contains("$(") || t.text.contains('`') || t.text.starts_with('@'))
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
            || path.contains([':', '$', '%', '~', '`', '*', '?'])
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
    let root = path.trim_end_matches('/');
    if root.is_empty() && path.starts_with('/') {
        return true;
    }
    if !root.starts_with(['~', '$', '%', '/']) && !root.contains(":/") {
        return false;
    }
    let tail = super::normalized_tail(root.split_once(":/").map_or(root, |(_, tail)| tail), true);
    let mut parts: Vec<&str> = tail.split('/').filter(|s| !s.is_empty()).collect();
    while parts
        .last()
        .is_some_and(|seg| !seg.starts_with('$') && seg.contains(['*', '?', '[']))
    {
        parts.pop();
    }
    if parts.is_empty() {
        return true;
    }
    let root = parts.join("/");
    matches!(
        root.as_str(),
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
        && is_whatif_guarded_verb(exe, true)
        && !lower_args
            .iter()
            .any(|a| a.starts_with('/') && a.split('/').any(|f| f == "s"))
    {
        return None;
    }
    if matches!(exe, "remove-item" | "ri") {
        let has_rec = args.iter().any(|a| is_ps_recurse_flag(a));
        if has_rec
            && !has_narrowing_ps_include(args)
            && ps_target_operands(args).iter().any(|a| protected_root(a))
        {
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
            && ps_target_operands(args).iter().any(|a| protected_root(a))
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PsOption {
    Encoded,
    Command,
    File,
    Switch,
    Value,
    Unknown,
}

/// Classify one PowerShell host option and return any value attached with `:` or `=`.
/// Returns `None` for a positional argument and for the `-`/`--` option terminators.
pub(super) fn ps_host_option(arg: &str) -> Option<(PsOption, Option<&str>)> {
    let flag = arg.strip_prefix(shell::PARAM_PREFIX)?;
    // The host ignores a second dash.
    let flag = flag.strip_prefix(PS_DASH_PREFIX).unwrap_or(flag);
    let (key, inline) = match flag.split_once([':', '=']) {
        Some((k, v)) => (k, Some(v)),
        None => (flag, None),
    };
    let key = key.to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    let any = |names: &[&str]| names.iter().any(|name| name.starts_with(&key));
    let kind = if any(&["file"]) {
        PsOption::File
    } else if any(&["command", "commandwithargs"]) || key == "cwa" {
        PsOption::Command
    } else if key == "ec" || any(&["encodedcommand"]) {
        PsOption::Encoded
    } else if any(&[
        "noprofile",
        "nologo",
        "noninteractive",
        "noexit",
        "sta",
        "mta",
        "interactive",
        "login",
    ]) {
        PsOption::Switch
    } else if key == "ep"
        || any(&[
            "executionpolicy",
            "windowstyle",
            "inputformat",
            "outputformat",
            "workingdirectory",
            "version",
            "configurationname",
            "configurationfile",
            "custompipename",
            "settingsfile",
            "psconsolefile",
        ])
    {
        PsOption::Value
    } else {
        PsOption::Unknown
    };
    Some((kind, inline))
}

/// Find a PowerShell `-EncodedCommand` / `-ec` / `-enc` host option (inline after `:`/`=`
/// or as the next argument). Host options end at `-Command`, `-File`, `--`, or a positional,
/// and later flags belong to the command being run. Returns `None` if no encoded flag is
/// present, `Some(Some(decoded))` if present and validly decoded, or `Some(None)` if present
/// with a missing/undecodable payload.
pub(super) fn find_encoded_ps_arg(args: &[String]) -> Option<Option<String>> {
    let mut i = 0;
    while let Some((kind, inline)) = args.get(i).and_then(|a| ps_host_option(a)) {
        i += 1;
        match kind {
            PsOption::Command | PsOption::File => return None,
            PsOption::Encoded => {
                let value = match inline {
                    Some(v) => (!v.is_empty()).then_some(v),
                    None => args.get(i).map(String::as_str),
                };
                return Some(value.and_then(ansi_c::decode_powershell_base64));
            }
            PsOption::Switch => {}
            PsOption::Value => i += usize::from(inline.is_none()),
            // The arity is unknown, so step over a possible value and keep looking.
            PsOption::Unknown => {
                i += usize::from(args.get(i).is_some_and(|a| ps_host_option(a).is_none()));
            }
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
    Command(Option<&'a str>, &'a [String]),
    File(Option<&'a str>, &'a [String]),
    Encoded,
}
pub(super) fn ps_invocation(mut rest: &[String]) -> super::Checked<PsInvocation<'_>> {
    use super::Failure::Invalid;
    while let Some((arg, tail)) = rest.split_first() {
        if !arg.starts_with(shell::PARAM_PREFIX) {
            return Ok(PsInvocation::Command(None, rest));
        }
        let (kind, inline) = ps_host_option(arg).ok_or(Invalid)?;
        rest = match kind {
            PsOption::File => {
                return Ok(PsInvocation::File(inline.filter(|s| !s.is_empty()), tail));
            }
            PsOption::Command => {
                return Ok(PsInvocation::Command(
                    inline.filter(|s| !s.is_empty()),
                    tail,
                ));
            }
            PsOption::Encoded => return Ok(PsInvocation::Encoded),
            PsOption::Switch => tail,
            PsOption::Value if inline.is_some() => tail,
            PsOption::Value => tail.get(1..).ok_or(Invalid)?,
            PsOption::Unknown => return Err(Invalid),
        };
    }
    Err(Invalid)
}
