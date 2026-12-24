//! Deobfuscated POSIX & Windows/PowerShell hardline command guard orchestration
//! and budgeted fail-closed fallback.
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/floors.py`, `approval/detection/wrappers.py`, and `approval/detection/patterns.py`.
#![forbid(unsafe_code)]

use super::{
    ansi_c, command_context as context, deobfuscate, directories, fetch_exec, fetch_subst, heredoc,
    lex_words, ps_parens, ps_text, redirects, start_process, text_readings, windows_hardline,
    wrappers::{
        extract_env_split_payload, is_env_assignment, may_expand_to_nothing, peel_wrappers,
        wrapper_dir,
    },
    Failure,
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

pub(super) const SHELL_CARRIERS: &[&str] = &[
    "iex",
    "invoke-expression",
    "trap",
    "script",
    "watch",
    "tmux",
    "send",
    "send-keys",
    "flock",
    "parallel",
    "start",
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

/// Marks a substitution whose output may name a protected path. Not a shell character.
const RISKY: char = '\u{1}';

/// Replace each command substitution with `$`, marking those whose text names a protected
/// path. `rm -rf "$(mktemp -d)"` is reviewed, while `rm -rf $(echo /)` is destructive.
/// Returns the text after each pass, because a `$(` that is only printed can pair with a later `)`.
/// The same goes for a backtick, so text with one is also read without pairing them.
/// Each pass is paid for from `budget`. The flag tells whether all of them were made.
fn collapse_substitutions(
    text: &str,
    ps: bool,
    budget: &mut deobfuscate::ScanBudget,
) -> (Vec<String>, bool) {
    static ESCAPED: OnceLock<Regex> = OnceLock::new();
    static PARENS: OnceLock<Regex> = OnceLock::new();
    static ALL: OnceLock<Regex> = OnceLock::new();
    let parens = PARENS.get_or_init(|| Regex::new(r"\$\(([^()]*)\)").unwrap());
    let all = ALL.get_or_init(|| Regex::new(r"\$\(([^()`]*)\)|`([^`]*)`").unwrap());
    let mut plain = text.to_owned();
    if !ps {
        // An escaped opener starts nothing. Keep it out of the passes.
        let escaped = ESCAPED.get_or_init(|| Regex::new(r"\\(?:\$\(|[\s\S])").unwrap());
        let opened = escaped.replace_all(text, |cap: &regex::Captures<'_>| match &cap[0] {
            r"\$(" => "\\$\u{2}".to_owned(),
            r"\`" => "\\\u{3}".to_owned(),
            pair => pair.to_owned(),
        });
        plain = opened.into_owned();
    }
    let mut passes = Vec::new();
    if !ps {
        // The passes below pair parentheses without reading the quotes and comments.
        let (mut quoted, mut from) = (String::with_capacity(text.len()), 0);
        for found in fetch_subst::outer_substitutions(text) {
            let end = found.body.end + 1;
            if text[found.open..].starts_with("$(") && end <= text.len() {
                quoted.push_str(&text[from..found.open]);
                quoted.push('$');
                if names_protected_path(&text[found.body]) {
                    quoted.push(RISKY);
                }
                from = end;
            }
        }
        quoted.push_str(&text[from..]);
        passes.push(quoted);
    }
    let backticks = !ps && plain.contains('`');
    let restore = |text: &str| text.replace('\u{2}', "(").replace('\u{3}', "`");
    for re in backticks.then_some(all).into_iter().chain([parens]) {
        let mut current = plain.clone();
        // Innermost first. The caller has already bounded substitution depth.
        for _ in 0..=deobfuscate::MAX_SUBSTITUTION_DEPTH {
            if budget.spend(current.len()).is_err() {
                return (passes, false);
            }
            let next = re.replace_all(&current, |cap: &regex::Captures<'_>| {
                let body = cap.get(1).or_else(|| cap.get(2)).map_or("", |m| m.as_str());
                if names_protected_path(body) {
                    format!("${RISKY}")
                } else {
                    "$".to_owned()
                }
            });
            if next == current {
                break;
            }
            current = next.into_owned();
            passes.push(restore(&current));
        }
        // Anything left could not be resolved.
        passes.push(restore(&current.replace("$(", &format!("${RISKY}("))));
    }
    (passes, true)
}

