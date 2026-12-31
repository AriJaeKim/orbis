//! Structural shell credential-file read matcher.
//!
//! Parses command segments with the shared shell lexer, unwraps shell keywords,
//! variable assignments, prefix redirections, and common wrappers (`sudo`,
//! `doas`, `env`, `timeout`, `stdbuf`, `nice`, etc.), and checks whether the
//! resulting file-reading program targets a sensitive key, credential file, or
//! keychain.

#![forbid(unsafe_code)]

use std::borrow::Cow;

use super::{
    balanced::is_assignment,
    budget::Seen,
    ps_reading::ps_reading,
    rules, shell,
    shell_args::{
        after_dashes, is_posix_shell, is_powershell, powershell_args, shell_args, su_args,
    },
    shell_helpers::has_powershell_blank,
    words::{
        is_powershell_lhs, powershell_assignment_span, redirect_input_target, redirect_span,
        search_programs, strip_redirects,
    },
};

pub(super) const MAX_SUBSHELL_DEPTH: usize = 4;

pub(super) fn exe_name(word: &str) -> String {
    let lower = word.to_ascii_lowercase();
    let base = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
    base.strip_suffix(".exe").unwrap_or(base).to_owned()
}

fn is_file_reader(exe: &str) -> bool {
    matches!(
        exe,
        "cat"
            | "type"
            | "get-content"
            | "gc"
            | "head"
            | "tail"
            | "less"
            | "more"
            | "base64"
            | "xxd"
            | "od"
    )
}

/// Return whether `raw` resolves to a high-confidence credential file
/// (`.ssh/id_{rsa,ed25519,ecdsa,dsa}`, `.aws/credentials`, `.netrc`, `.pgpass`,
/// `.npmrc`, `.pypirc`, `*.keychain`, `*.keychain-db`). Excludes `.pub` and `.env`.
pub(super) fn is_credential_file_path(raw: &str) -> bool {
    let mut s = raw.trim().trim_matches(['"', '\'', '`']);
    if let Some(rest) = s.strip_prefix("0<").or_else(|| s.strip_prefix('<')) {
        s = rest.trim();
    }
    let lower_prefix = s.to_ascii_lowercase();
    for prefix in [
        "-path:",
        "-path=",
        "-literalpath:",
        "-literalpath=",
        "--file=",
    ] {
        if lower_prefix.starts_with(prefix) {
            s = s[prefix.len()..].trim().trim_matches(['"', '\'', '`']);
            break;
        }
    }
    let normalized = s.replace('\\', "/");
    let rest = if normalized.len() >= 2
        && normalized.as_bytes()[0].is_ascii_alphabetic()
        && normalized.as_bytes()[1] == b':'
    {
        &normalized[2..]
    } else {
        normalized.as_str()
    };
    let mut parts: Vec<String> = Vec::new();
    for raw_seg in rest.split('/') {
        if raw_seg.is_empty() || raw_seg == "." {
            continue;
        }
        if raw_seg == ".." {
            parts.pop();
            continue;
        }
        let cleaned = raw_seg
            .split(':')
            .next()
            .unwrap_or("")
            .trim_end_matches(['.', ' '])
            .to_ascii_lowercase();
        if !cleaned.is_empty() {
            parts.push(cleaned);
        }
    }
    let Some(name) = parts.last().map(String::as_str) else {
        return false;
    };
    if matches!(name, ".netrc" | ".pgpass" | ".npmrc" | ".pypirc") {
        return true;
    }
    if (name.ends_with(".keychain") && name.len() > ".keychain".len())
        || (name.ends_with(".keychain-db") && name.len() > ".keychain-db".len())
    {
        return true;
    }
    let parent = parts.len().checked_sub(2).map(|i| parts[i].as_str());
    if parent == Some(".ssh") && matches!(name, "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa") {
        return true;
    }
    parent == Some(".aws") && name == "credentials"
}

