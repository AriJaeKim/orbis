//! Live shell threat checks backed by `fw_core::threat_patterns`.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT License),
//! `approval/threat_patterns.py` and `tools/skills_guard.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use fw_core::threat_patterns::{
    self, is_agent_persistence_target,
    shell::{CLOSE_BRACE, OPEN_BRACE},
    words::{print_command, search_runs_program},
    ThreatCategory, ThreatFinding, ThreatSeverity,
};

use super::shell::{CommandSegment, PARAM_PREFIX};

fn strip_param_value<'a>(arg: &'a str, names: &[&str]) -> Option<&'a str> {
    let trimmed = arg.trim_start_matches(PARAM_PREFIX);
    if trimmed.len() == arg.len() {
        return None;
    }
    let (flag, val) = trimmed.split_once([':', '='])?;
    if names.iter().any(|n| flag.eq_ignore_ascii_case(n)) {
        Some(val)
    } else {
        None
    }
}

fn is_param_name(arg: &str, names: &[&str]) -> bool {
    let trimmed = arg.trim_start_matches(PARAM_PREFIX);
    trimmed.len() < arg.len() && names.iter().any(|n| trimmed.eq_ignore_ascii_case(n))
}

fn is_flag(arg: &str) -> bool {
    if let Some(rest) = arg.strip_prefix('/') {
        let name = rest.split([':', '=']).next().unwrap_or("");
        return !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric());
    }
    let trimmed = arg.trim_start_matches(['-', '\u{2013}', '\u{2014}', '\u{2015}']);
    trimmed.len() < arg.len() && !trimmed.is_empty()
}

