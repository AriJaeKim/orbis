//! Deobfuscated POSIX & Windows/PowerShell hardline command guard orchestration
//! and budgeted fail-closed fallback.
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/floors.py`, `approval/detection/wrappers.py`, and `approval/detection/patterns.py`.
#![forbid(unsafe_code)]

use super::{
    ansi_c, command_context as context, deobfuscate, fetch_exec, heredoc, protected_branches,
    windows_hardline, Failure,
};
use regex::Regex;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HardlineKind {
    Destructive,
    WindowsDestructive,
    FetchExec,
}

impl HardlineKind {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Destructive => "hardline-destructive",
            Self::WindowsDestructive => "hardline-windows",
            Self::FetchExec => "hardline-fetch-exec",
        }
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Destructive => "Blocked hardline destructive shell command.",
            Self::WindowsDestructive => "Blocked destructive Windows/PowerShell command.",
            Self::FetchExec => "Blocked remote fetch-and-execute command.",
        }
    }
}

const SHELL_CARRIERS: &[&str] = &[
    "iex",
    "invoke-expression",
    "trap",
    "script",
    "watch",
    "tmux",
    "fish",
    "ash",
    "csh",
    "tcsh",
    "start-process",
    "saps",
    "forfiles",
    "sh",
    "bash",
    "zsh",
    "ksh",
    "dash",
    "eval",
    "source",
    ".",
    "su",
    "runuser",
    "pwsh",
    "powershell",
    "cmd",
    "wsl",
];

const WRAPPERS: &[&str] = &[
    "sudo",
    "doas",
    "env",
    "exec",
    "nohup",
    "setsid",
    "time",
    "command",
    "builtin",
    "nice",
    "ionice",
    "stdbuf",
    "timeout",
    "xargs",
    "prlimit",
    "flock",
    "unbuffer",
    "screen",
    "busybox",
    "toybox",
    "start",
    "wsl",
    "pkexec",
    "winpty",
    "chroot",
    "nsenter",
    "systemd-run",
    "taskset",
    "strace",
    "chrt",
    "unshare",
    "runuser",
];

pub(super) fn is_wrapper(exe: &str) -> bool {
    WRAPPERS.contains(&exe)
}
pub(super) fn is_env_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(k, _)| {
        let k = k.trim_end_matches('+').split('[').next().unwrap_or("");
        !k.is_empty()
            && (k.as_bytes()[0].is_ascii_alphabetic() || k.as_bytes()[0] == b'_')
            && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

pub(super) fn peel_wrappers(mut parts: &[String]) -> Option<(&str, &[String])> {
    while let Some((program, rest)) = parts.split_first() {
        if program == ">" {
            parts = rest.get(1..)?;
            continue;
        }
        let lower = program.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "!" | "coproc"
        ) || is_env_assignment(program)
        {
            parts = rest;
            continue;
        }
        let exe = windows_hardline::normalize_exe(program);
        if matches!(exe.as_str(), "busybox" | "toybox") {
            if rest.first().is_some_and(|a| a.starts_with('-')) {
                return None;
            }
            parts = rest;
            continue;
        }
        if !is_wrapper(&exe) {
            return Some((program.as_str(), rest));
        }
        if exe == "env"
            && rest.iter().take_while(|a| a.starts_with('-')).any(|f| {
                (!f.starts_with("--") && f.contains('S')) || f.starts_with("--split-string")
            })
        {
            return Some((program.as_str(), rest));
        }
        if exe == "runuser" && protected_branches::is_runuser_carrier(rest) {
            return Some((program.as_str(), rest));
        }
        let next = match protected_branches::wrapper_args(&exe, rest) {
            Ok(next) => next,
            Err(_) => protected_branches::fallback_wrapper_tail(&exe, rest),
        };
        // A lookup option is meaningful only while parsing options, never
        // as a prompt value or after the option terminator.
        parts = next;
        if exe == "sudo" && parts.first().is_some_and(|a| a == "-l") {
            parts = &parts[1..];
        }
    }
    None
}

fn check_simple_command(program: &str, args: &[String], whatif_ok: bool) -> Option<HardlineKind> {
    let exe = windows_hardline::normalize_exe(program);
    if context::destructive(&exe, args) {
        return Some(HardlineKind::Destructive);
    }
    let lower_args: Vec<String> = args.iter().map(|a| a.to_ascii_lowercase()).collect();

    if exe == "rm" {
        let (mut has_rec, mut has_ps_force, mut end_opts) = (false, false, false);
        let mut operands = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            if !end_opts && a == "--" {
                end_opts = true;
                i += 1;
                continue;
            }
            if !end_opts {
                if let Some((key, val)) = windows_hardline::ps_param_value(a) {
                    if windows_hardline::is_ps_path_param(&key) && !val.is_empty() {
                        operands.push(val);
                    }
                    if windows_hardline::is_ps_recurse_flag(a) {
                        has_rec = true;
                    }
                    if windows_hardline::is_ps_force_flag(a) {
                        has_ps_force = true;
                    }
                    i += 1;
                    continue;
                }
            }
            if !end_opts && a.starts_with('-') && a.len() > 1 {
                let low = a.to_ascii_lowercase();
                let posix_rec = !low.starts_with("--")
                    && low[1..].contains('r')
                    && low[1..]
                        .bytes()
                        .all(|b| matches!(b, b'r' | b'f' | b'i' | b'd' | b'v' | b'p' | b'w' | b'x'));
                if (low.starts_with("--r") && "--recursive".starts_with(&low))
                    || posix_rec
                    || windows_hardline::is_ps_recurse_flag(&low)
                {
                    has_rec = true;
                }
                if windows_hardline::is_ps_force_flag(&low) {
                    has_ps_force = true;
                }
                if matches!(
                    low.as_str(),
                    "-exclude" | "-include" | "-filter" | "-exc" | "-inc" | "-fil"
                ) {
                    i += 2;
                    continue;
                }
                if matches!(low.as_str(), "-path" | "-literalpath" | "-lp") {
                    if let Some(next) = args.get(i + 1) {
                        operands.push(next.as_str());
                    }
                    i += 2;
                    continue;
                }
            } else {
                operands.push(a.as_str());
            }
            i += 1;
        }
        if has_rec {
            let narrowed = windows_hardline::has_narrowing_ps_include(args);
            for op in &operands {
                if (context::protected_path(op)
                    && !(windows_hardline::is_drive_root(op) && narrowed))
                    || op == &"$"
                    || op.contains("$(")
                    || op.contains('`')
                {
                    return Some(HardlineKind::Destructive);
                }
            }
            if has_ps_force && !whatif_ok && !windows_hardline::relative_targets(args) {
                return Some(HardlineKind::WindowsDestructive);
            }
        }
        return None;
    }

    if let Some(kind) = windows_hardline::check_windows_command(&exe, args, &lower_args, whatif_ok)
    {
        return Some(kind);
    }

    match exe.as_str() {
        s if s == "mkfs" || s.starts_with("mkfs.") => Some(HardlineKind::Destructive),
        "shutdown" => {
            let is_cancel = lower_args
                .iter()
                .any(|a| matches!(a.as_str(), "/a" | "-a" | "-c" | "--cancel"))
                && !lower_args.iter().any(|a| {
                    matches!(
                        a.as_str(),
                        "/s" | "/r"
                            | "/p"
                            | "/h"
                            | "/g"
                            | "-r"
                            | "-h"
                            | "-p"
                            | "--reboot"
                            | "--halt"
                            | "--poweroff"
                    )
                });
            (!is_cancel).then_some(HardlineKind::Destructive)
        }
        "reboot" | "halt" | "poweroff" => Some(HardlineKind::Destructive),
        "init" | "telinit" => lower_args
            .first()
            .is_some_and(|a| matches!(a.as_str(), "0" | "6"))
            .then_some(HardlineKind::Destructive),
        _ => None,
    }
}