pub(super) fn consume_wrapper(exe: &str, words: &[String], start: usize) -> Option<usize> {
    let mut i = start;
    let (bool_flags, value_flags, short_bool, short_val): (&[&str], &[&str], &[char], &[char]) =
        match exe {
            "sudo" => (
                &[
                    "--non-interactive",
                    "--preserve-env",
                    "--set-home",
                    "--login",
                    "--shell",
                    "--background",
                    "--askpass",
                    "--stdin",
                    "--bell",
                    "--reset-timestamp",
                    "--remove-timestamp",
                ],
                &[
                    "--user",
                    "--group",
                    "--chdir",
                    "--host",
                    "--prompt",
                    "--role",
                    "--type",
                    "--command-timeout",
                    "--other-user",
                    "--close-from",
                ],
                &['n', 'E', 'H', 'i', 's', 'v', 'k', 'K', 'b', 'A', 'P', 'S'],
                &['u', 'g', 'C', 'D', 'h', 'p', 'r', 't', 'T', 'U'],
            ),
            "doas" => (&[], &[], &['L', 'n', 's'], &['C', 'u']),
            "env" => (
                &["--ignore-environment", "--null", "--debug"],
                &["--unset", "--chdir", "--split-string"],
                &['i', '0', 'v'],
                &['u', 'C', 'S'],
            ),
            "timeout" => (
                &["--foreground", "--preserve-status", "--verbose"],
                &["--signal", "--kill-after"],
                &['v'],
                &['s', 'k'],
            ),
            "stdbuf" => (
                &[],
                &["--input", "--output", "--error"],
                &[],
                &['i', 'o', 'e'],
            ),
            "nice" => (&[], &["--adjustment"], &[], &['n']),
            "nohup" | "builtin" | "coproc" => (&[], &[], &[], &[]),
            "time" => (
                &["--portability", "--verbose"],
                &["--format", "--output"],
                &['p', 'v'],
                &['f', 'o'],
            ),
            "command" => (&[], &[], &['p', 'v', 'V'], &[]),
            "exec" => (&[], &[], &['c', 'l'], &['a']),
            "xargs" => (
                &["--null", "--no-run-if-empty", "--verbose"],
                &["--max-args", "--max-procs", "--delimiter", "--replace"],
                &['0', 'r', 't', 'x', 'p'],
                &['n', 'P', 'I', 'd', 'L', 's', 'E'],
            ),
            "wsl" => (
                &["--exec"],
                &["--distribution", "--user", "--cd"],
                &['e'],
                &['d', 'u'],
            ),
            "busybox" | "unbuffer" => (&[], &[], &['p'], &[]),
            "ionice" => (
                &["--ignore"],
                &["--class", "--classdata"],
                &['t'],
                &['c', 'n'],
            ),
            "setsid" => (&["--wait", "--fork", "--ctty"], &[], &['w', 'f', 'c'], &[]),
            "flock" => (
                &[
                    "--shared",
                    "--exclusive",
                    "--nonblock",
                    "--nb",
                    "--unlock",
                    "--close",
                    "--no-fork",
                    "--verbose",
                ],
                &["--wait", "--timeout", "--conflict-exit-code"],
                &['s', 'x', 'e', 'n', 'u', 'o', 'F', 'v'],
                &['w', 'E'],
            ),
            _ => return None,
        };

    while i < words.len() {
        let arg = words[i].as_str();
        if arg == "--" {
            i += 1;
            break;
        }
        if exe == "env" && is_assignment(arg) {
            i += 1;
            continue;
        }
        if exe == "nice"
            && let Some(num) = arg.strip_prefix('-')
            && !num.is_empty()
            && num.bytes().all(|b| b.is_ascii_digit())
        {
            i += 1;
            continue;
        }
        if arg.starts_with("--") {
            if bool_flags.contains(&arg) {
                i += 1;
                continue;
            }
            if let Some((flag, _)) = arg.split_once('=')
                && (value_flags.contains(&flag) || bool_flags.contains(&flag))
            {
                i += 1;
                continue;
            }
            if value_flags.contains(&arg) {
                i = (i + 2).min(words.len());
                continue;
            }
            break;
        }
        if let Some(flags) = arg.strip_prefix('-')
            && !flags.is_empty()
        {
            let mut recognized = true;
            let mut takes_next = false;
            for (idx, ch) in flags.char_indices() {
                if short_bool.contains(&ch) {
                    continue;
                }
                if short_val.contains(&ch) {
                    if idx + ch.len_utf8() == flags.len() {
                        takes_next = true;
                    }
                    break;
                }
                recognized = false;
                break;
            }
            if recognized {
                i = if takes_next {
                    (i + 2).min(words.len())
                } else {
                    i + 1
                };
                continue;
            }
            break;
        }
        break;
    }

    if matches!(exe, "timeout" | "flock") && i < words.len() {
        // Consume the duration (e.g. `5`, `10s`, `0.5m`) or the lock file.
        i += 1;
    }
    Some(i)
}