pub(super) fn has_in_place_flag(exe: &str, raw_args: &[String]) -> bool {
    let mut i = 0;
    while i < raw_args.len() {
        let arg = raw_args[i].as_str();
        if arg == "--" {
            break;
        }
        if matches!(arg, "-e" | "-f") || (exe == "perl" && matches!(arg, "-M" | "-I" | "-m")) {
            i += 2;
            continue;
        }
        if arg.starts_with("--in-place") {
            return true;
        }
        if let Some(flags) = arg.strip_prefix('-') {
            if !flags.starts_with('-') {
                for ch in flags.chars() {
                    if matches!(ch, 'e' | 'f') || (exe == "perl" && matches!(ch, 'M' | 'I' | 'm')) {
                        break;
                    }
                    if ch == 'i' {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

fn is_directory_like_dest(dest: &str, explicit_dir: bool, multi_source: bool) -> bool {
    if explicit_dir || multi_source {
        return true;
    }
    let norm = dest.replace('\\', "/");
    if matches!(norm.as_str(), "." | ".." | "~") || norm.ends_with('/') {
        return true;
    }
    let leaf = norm
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim_end_matches(['.', ' '])
        .to_ascii_lowercase();
    matches!(leaf.as_str(), ".claude" | ".codex" | ".ssh")
}

fn source_leaf(src: &str) -> Option<&str> {
    let norm = src.trim_end_matches(['/', '\\']);
    let leaf = norm.rsplit(['/', '\\']).next().unwrap_or(norm);
    let leaf = if leaf.len() >= 2
        && leaf.as_bytes()[0].is_ascii_alphabetic()
        && leaf.as_bytes()[1] == b':'
    {
        &leaf[2..]
    } else {
        leaf
    };
    (!leaf.is_empty() && !matches!(leaf, "." | "..")).then_some(leaf)
}

fn is_valid_short_flag_before_t(exe: &str, ch: char) -> bool {
    match exe {
        "cp" => matches!(
            ch,
            'a' | 'b'
                | 'd'
                | 'f'
                | 'H'
                | 'i'
                | 'l'
                | 'L'
                | 'n'
                | 'P'
                | 'p'
                | 'R'
                | 'r'
                | 's'
                | 'u'
                | 'v'
                | 'x'
                | 'Z'
        ),
        "mv" => matches!(ch, 'b' | 'f' | 'i' | 'n' | 'u' | 'v' | 'Z'),
        "ln" => matches!(
            ch,
            'b' | 'd' | 'F' | 'f' | 'i' | 'L' | 'n' | 'P' | 'r' | 's' | 'v'
        ),
        "install" => matches!(ch, 'b' | 'C' | 'c' | 'D' | 'd' | 'p' | 's' | 'v' | 'Z'),
        _ => false,
    }
}

/// Writes a shortened PowerShell copy or move parameter in full.
fn expand_powershell_param(arg: &str, is_rename: bool) -> Option<String> {
    // Shorter forms are ambiguous: `-de` could be Debug and `-pa` PassThru.
    const PARAMS: [(&str, usize); 4] = [
        ("destination", 3),
        ("literalpath", 1),
        ("path", 3),
        ("newname", 1),
    ];
    let rest = arg.strip_prefix(PARAM_PREFIX)?;
    let end = rest.find(':').unwrap_or(rest.len());
    let name = rest[..end].to_ascii_lowercase();
    PARAMS
        .iter()
        .find(|(full, min)| {
            name.len() >= *min && full.starts_with(&name) && (is_rename || *full != "newname")
        })
        .map(|(full, _)| format!("-{full}{}", &rest[end..]))
}

/// `cp` and `mv` are also PowerShell aliases, so both readings are checked.
fn copy_or_rename_targets_persistence(exe: &str, raw_args: &[String]) -> bool {
    if copy_args_target_persistence(exe, raw_args) {
        return true;
    }
    if matches!(exe, "ln" | "install") {
        return false;
    }
    let is_rename = matches!(exe, "ren" | "rename" | "rename-item" | "rni");
    let expanded: Vec<String> = raw_args
        .iter()
        .map(|arg| expand_powershell_param(arg, is_rename).unwrap_or_else(|| arg.clone()))
        .collect();
    let cmdlet = if is_rename {
        "rename-item"
    } else {
        "copy-item"
    };
    expanded != raw_args && copy_args_target_persistence(cmdlet, &expanded)
}

fn copy_args_target_persistence(exe: &str, raw_args: &[String]) -> bool {
    let is_rename = matches!(exe, "ren" | "rename" | "rename-item" | "rni");
    let mut positional: Vec<&str> = Vec::new();
    let mut explicit_dest: Option<&str> = None;
    let mut explicit_dir = false;
    let mut explicit_path: Option<&str> = None;
    let mut new_name: Option<&str> = None;
    let mut i = 0;
    while i < raw_args.len() {
        let arg = raw_args[i].as_str();
        if arg == "--" {
            positional.extend(raw_args[i + 1..].iter().map(String::as_str));
            break;
        }
        if let Some(val) = strip_param_value(arg, &["destination", "target-directory", "t"]) {
            explicit_dest = Some(val);
            if arg.to_ascii_lowercase().contains("target-directory")
                || arg.to_ascii_lowercase().starts_with("-t")
            {
                explicit_dir = true;
            }
            i += 1;
            continue;
        }
        if let Some(val) = strip_param_value(arg, &["newname"]) {
            new_name = Some(val);
            i += 1;
            continue;
        }
        if let Some(val) = strip_param_value(arg, &["path", "literalpath"]) {
            explicit_path = Some(val);
            i += 1;
            continue;
        }
        if is_param_name(arg, &["destination"]) {
            explicit_dest = raw_args.get(i + 1).map(String::as_str);
            i += 2;
            continue;
        }
        if is_param_name(arg, &["t", "target-directory"]) {
            explicit_dest = raw_args.get(i + 1).map(String::as_str);
            explicit_dir = true;
            i += 2;
            continue;
        }
        if is_param_name(arg, &["newname"]) {
            new_name = raw_args.get(i + 1).map(String::as_str);
            i += 2;
            continue;
        }
        if is_param_name(arg, &["path", "literalpath"]) {
            explicit_path = raw_args.get(i + 1).map(String::as_str);
            i += 2;
            continue;
        }
        if is_param_name(
            arg,
            &[
                "erroraction",
                "ea",
                "warningaction",
                "wa",
                "informationaction",
                "outvariable",
                "ov",
                "errorvariable",
                "ev",
                "credential",
                "filter",
                "include",
                "exclude",
                "fromsession",
                "tosession",
            ],
        ) || (exe == "install"
            && matches!(arg, "-m" | "-o" | "-g" | "--mode" | "--owner" | "--group"))
            || (matches!(exe, "install" | "ln" | "cp" | "mv") && matches!(arg, "-S" | "--suffix"))
        {
            i += 2;
            continue;
        }
        if is_param_name(
            arg,
            &[
                "force",
                "recurse",
                "passthru",
                "whatif",
                "confirm",
                "container",
                "verbose",
                "debug",
            ],
        ) {
            i += 1;
            continue;
        }
        if matches!(exe, "cp" | "mv" | "ln" | "install") {
            if let Some(flags) = arg.strip_prefix('-') {
                if !flags.starts_with('-') {
                    let mut matched_t = false;
                    for (idx, ch) in flags.char_indices() {
                        if ch == 't' {
                            let rest = &flags[idx + 1..];
                            if rest.is_empty() {
                                explicit_dest = raw_args.get(i + 1).map(String::as_str);
                                i += 2;
                            } else {
                                explicit_dest = Some(rest);
                                i += 1;
                            }
                            explicit_dir = true;
                            matched_t = true;
                            break;
                        }
                        if !is_valid_short_flag_before_t(exe, ch) {
                            break;
                        }
                    }
                    if matched_t {
                        continue;
                    }
                }
            }
        }
        if !is_flag(arg) {
            positional.push(arg);
        }
        i += 1;
    }

    if let Some(nn) = new_name {
        if is_agent_persistence_target(nn) {
            return true;
        }
        if let Some(src) = explicit_path.or_else(|| positional.first().copied()) {
            let norm = src.replace('\\', "/");
            if let Some((dir, _)) = norm.rsplit_once('/') {
                let combined = format!("{dir}/{nn}");
                if is_agent_persistence_target(&combined) {
                    return true;
                }
            }
        }
    }

    let (sources, dest): (Vec<&str>, Option<&str>) = if let Some(d) = explicit_dest {
        let mut srcs = positional;
        if let Some(p) = explicit_path {
            srcs.push(p);
        }
        (srcs, Some(d))
    } else if let (Some(path), [only]) = (explicit_path, positional.as_slice()) {
        // `-Path source target` leaves the target as the only positional word.
        (vec![path], Some(*only))
    } else if positional.len() >= 2 {
        let d = *positional.last().unwrap();
        let srcs = positional[..positional.len() - 1].to_vec();
        (srcs, Some(d))
    } else {
        (positional, None)
    };

    let Some(dest) = dest else {
        return false;
    };
    if is_agent_persistence_target(dest) {
        return true;
    }
    if is_rename {
        if let Some(src) = explicit_path.or_else(|| sources.first().copied()) {
            let norm = src.replace('\\', "/");
            if !dest.contains(['/', '\\']) {
                if let Some((dir, _)) = norm.rsplit_once('/') {
                    let combined = format!("{dir}/{dest}");
                    if is_agent_persistence_target(&combined) {
                        return true;
                    }
                }
            }
        }
        return false;
    }
    if is_directory_like_dest(dest, explicit_dir, sources.len() > 1) {
        let trimmed_dest = dest.trim_end_matches(['/', '\\']);
        for src in sources {
            if let Some(leaf) = source_leaf(src) {
                let combined = format!("{trimmed_dest}/{leaf}");
                if is_agent_persistence_target(&combined) {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether a write-oriented shell command targets an agent instruction or persistence file
/// (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `.cursorrules`, `.clinerules`, `SKILL.md`,
/// `authorized_keys`, `.claude/settings*.json`, `.codex/config*`).
pub(super) fn writes_agent_persistence(exe: &str, raw_args: &[String]) -> bool {
    if exe == "dd" {
        return raw_args
            .iter()
            .filter_map(|a| {
                a.strip_prefix("of=")
                    .or_else(|| a.strip_prefix("OF="))
                    .or_else(|| {
                        a.get(..3)
                            .filter(|p| p.eq_ignore_ascii_case("of="))
                            .map(|_| &a[3..])
                    })
            })
            .any(is_agent_persistence_target);
    }
    if matches!(
        exe,
        "cp" | "mv"
            | "copy"
            | "move"
            | "copy-item"
            | "cpi"
            | "move-item"
            | "mi"
            | "ren"
            | "rename"
            | "rename-item"
            | "rni"
            | "ln"
            | "install"
    ) {
        return copy_or_rename_targets_persistence(exe, raw_args);
    }
    if matches!(exe, "sed" | "perl") {
        if !has_in_place_flag(exe, raw_args) {
            return false;
        }
        let mut i = 0;
        let mut after_dd = false;
        while i < raw_args.len() {
            let arg = raw_args[i].as_str();
            if !after_dd && arg == "--" {
                after_dd = true;
                i += 1;
                continue;
            }
            if !after_dd
                && (matches!(arg, "-e" | "-f")
                    || (exe == "perl" && matches!(arg, "-M" | "-I" | "-m")))
            {
                i += 2;
                continue;
            }
            if (after_dd || !arg.starts_with('-')) && is_agent_persistence_target(arg) {
                return true;
            }
            i += 1;
        }
        return false;
    }
    let direct_write = matches!(
        exe,
        "rm" | "rmdir"
            | "rd"
            | "del"
            | "erase"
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
            | "clc"
            | "out-file"
            | "new-item"
            | "ni"
            | "set-item"
            | "si"
            | "icacls"
    );
    if !direct_write {
        return false;
    }
    let mut i = 0;
    while i < raw_args.len() {
        let arg = raw_args[i].as_str();
        if let Some(val) = strip_param_value(arg, &["path", "literalpath", "filepath", "name"]) {
            if is_agent_persistence_target(val) {
                return true;
            }
            i += 1;
            continue;
        }
        if is_param_name(arg, &["path", "literalpath", "filepath", "name"]) {
            if raw_args
                .get(i + 1)
                .is_some_and(|p| is_agent_persistence_target(p))
            {
                return true;
            }
            i += 2;
            continue;
        }
        if is_param_name(
            arg,
            &[
                "value",
                "encoding",
                "delimiter",
                "itemtype",
                "type",
                "erroraction",
                "ea",
                "warningaction",
                "wa",
                "informationaction",
            ],
        ) {
            i += 2;
            continue;
        }
        if !is_flag(arg) && is_agent_persistence_target(arg) {
            return true;
        }
        i += 1;
    }
    false
}

fn is_inert_display_or_search(exe: &str) -> bool {
    matches!(
        exe,
        "echo" | "printf" | "write-output" | "rg" | "grep" | "git" | "ls" | "dir" | "get-childitem"
    )
}

/// Check intact pipelines before suppressing display/search commands. A search
/// can itself read a sensitive file, or relay bytes from an earlier reader.
fn pipeline_transfer(commands: &[CommandSegment], proxy_set: bool) -> Option<ThreatFinding> {
    for pipeline in commands.split_inclusive(|seg| seg.separator_after != Some(" | ")) {
        if pipeline.len() < 2 {
            continue;
        }
        let line = pipeline
            .iter()
            .map(print_command)
            .collect::<Vec<_>>()
            .join(" | ");
        if let Some(found) = threat_patterns::scan_shell_command_after(&line, proxy_set)
            .into_iter()
            .find(|f| f.rule_id == threat_patterns::rules::SECRET_TRANSFER.id)
        {
            return Some(found);
        }
    }
    None
}

/// Substitutions are separately queued by the hook using the same parser budget.
/// `proxy_set` means the same shell may send loopback requests elsewhere.
pub(super) fn inspect_executable_commands(
    commands: &[CommandSegment],
    proxy_set: bool,
) -> Option<ThreatFinding> {
    if let Some(found) = pipeline_transfer(commands, proxy_set) {
        return Some(found);
    }
    let mut joined = String::new();
    let mut pending_sep: Option<&'static str> = None;
    let mut reads_credentials = false;
    for seg in commands {
        let Some(program) = seg.words.first() else {
            continue;
        };
        let lower_prog = program.to_ascii_lowercase();
        let base = lower_prog.rsplit(['/', '\\']).next().unwrap_or("");
        let exe = base.strip_suffix(".exe").unwrap_or(base);
        if pending_sep != Some(CLOSE_BRACE)
            && is_inert_display_or_search(exe)
            && !search_runs_program(exe, &seg.words[1..])
        {
            if !joined.is_empty()
                && !(pending_sep == Some(" | ") && seg.separator_after == Some(" | "))
            {
                pending_sep = Some(" ; ");
            }
            continue;
        }
        if !joined.is_empty() {
            joined.push_str(pending_sep.unwrap_or(" ; "));
        }
        joined.push_str(&print_command(seg));
        reads_credentials |= threat_patterns::command_reads_credentials(seg);
        pending_sep = seg.separator_after.filter(|&sep| sep != OPEN_BRACE);
    }
    if joined.is_empty() {
        return None;
    }
    let findings = threat_patterns::scan_shell_command_after(&joined, proxy_set);
    findings
        .iter()
        .find(|f| {
            f.category == ThreatCategory::ScanCoverage
                || (f.severity == ThreatSeverity::Critical
                    && matches!(
                        f.category,
                        ThreatCategory::ConfigTampering
                            | ThreatCategory::SecretExfiltration
                            | ThreatCategory::CredentialExposure
                    ))
        })
        .cloned()
        .or_else(|| {
            reads_credentials
                .then(|| threat_patterns::rules::CREDENTIAL_READ_RULE.finding(None, None))
        })
        .or_else(|| {
            findings
                .iter()
                .find(|f| f.rule_id == threat_patterns::rules::TOKEN_TRANSFER.id)
                .cloned()
        })
}