fn positionless_hardline_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)>\s*/dev/(?:sd|nvme|hd|mmcblk|vd|xvd)[a-z0-9]*\b",
            r"|:\(\)\s*\{\s*:\s*\|\s*:\s*&\s*\}\s*;\s*:"
        ))
        .unwrap()
    })
}

fn extract_env_split_payload(args: &[String]) -> Option<String> {
    for (i, arg) in args.iter().enumerate() {
        if let Some(rest) = arg.strip_prefix("--split-string=") {
            return Some(rest.to_owned());
        }
        if arg.starts_with('-') && !arg.starts_with("--") {
            if let Some((_, body)) = arg.split_once('S') {
                return if body.is_empty() {
                    args.get(i + 1).cloned()
                } else {
                    Some(body.to_owned())
                };
            }
        }
        if arg == "--split-string" {
            return args.get(i + 1).cloned();
        }
    }
    None
}

fn extract_carrier_payload(exe: &str, args: &[String]) -> Option<String> {
    if let Some(win) = windows_hardline::extract_windows_carrier_payload(exe, args) {
        return Some(win);
    }
    protected_branches::shell_command(exe, args)
        .ok()
        .filter(|s| !s.is_empty())
}

fn tokenize_for_hardline(text: &str, ps: bool) -> Result<Vec<Vec<String>>, Failure> {
    static HOME_BRACE_RE: OnceLock<Regex> = OnceLock::new();
    let home_re = HOME_BRACE_RE.get_or_init(|| Regex::new(r"(?i)\$\{home\}").unwrap());
    let folded_home = home_re.replace_all(text, regex::NoExpand("$HOME"));
    let normalized_breaks = folded_home.replace(['\r', '\u{0085}', '\u{2028}', '\u{2029}'], "\n");
    super::shell::split_lenient(&normalized_breaks, ps)
}