fn reader_args_touch_credentials(
    words: &[String],
    quoted: &[bool],
    credential_stdin: bool,
) -> bool {
    if credential_stdin {
        return true;
    }
    let mut i = 0usize;
    while i < words.len() {
        let word = words[i].as_str();
        if !quoted.get(i).copied().unwrap_or(false)
            && (word.eq_ignore_ascii_case("-path") || word.eq_ignore_ascii_case("-literalpath"))
        {
            if words.get(i + 1).is_some_and(|t| is_credential_file_path(t)) {
                return true;
            }
            i += 2;
            continue;
        }
        if is_credential_file_path(word) {
            return true;
        }
        i += 1;
    }
    false
}

fn find_reads_credentials(args: &[String], credential_stdin: bool) -> bool {
    let runs_reader = args.iter().enumerate().any(|(at, word)| {
        if !matches!(word.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            return false;
        }
        let mut idx = at + 1;
        while let Some(program) = args.get(idx) {
            let exe = exe_name(program);
            match consume_wrapper(&exe, args, idx + 1) {
                Some(next) => idx = next,
                None => return is_file_reader(&exe),
            }
        }
        false
    });
    if !runs_reader {
        return false;
    }
    if credential_stdin || args.iter().any(|word| is_credential_file_path(word)) {
        return true;
    }
    let names: Vec<&str> = args
        .windows(2)
        .filter(|pair| matches!(pair[0].as_str(), "-name" | "-iname"))
        .map(|pair| pair[1].as_str())
        .collect();
    if names
        .iter()
        .any(|name| is_credential_file_path(&format!(".ssh/{name}")))
    {
        return true;
    }
    args.iter()
        .skip_while(|word| word.starts_with('-'))
        .take_while(|word| !word.starts_with('-'))
        .any(|root| {
            let root = root.trim_end_matches(['/', '\\']);
            let folder = root.rsplit(['/', '\\']).next().unwrap_or(root);
            matches!(folder, ".ssh" | ".aws")
                && (names.is_empty()
                    || names.iter().any(|name| {
                        (name.contains(['*', '?', '[']) && !name.ends_with(".pub"))
                            || is_credential_file_path(&format!("{folder}/{name}"))
                    }))
        })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CredReadScan {
    pub matched: bool,
    pub budget_exceeded: bool,
}

impl CredReadScan {
    fn or(self, other: Self) -> Self {
        Self {
            matched: self.matched || other.matched,
            budget_exceeded: self.budget_exceeded || other.budget_exceeded,
        }
    }
}

/// Checks one parsed command, so no quoting is lost by printing it as text.
/// Substitutions inside double quotes are separate commands for the caller.
pub fn command_reads_credentials(seg: &shell::CommandSegment) -> bool {
    rules::CREDENTIAL_DUMP_API.is_match(&seg.words.join(" "))
        || words_read_credentials(seg, 0, false, &Seen::default()).matched
}

fn segment_reads_credentials(
    seg: &shell::CommandSegment,
    depth: usize,
    credential_stdin: bool,
    seen: &Seen,
) -> CredReadScan {
    let mut acc = CredReadScan::default();
    if depth <= MAX_SUBSHELL_DEPTH {
        for sub in &seg.double_quoted_subs {
            acc = acc.or(scan_segments_for_cred_read(
                sub,
                depth + 1,
                credential_stdin,
                seen,
            ));
            if acc.matched {
                return acc;
            }
        }
    }
    acc.or(words_read_credentials(seg, depth, credential_stdin, seen))
}

/// `inherited_stdin` means the enclosing shell already reads a credential file.
fn words_read_credentials(
    seg: &shell::CommandSegment,
    depth: usize,
    inherited_stdin: bool,
    seen: &Seen,
) -> CredReadScan {
    // A redirect may stand anywhere, so its target is noted before the words are
    // read without it by every wrapper, nested shell and reader.
    let redirects_credentials = redirects_credential_stdin(&seg.words, &seg.quoted);
    let credential_stdin = inherited_stdin || redirects_credentials;
    let (words, quoted) = &strip_redirects(&seg.words, &seg.quoted);
    let mut idx = 0usize;
    let mut budget_exceeded = false;

    while idx < words.len() {
        let word = words[idx].as_str();
        let is_q = quoted.get(idx).copied().unwrap_or(false);

        if !is_q {
            let lower = word.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "if" | "then" | "else" | "elif" | "do" | "!" | "while" | "until"
            ) {
                idx += 1;
                continue;
            }
            if is_assignment(word) {
                idx += 1;
                continue;
            }
            if let Some(span) = powershell_assignment_span(words, quoted, idx) {
                idx += span;
                continue;
            }
            if let Some((lhs, rhs)) = word.split_once('=')
                && is_powershell_lhs(lhs)
            {
                if rhs.is_empty() {
                    idx += 1;
                    continue;
                }
                let exe = exe_name(rhs);
                if is_file_reader(&exe) {
                    return CredReadScan {
                        matched: reader_args_touch_credentials(
                            &words[idx + 1..],
                            &quoted[idx + 1..],
                            credential_stdin,
                        ),
                        budget_exceeded,
                    };
                }
            }
        }

        let exe = exe_name(word);
        if let Some(next_idx) = consume_wrapper(&exe, words, idx + 1) {
            if exe == "flock"
                && matches!(
                    words.get(next_idx).map(String::as_str),
                    Some("-c" | "--command")
                )
            {
                if depth >= MAX_SUBSHELL_DEPTH {
                    return CredReadScan {
                        matched: false,
                        budget_exceeded,
                    };
                }
                return words.get(next_idx + 1).map_or(
                    CredReadScan {
                        matched: false,
                        budget_exceeded,
                    },
                    |body| {
                        scan_segments_for_cred_read(body, depth + 1, credential_stdin, seen).or(
                            CredReadScan {
                                matched: false,
                                budget_exceeded,
                            },
                        )
                    },
                );
            }
            idx = next_idx;
            continue;
        }
        if depth < MAX_SUBSHELL_DEPTH {
            match search_programs(&exe, &words[idx + 1..]) {
                None => {
                    return CredReadScan {
                        matched: true,
                        budget_exceeded,
                    };
                }
                Some(programs) => {
                    for body in programs {
                        let sub =
                            scan_segments_for_cred_read(&body, depth + 1, credential_stdin, seen);
                        budget_exceeded |= sub.budget_exceeded;
                        if sub.matched {
                            return CredReadScan {
                                matched: true,
                                budget_exceeded,
                            };
                        }
                    }
                }
            }
        }
        if is_file_reader(&exe) {
            return CredReadScan {
                matched: reader_args_touch_credentials(
                    &words[idx + 1..],
                    &quoted[idx + 1..],
                    credential_stdin,
                ),
                budget_exceeded,
            };
        }
        if exe == "find" {
            return CredReadScan {
                matched: find_reads_credentials(&words[idx + 1..], credential_stdin),
                budget_exceeded,
            };
        }
        if depth < MAX_SUBSHELL_DEPTH
            && let Some(inner) = extract_nested_shell_body(&exe, &words[idx + 1..])
        {
            let sub = scan_segments_for_cred_read(&inner, depth + 1, credential_stdin, seen);
            budget_exceeded |= sub.budget_exceeded;
            if sub.matched {
                return CredReadScan {
                    matched: true,
                    budget_exceeded,
                };
            }
        }
        return CredReadScan {
            matched: false,
            budget_exceeded,
        };
    }
    // `$(< file)` prints the file without a program.
    CredReadScan {
        matched: redirects_credentials,
        budget_exceeded,
    }
}