fn names_protected_path(body: &str) -> bool {
    body.contains(RISKY)
        || (body.contains('\\') && (body.contains("echo") || body.contains("printf")))
        || body
            .split(|c: char| c.is_whitespace() || "'\";|&<>{},=".contains(c))
            .any(|word| !word.is_empty() && context::protected_path(word))
}

fn check_simple_command(
    program: &str,
    args: &[String],
    whatif_ok: bool,
    ps: bool,
) -> Option<HardlineKind> {
    let exe = windows_hardline::normalize_exe(program);
    let split;
    let args = if windows_hardline::is_cmd_delete(&exe) {
        split = windows_hardline::split_cmd_switches(args);
        &split
    } else {
        args
    };
    if context::destructive(&exe, args) {
        return Some(HardlineKind::Destructive);
    }
    let lower_args: Vec<String> = args.iter().map(|a| a.to_ascii_lowercase()).collect();

    if exe == "rm" {
        let (mut has_rec, mut end_opts) = (false, false);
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
                    i += 1;
                    continue;
                }
            }
            if !end_opts && a.starts_with('-') && a.len() > 1 {
                let low = a.to_ascii_lowercase();
                let posix_rec = !low.starts_with("--")
                    && low[1..].contains('r')
                    && low[1..].bytes().all(|b| {
                        matches!(b, b'r' | b'f' | b'i' | b'd' | b'v' | b'p' | b'w' | b'x')
                    });
                if (low.starts_with("--r") && "--recursive".starts_with(&low))
                    || posix_rec
                    || windows_hardline::is_ps_recurse_flag(&low)
                {
                    has_rec = true;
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
        if has_rec && !(whatif_ok && ps) {
            let narrowed = windows_hardline::has_narrowing_ps_include(args);
            if ps {
                // The alias of `Remove-Item` also has its short names and arrays.
                operands.extend(windows_hardline::ps_target_operands(args));
                operands = operands
                    .into_iter()
                    .flat_map(windows_hardline::ps_array_items)
                    .collect();
            }
            for op in &operands {
                if (context::protected_path(op)
                    && !(windows_hardline::is_drive_root(op) && narrowed))
                    || op.contains(RISKY)
                    // Climbing out of a substituted directory can reach the root.
                    || (op.starts_with("$/") && op.ends_with("/.."))
                {
                    return Some(HardlineKind::Destructive);
                }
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

fn extract_carrier_payload(exe: &str, args: &[String]) -> Option<String> {
    if let Some(win) = windows_hardline::extract_windows_carrier_payload(exe, args) {
        return Some(win);
    }
    super::wrappers::shell_command(exe, args)
        .ok()
        .filter(|s| !s.is_empty())
}

fn tokenize_for_hardline(text: &str, ps: bool) -> Result<Vec<Vec<String>>, Failure> {
    static HOME_BRACE_RE: OnceLock<Regex> = OnceLock::new();
    let home_re = HOME_BRACE_RE.get_or_init(|| Regex::new(r"(?i)\$\{home\}").unwrap());
    let folded_home = home_re.replace_all(text, regex::NoExpand("$HOME"));
    let normalized_breaks = folded_home.replace(['\r', '\u{0085}', '\u{2028}', '\u{2029}'], "\n");
    super::shell::split_scoped(&normalized_breaks, ps)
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
        && super::whatif::whatif_preview_is_real(raw_command, powershell);

    let shadowed = heredoc::redefines_commands(raw_command)?;
    let dir: directories::Dir = cwd.map(Into::into);
    let mut queue = vec![(
        raw_command.to_owned(),
        0usize,
        powershell,
        whatif_ok,
        dir.clone(),
    )];
    if raw_command.contains('\x1b') {
        // The shell parses the bytes of an escape sequence that a terminal would hide.
        queue.push((
            raw_command.replace('\x1b', ""),
            0,
            powershell,
            whatif_ok,
            dir,
        ));
    }
    let mut inspected = std::collections::HashMap::new();
    // The passes over substitutions have their own limit, so they leave enough for the other checks.
    let mut pass_budget = deobfuscate::ScanBudget::default();
    // Text over a limit is reported only when nothing else decides the command.
    let mut budget_hit = false;
    while let Some((current, depth, is_ps, stmt_whatif_ok, dir)) = queue.pop() {
        if depth > 4 {
            return Err(Failure::ParserBudgetExceeded);
        }
        // Repeated bodies add nothing unless they are seen again at a shallower depth.
        let seen = inspected
            .entry((current.clone(), is_ps, stmt_whatif_ok, dir.clone()))
            .or_insert(usize::MAX);
        if *seen <= depth {
            continue;
        }
        *seen = depth;
        let (nested, truncated) = text_readings::nested(&current, depth, is_ps);
        budget_hit |= truncated;
        for (reading, depth) in nested {
            queue.push((reading, depth, is_ps, stmt_whatif_ok, dir.clone()));
        }
        match lex_words::expose_param_hashes(&current, is_ps) {
            Ok(Some(exposed)) => queue.push((exposed, depth, is_ps, stmt_whatif_ok, dir.clone())),
            Ok(None) => {}
            Err(_) => budget_hit = true,
        }
        if let Some(flat) = is_ps.then(|| ps_parens::flatten(&current)).flatten() {
            queue.push((flat, depth, is_ps, stmt_whatif_ok, dir.clone()));
        }
        if let Some(stripped) = is_ps.then(|| ps_text::second_reading(&current)).flatten() {
            queue.push((stripped, depth, is_ps, stmt_whatif_ok, dir.clone()));
        }
        if let Some(paths) = (!is_ps)
            .then(|| windows_hardline::cmd_literal_paths(&current))
            .flatten()
        {
            queue.push((paths, depth, is_ps, stmt_whatif_ok, dir.clone()));
        }
        let mixed_preview = !stmt_whatif_ok && current.to_ascii_lowercase().contains("-whatif");
        let heredoc_masked = if depth == 0 {
            heredoc::mask_inert_heredoc_bodies(&current)?
        } else {
            heredoc::mask_nested_heredoc_bodies(&current, shadowed)?.into_owned()
        };
        let (bodies, finding) = super::pipelines::stdin_commands(&heredoc_masked, is_ps, &dir);
        match finding {
            Some(super::shell::Finding::Hardline(kind)) => return Ok(Some(kind)),
            Some(super::shell::Finding::ParserBudgetExceeded) => budget_hit = true,
            _ => {}
        }
        // The rewritten text below has lost the escapes that tell where a substitution ends.
        for body in
            deobfuscate::extract_double_quoted_substitutions(&heredoc_masked, is_ps, &mut budget)?
        {
            queue.push((body, depth + 1, is_ps, false, dir.clone()));
        }
        for literal in bodies {
            if is_ps {
                // `sh` may read it instead of PowerShell.
                queue.push((literal.clone(), depth + 1, false, false, dir.clone()));
            }
            queue.push((literal, depth + 1, is_ps, false, dir.clone()));
        }
        if !is_ps {
            for hidden in heredoc::hidden_commands(&heredoc_masked, &mut budget)? {
                queue.push((hidden, depth + 1, is_ps, false, dir.clone()));
            }
        }
        let expanded = ansi_c::expand_ansi_c_quotes(&heredoc_masked, &mut budget)?;
        let newline_masked = deobfuscate::mask_quoted_newlines(&expanded, &mut budget)?;
        let readings = ansi_c::readings(&newline_masked, is_ps, &mut budget)?;
        let original = deobfuscate::mask_quoted_prose(&expanded, &mut budget, &mut Vec::new())?;
        if positionless_hardline_re().is_match(&original) || context::fork_loop(&original) {
            return Ok(Some(HardlineKind::Destructive));
        }
        if fetch_exec::detect_fetch_exec(&original)
            || fetch_exec::has_fetch_chain(&expanded)
            || fetch_subst::runs_fetched_substitution(&expanded)?
        {
            return Ok(Some(HardlineKind::FetchExec));
        }
        let windows = context::windows_variant(&expanded);
        let windows = windows
            .replace("$env:ComSpec", "cmd")
            .replace("$env:comspec", "cmd");
        static GLUED: OnceLock<Regex> = OnceLock::new();
        let windows = GLUED
            .get_or_init(|| Regex::new(r"(?i)\b(rd|rmdir|del|erase)/([sqf])\b").unwrap())
            .replace_all(&windows, "$1 /$2")
            .into_owned();
        for (_, unquoted) in &readings {
            if fetch_subst::runs_fetched_substitution(unquoted)? {
                return Ok(Some(HardlineKind::FetchExec));
            }
            let mut substitutions = Vec::new();
            let fetch_surface =
                deobfuscate::mask_quoted_prose(unquoted, &mut budget, &mut substitutions)?;
            for range in substitutions {
                queue.push((
                    unquoted[range].to_owned(),
                    depth + 1,
                    is_ps,
                    false,
                    dir.clone(),
                ));
            }
            // Keep prose masked globally. Only actual command-position carriers
            // below can reintroduce their arguments as executable text.
            if positionless_hardline_re().is_match(&fetch_surface) {
                return Ok(Some(HardlineKind::Destructive));
            }
            if fetch_exec::detect_fetch_exec(&fetch_surface)
                || (windows != *unquoted
                    && fetch_exec::detect_fetch_exec(&fetch_surface.replace(['`', '^'], "")))
            {
                return Ok(Some(HardlineKind::FetchExec));
            }
        }

        let mut variants = Vec::new();
        let mut sources = std::collections::HashSet::new();
        // Inspect the outer invocation as well as each command substitution.
        let rewritten = readings
            .iter()
            .flat_map(|(normalized, unquoted)| [normalized, unquoted]);
        for text in std::iter::once(&expanded).chain(rewritten) {
            let substitutes = text.contains("$(") || (!is_ps && text.contains('`'));
            if substitutes && sources.insert(text) {
                let (passes, complete) = collapse_substitutions(text, is_ps, &mut pass_budget);
                variants.extend(passes);
                budget_hit |= !complete;
            }
        }
        let mut payloads = std::collections::HashSet::new();
        let rewritten = readings
            .into_iter()
            .flat_map(|(normalized, unquoted)| [unquoted, normalized]);
        variants.extend(std::iter::once(expanded).chain(rewritten));
        variants.extend([newline_masked, windows]);
        if is_ps {
            // The readings above join a line that ends in a backslash, which PowerShell does not.
            variants.push(heredoc_masked);
        }
        if !is_ps {
            // The lexer below reads a carriage return as a line break, also in a quoted command.
            let others: Vec<_> = variants
                .iter()
                .map(|v| text_readings::others(v, false))
                .inspect(|readings| budget_hit |= readings.truncated)
                .flat_map(|readings| readings.texts)
                .collect();
            variants.extend(others);
        }
        let mut seen = std::collections::HashSet::new();
        variants.retain(|variant| seen.insert(variant.clone()));
        for variant in &variants {
            let mut dirs = directories::Tracker::new(dir.clone());
            let mut vars = std::collections::HashMap::new();
            let mut scriptblock = false;
            if ps_text::dotnet_calls(variant)?
                .iter()
                .any(ps_text::DotnetCall::deletes_tree)
            {
                return Ok(Some(HardlineKind::WindowsDestructive));
            }
            for (nth, raw_words) in
                tokenize_for_hardline(variant, is_ps)?
                    .into_iter()
                    .flat_map(|words| {
                        context::readings(words, &mut budget_hit)
                            .into_iter()
                            .enumerate()
                    })
            {
                if dirs.command(nth, &raw_words) {
                    continue;
                }
                if scriptblock {
                    queue.push((raw_words.join(" "), depth + 1, true, false, dirs.shared()));
                    scriptblock = false;
                }
                let mut words = raw_words;
                if redirects::outputs(&words).any(context::device) {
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
                            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        {
                            vars.insert(
                                k.to_ascii_lowercase(),
                                v.trim_matches(['\'', '"']).to_owned(),
                            );
                        }
                    }
                } else if words.len() == 3 && words[1] == "=" && words[0].starts_with('$') {
                    let name = words[0].trim_start_matches('$');
                    if !name.is_empty()
                        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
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
                let mut rest = Some(words.as_slice());
                while let Some(words) = rest.take() {
                    let Some((program, args)) = peel_wrappers(words) else {
                        continue;
                    };
                    if may_expand_to_nothing(program) {
                        rest = Some(args);
                    }
                    let exe = windows_hardline::normalize_exe(program);
                    let all_args = args;
                    let args = redirects::plain(all_args);
                    dirs.follow(&exe, args);
                    // The options of `env -S` follow it, and those of a peeled wrapper come first.
                    let options = if exe == "env" {
                        words
                    } else {
                        &words[..words.len() - all_args.len() - 1]
                    };
                    let here = wrapper_dir(options, dirs.dir()).or_else(|| dirs.shared());
                    let scoped = context::scope_args(&exe, args, here.as_deref());
                    let preview = stmt_whatif_ok
                        && (is_ps || !matches!(exe.as_str(), "rm" | "rd" | "rmdir"))
                        && args.iter().any(|a| a.eq_ignore_ascii_case("-whatif"));
                    if let Some(kind) = check_simple_command(program, &scoped, preview, is_ps) {
                        return Ok(Some(kind));
                    }
                    let Ok(embedded) = context::embedded(&exe, args) else {
                        return Ok(Some(HardlineKind::Destructive));
                    };
                    for inner in embedded {
                        queue.push((inner, depth + 1, false, false, here.clone()));
                    }
                    if exe == "[scriptblock]::create" {
                        scriptblock = true;
                        continue;
                    }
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
                                && super::whatif::whatif_preview_is_real(&decoded, true);
                            queue.push((decoded, depth + 1, true, inner_whatif, here.clone()));
                        }
                    }
                    if exe == "env" {
                        if let Some(payload) = extract_env_split_payload(all_args) {
                            queue.push((payload, depth + 1, false, false, here.clone()));
                        }
                    }
                    if fetch_exec::inline_fetch_exec(&exe, args) {
                        return Ok(Some(HardlineKind::FetchExec));
                    }
                    if SHELL_CARRIERS.contains(&exe.as_str()) {
                        let here = start_process::dir(&exe, args, here.as_deref()).or(here);
                        if let Some(inner) = extract_carrier_payload(&exe, all_args) {
                            if inner != current && payloads.insert((inner.clone(), here.clone())) {
                                let inner_ps =
                                    matches!(exe.as_str(), "pwsh" | "powershell") || is_ps;
                                let inner_whatif = inner.to_ascii_lowercase().contains("whatif")
                                    && super::whatif::whatif_preview_is_real(&inner, inner_ps);
                                if is_ps && !matches!(exe.as_str(), "pwsh" | "powershell") {
                                    // PowerShell can start a shell with other quoting rules.
                                    queue.push((
                                        inner.clone(),
                                        depth + 1,
                                        false,
                                        false,
                                        here.clone(),
                                    ));
                                }
                                queue.push((
                                    inner,
                                    depth + 1,
                                    inner_ps,
                                    inner_whatif,
                                    here.clone(),
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    if budget_hit {
        return Err(Failure::ParserBudgetExceeded);
    }
    Ok(None)
}

/// A drive root or system directory as a whole operand.
macro_rules! WINDOWS_ROOT {
    () => {
        concat!(
            r#"\s["']?[a-z]:[/\\]*(?:\*[.*]*|windows|users|programdata|program files(?: \(x86\))?)?"#,
            r#"[/\\]*["']?(?:\s|$)"#
        )
    };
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
    let norm = deobfuscate::normalize_for_detection(&visible, false, &mut budget).ok()?;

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
                    let args = redirects::plain(args);
                    if let Some(kind) = check_simple_command(program, args, false, false) {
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
            r"|(?:rd|rmdir|del|erase)\b[^\n;&|]*(?:/s\b[^\n;&|]*",
            WINDOWS_ROOT!(),
            r"|",
            WINDOWS_ROOT!(),
            r"[^\n;&|]*/s\b)",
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