/// Full budgeted hardline, Windows/PowerShell destructive, and fetch-exec inspection.
pub(super) fn inspect_hardline(
    raw_command: &str,
    powershell: bool,
    cwd: Option<&str>,
) -> Result<Option<HardlineKind>, Failure> {
    if raw_command.len() > deobfuscate::MAX_DEOBF_BYTES {
        return Err(Failure::ParserBudgetExceeded);
    }
    let mut budget = deobfuscate::ScanBudget::default();
    deobfuscate::check_substitution_depth(raw_command, &mut budget)?;

    let whatif_ok = raw_command.to_ascii_lowercase().contains("whatif")
        && windows_hardline::whatif_preview_is_real(raw_command);

    let mut queue = vec![(raw_command.to_owned(), 0usize, powershell, whatif_ok)];
    while let Some((current, depth, is_ps, stmt_whatif_ok)) = queue.pop() {
        if depth > 4 {
            return Err(Failure::ParserBudgetExceeded);
        }
        let mixed_preview = !stmt_whatif_ok && current.to_ascii_lowercase().contains("-whatif");
        let heredoc_masked = heredoc::mask_inert_heredoc_bodies(&current)?;
        let (bodies, _) = super::command_policy::stdin_commands(&heredoc_masked);
        for literal in bodies {
            queue.push((literal, depth + 1, is_ps, false));
        }
        let expanded = ansi_c::expand_ansi_c_quotes(&heredoc_masked, &mut budget)?;
        let newline_masked = deobfuscate::mask_quoted_newlines(&expanded, &mut budget)?;
        let normalized = deobfuscate::normalize_for_detection(&newline_masked, &mut budget)?;
        let unquoted = deobfuscate::unquote_simple_words(&normalized, &mut budget)?;
        let mut substitutions = Vec::new();
        let original = deobfuscate::mask_quoted_prose(&expanded, &mut budget, &mut Vec::new())?;
        if positionless_hardline_re().is_match(&original) || context::fork_loop(&original) {
            return Ok(Some(HardlineKind::Destructive));
        }
        if fetch_exec::detect_fetch_exec(&original) || fetch_exec::has_fetch_chain(&expanded) {
            return Ok(Some(HardlineKind::FetchExec));
        }
        let fetch_surface =
            deobfuscate::mask_quoted_prose(&unquoted, &mut budget, &mut substitutions)?;
        for range in substitutions {
            queue.push((unquoted[range].to_owned(), depth + 1, is_ps, false));
        }
        // Keep prose masked globally. Only actual command-position carriers
        // below can reintroduce their arguments as executable text.
        if positionless_hardline_re().is_match(&fetch_surface) {
            return Ok(Some(HardlineKind::Destructive));
        }
        if fetch_exec::detect_fetch_exec(&fetch_surface) {
            return Ok(Some(HardlineKind::FetchExec));
        }

        let mut seen_variants = Vec::new();
        // Inspect the outer invocation as well as each command substitution.
        static SUBST: OnceLock<Regex> = OnceLock::new();
        if expanded.contains("$(") {
            seen_variants.push(
                SUBST
                    .get_or_init(|| Regex::new(r"\$\([^()]*\)").unwrap())
                    .replace_all(&expanded, regex::NoExpand("$"))
                    .into_owned(),
            );
        }
        let mut payloads = std::collections::HashSet::new();
        let windows = context::windows_variant(&expanded);
        let windows = windows
            .replace("$env:ComSpec", "cmd")
            .replace("$env:comspec", "cmd");
        static GLUED: OnceLock<Regex> = OnceLock::new();
        let windows = GLUED
            .get_or_init(|| Regex::new(r"(?i)\b(rd|rmdir|del|erase)/([sqf])\b").unwrap())
            .replace_all(&windows, "$1 /$2")
            .into_owned();
        if windows != unquoted
            && fetch_exec::detect_fetch_exec(&fetch_surface.replace(['`', '^'], ""))
        {
            return Ok(Some(HardlineKind::FetchExec));
        }
        for variant in [expanded, unquoted, normalized, newline_masked, windows] {
            if !seen_variants.contains(&variant) {
                seen_variants.push(variant);
            }
        }
        for variant in &seen_variants {
            let mut dir = cwd.map(str::to_owned);
            let mut vars = std::collections::HashMap::new();
            let mut scriptblock = false;
            let mut directory_delete = false;
            for raw_words in tokenize_for_hardline(variant, is_ps)? {
                if directory_delete
                    && raw_words
                        .iter()
                        .any(|w| w.to_ascii_lowercase().contains("$true"))
                {
                    return Ok(Some(HardlineKind::WindowsDestructive));
                }
                if scriptblock {
                    queue.push((raw_words.join(" "), depth + 1, true, false));
                    scriptblock = false;
                }
                let mut words = context::expand(&raw_words)?;
                if words
                    .windows(2)
                    .any(|w| w[0] == ">" && context::device(&w[1]))
                {
                    return Ok(Some(HardlineKind::Destructive));
                }
                if words.len() == 1 && is_env_assignment(&words[0]) {
                    if let Some((k, v)) = words[0].split_once('=') {
                        vars.insert(format!("${k}"), v.to_owned());
                    }
                } else if words.len() == 1 && words[0].starts_with('$') {
                    if let Some((k, v)) = words[0].split_once('=') {
                        let name = k.trim_start_matches('$');
                        if !name.is_empty()
                            && name
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        {
                            vars.insert(k.to_ascii_lowercase(), v.trim_matches(['\'', '"']).to_owned());
                        }
                    }
                } else if words.len() == 3 && words[1] == "=" && words[0].starts_with('$') {
                    let name = words[0].trim_start_matches('$');
                    if !name.is_empty()
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    {
                        vars.insert(
                            words[0].to_ascii_lowercase(),
                            words[2].trim_matches(['\'', '"']).to_owned(),
                        );
                    }
                }
                for w in &mut words {
                    if let Some(v) = vars
                        .get(w.as_str())
                        .or_else(|| vars.get(&w.to_ascii_lowercase()))
                    {
                        budget.spend_expansion(v.len())?;
                        w.clone_from(v);
                    }
                }
                let words = words.as_slice();
                let Some((program, args)) = peel_wrappers(words) else {
                    continue;
                };
                let exe = windows_hardline::normalize_exe(program);
                if matches!(exe.as_str(), "cd" | "pushd" | "set-location") {
                    let target = args.iter().rfind(|a| !a.starts_with('-'));
                    dir = Some(target.cloned().unwrap_or_else(|| "~".to_owned()));
                }
                let local = words
                    .iter()
                    .find_map(|w| w.strip_prefix("--chdir="))
                    .or(dir.as_deref());
                let scoped = context::scope_args(&exe, args, local);
                let preview =
                    stmt_whatif_ok && args.iter().any(|a| a.eq_ignore_ascii_case("-whatif"));
                if let Some(kind) = check_simple_command(program, &scoped, preview) {
                    return Ok(Some(kind));
                }
                let Ok(embedded) = context::embedded(&exe, args) else {
                    return Ok(Some(HardlineKind::Destructive));
                };
                for inner in embedded {
                    queue.push((inner, depth + 1, false, false));
                }
                if exe == "[scriptblock]::create" {
                    scriptblock = true;
                    continue;
                }
                directory_delete = exe == "[io.directory]::delete";
                if mixed_preview
                    && matches!(exe.as_str(), "remove-item" | "ri" | "rd" | "rmdir")
                    && args.iter().any(|a| windows_hardline::is_ps_recurse_flag(a))
                    && args.iter().any(|a| windows_hardline::is_ps_force_flag(a))
                {
                    return Ok(Some(HardlineKind::WindowsDestructive));
                }
                if matches!(exe.as_str(), "pwsh" | "powershell") {
                    if let Some(decoded) = windows_hardline::extract_encoded_ps_payload(args) {
                        let inner_whatif = decoded.to_ascii_lowercase().contains("whatif")
                            && windows_hardline::whatif_preview_is_real(&decoded);
                        queue.push((decoded, depth + 1, true, inner_whatif));
                    }
                }
                if exe == "env" {
                    if let Some(payload) = extract_env_split_payload(args) {
                        queue.push((payload, depth + 1, false, false));
                    }
                }
                if fetch_exec::inline_fetch_exec(&exe, args) {
                    return Ok(Some(HardlineKind::FetchExec));
                }
                if SHELL_CARRIERS.contains(&exe.as_str()) {
                    if let Some(inner) = extract_carrier_payload(&exe, args) {
                        if inner != current && payloads.insert(inner.clone()) {
                            let inner_ps = matches!(exe.as_str(), "pwsh" | "powershell") || is_ps;
                            let inner_whatif = inner.to_ascii_lowercase().contains("whatif")
                                && windows_hardline::whatif_preview_is_real(&inner);
                            queue.push((inner, depth + 1, inner_ps, inner_whatif));
                        }
                    }
                }
            }
        }
    }
    Ok(None)
}