/// A redirect in the command feeds it a credential file.
fn redirects_credential_stdin(words: &[String], quoted: &[bool]) -> bool {
    let mut i = 0;
    while i < words.len() {
        if redirect_input_target(words, quoted, i).is_some_and(is_credential_file_path) {
            return true;
        }
        i += redirect_span(words, quoted, i).unwrap_or(1);
    }
    false
}

/// Command text passed to a nested shell, such as the body of `bash -c`.
pub(super) fn extract_nested_shell_body(exe: &str, args: &[String]) -> Option<String> {
    if exe == "eval" {
        let args = after_dashes(args);
        return (!args.is_empty()).then(|| args.join(" "));
    }
    if exe == "cmd" {
        let at = args
            .iter()
            .position(|arg| arg.eq_ignore_ascii_case("/c") || arg.eq_ignore_ascii_case("/k"))?;
        return (at + 1 < args.len()).then(|| args[at + 1..].join(" "));
    }
    if is_powershell(exe) {
        return powershell_args(exe, args).text();
    }
    if exe == "su" {
        return su_args(args).shell.text().filter(|text| !text.is_empty());
    }
    if !is_posix_shell(exe) {
        return None;
    }
    shell_args(exe, args).text().filter(|text| !text.is_empty())
}

fn scan_segments_for_cred_read(
    text: &str,
    depth: usize,
    credential_stdin: bool,
    seen: &Seen,
) -> CredReadScan {
    if depth > MAX_SUBSHELL_DEPTH || !seen.insert(depth, credential_stdin, text) {
        return CredReadScan::default();
    }
    let mut acc = CredReadScan::default();
    let mut issue = None;
    let mut budget = shell::Budget::default();
    match shell::lex(text, &mut budget, &mut issue, true, false) {
        Ok(segments) => {
            for seg in &segments {
                acc = acc.or(segment_reads_credentials(
                    seg,
                    depth,
                    credential_stdin,
                    seen,
                ));
                if acc.matched {
                    return acc;
                }
            }
        }
        Err(shell::LexIssue::ParserBudgetExceeded) => acc.budget_exceeded = true,
        Err(_) => {}
    }
    // PowerShell double-quoted trailing backslashes (`"C:\"`), `<#...#>` comments,
    // empty `()` arguments, Unicode blanks or backtick escapes diverge from POSIX lexing.
    if text.contains(['\\', '<', '\x60', '(', '@'])
        || has_powershell_blank(text)
        || matches!(ps_reading(text), Cow::Owned(_))
    {
        let mut ps_issue = None;
        let mut ps_budget = shell::Budget::default();
        match shell::lex(text, &mut ps_budget, &mut ps_issue, true, true) {
            Ok(segments) => {
                for seg in &segments {
                    acc = acc.or(segment_reads_credentials(
                        seg,
                        depth,
                        credential_stdin,
                        seen,
                    ));
                    if acc.matched {
                        return acc;
                    }
                }
            }
            Err(shell::LexIssue::ParserBudgetExceeded) => acc.budget_exceeded = true,
            Err(_) => {}
        }
    }
    acc
}

pub(super) fn matches_credential_read_shell(segment: &str) -> CredReadScan {
    if rules::CREDENTIAL_DUMP_API.is_match(segment) {
        return CredReadScan {
            matched: true,
            budget_exceeded: false,
        };
    }
    scan_segments_for_cred_read(segment, 0, false, &Seen::default())
}