/// Bounded linear fallback run ONLY when the primary lexer/deobfuscator hits `ParserBudgetExceeded`,
/// checking full statements up to the fallback ceiling, then deferring to review.
pub(super) fn fallback_inspect(raw_command: &str) -> Option<HardlineKind> {
    // A partial window cannot establish quote or heredoc context. Beyond this
    // second, fixed ceiling the caller requests review without guessing a deny.
    const MAX_FALLBACK_BYTES: usize = 4 * deobfuscate::MAX_DEOBF_BYTES;
    if raw_command.len() > MAX_FALLBACK_BYTES {
        return None;
    }
    let masked = heredoc::mask_inert_heredoc_bodies(raw_command).ok()?;
    let mut budget = deobfuscate::ScanBudget::for_fallback(MAX_FALLBACK_BYTES);
    let visible = deobfuscate::mask_quoted_prose(&masked, &mut budget, &mut Vec::new()).ok()?;
    let norm = deobfuscate::normalize_for_detection(&visible, &mut budget).ok()?;

    // Reuse normal option and path handling for short statements surrounded
    // by large amounts of whitespace. Keep the bounded patterns below for
    // statements that still exceed lexer limits.
    for statement in norm.split([';', '\n', '|', '&']) {
        let trimmed = statement.trim();
        if trimmed.is_empty() || trimmed.len() > deobfuscate::MAX_DEOBF_BYTES {
            continue;
        }
        if let Ok(commands) = tokenize_for_hardline(trimmed, false) {
            for words in commands {
                if let Some((program, args)) = peel_wrappers(&words) {
                    if let Some(kind) = check_simple_command(program, args, false) {
                        return Some(kind);
                    }
                }
            }
        }
    }
    static FALLBACK_POSIX_RE: OnceLock<Regex> = OnceLock::new();
    static FALLBACK_WIN_RE: OnceLock<Regex> = OnceLock::new();
    let posix_re = FALLBACK_POSIX_RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)(?:^|[\s;&|(`])(?:",
            r"rm(?:\.exe)?\s+(?:-\S+\s+)*",
            r#"["']?(?:/(?:\.\.?/)*\**|/etc\b|/usr\b|/var\b|/bin\b|/sbin\b|/boot\b|/lib\b|~/?\*?|\$\{?home\}?/?\*?|[a-z]:[/\\]\*?)(?:[\s"'`;&|)]|$)"#,
            r"|mkfs(?:\.[a-z0-9]+)?\b",
            r"|dd\b[^\n]*\bof=/dev/(?:sd|nvme|hd|mmcblk|vd|xvd)",
            r"|shutdown\b|reboot\b|halt\b|poweroff\b",
            r"|kill\s+(?:-\S+\s+)*-1\b|(?:tel)?init\s+[06]\b|systemctl\s+(?:poweroff|halt|reboot|kexec)\b",
            r")"
        ))
        .unwrap()
    });
    let win_re = FALLBACK_WIN_RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)(?:^|[\s;&|(`])(?:",
            r"format-volume\b|clear-disk\b|diskpart\b|(?:stop|restart)-computer\b",
            r"|format(?:\.com)?\s+[a-z]:|cipher\s+/w\b|wbadmin\s+delete\b",
            r"|wmic\s+shadowcopy\s+delete\b|vssadmin\s+(?:delete|resize)\b",
            r"|bcdedit\s+/(?:set|delete|deletevalue|import|bootsequence|default|displayorder)\b",
            r"|(?:remove-item|ri)\b[^\n;&|]*-r[a-z]*[^\n;&|]*-fo[a-z]*",
            r"|(?:rd|rmdir)\b[^\n;&|]*/s\b[^\n;&|]*/q\b",
            r"|(?:del|erase)\b[^\n;&|]*/s\b",
            r")"
        ))
        .unwrap()
    });

    if positionless_hardline_re().is_match(&norm) || posix_re.is_match(&norm) {
        return Some(HardlineKind::Destructive);
    }
    if win_re.is_match(&norm) {
        return Some(HardlineKind::WindowsDestructive);
    }
    if fetch_exec::detect_fetch_exec(&norm) {
        return Some(HardlineKind::FetchExec);
    }
    None
}
