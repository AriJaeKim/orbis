//! Bounded second passes over a command segment: programs that quotes or
//! comments may hide, and commands passed to nested shells or search programs.

#![forbid(unsafe_code)]

use std::cell::Cell;

use super::{
    cred_read::{MAX_SUBSHELL_DEPTH, exe_name, extract_nested_shell_body},
    matchers::tokenize,
    segments::split_command_segments,
    shell,
    shell_helpers::has_powershell_blank,
    words::{search_programs, word_views},
};

/// Offset just after the first apostrophe inside a word, as in `don't`.
fn after_prose_apostrophe(text: &str) -> Option<usize> {
    text.as_bytes()
        .windows(2)
        .position(|w| w[0].is_ascii_alphanumeric() && w[1] == b'\'')
        .map(|at| at + 2)
}

/// Work left for scanning one segment again: from each program name, over each
/// program's arguments and inside nested shells. It grows with the segment, so
/// repeated names cost linear time. Callers report a match when it runs out,
/// so padding cannot hide a command.
pub(super) struct ScanWork(Cell<usize>);

impl ScanWork {
    const PER_BYTE: usize = 64;
    const MIN_BYTES: usize = 256;

    pub(super) fn new(segment: &str) -> Self {
        Self(Cell::new(
            Self::PER_BYTE * segment.len().max(Self::MIN_BYTES),
        ))
    }

    /// Pay for scanning `units` bytes or words. False when too little is left.
    pub(super) fn spend(&self, units: usize) -> bool {
        let left = self.0.get().checked_sub(units);
        self.0.set(left.unwrap_or(0));
        left.is_some()
    }
}

/// Runs `check` on the words after each program name that a comment, an unclosed
/// quote or a prose apostrophe may hide from the first pass.
pub(super) fn any_hidden_program(
    text: &str,
    lower: &str,
    names: &[&str],
    comment_or_unclosed: bool,
    work: &ScanWork,
    check: &dyn Fn(&[String]) -> bool,
) -> bool {
    let from = if comment_or_unclosed {
        Some(0)
    } else {
        after_prose_apostrophe(text)
    };
    let Some(from) = from else {
        return false;
    };
    command_boundary_offsets(lower, names)
        .into_iter()
        .filter(|&pos| pos >= from)
        .any(|pos| {
            let rest = &text[pos..];
            !work.spend(rest.len())
                || tokenize(rest).is_some_and(|views| views.iter().any(|words| check(words)))
        })
}

fn command_boundary_offsets(lower: &str, names: &[&str]) -> Vec<usize> {
    let bytes = lower.as_bytes();
    let mut offsets = Vec::new();
    for (i, ch) in lower.char_indices() {
        if !ch.is_ascii_alphabetic() {
            continue;
        }
        let prev_ok = i == 0
            || (!bytes[i - 1].is_ascii_alphanumeric() && !matches!(bytes[i - 1], b'_' | b'-'));
        if !prev_ok {
            continue;
        }
        for &name in names {
            if lower[i..].starts_with(name) {
                let mut end = i + name.len();
                if lower[end..].starts_with(".exe") {
                    end += 4;
                }
                let next_ok = end == bytes.len()
                    || (!bytes[end].is_ascii_alphanumeric() && !matches!(bytes[end], b'_' | b'-'));
                if next_ok {
                    offsets.push(i);
                    break;
                }
            }
        }
    }
    offsets
}

/// Runs `check` on the commands that `segment` passes to nested shells and searches.
pub(super) fn any_nested_command(
    segment: &str,
    depth: usize,
    work: &ScanWork,
    check: &dyn Fn(&str, usize) -> bool,
) -> bool {
    if depth >= MAX_SUBSHELL_DEPTH {
        return false;
    }
    let mut budget = shell::Budget::default();
    let Ok(commands) = shell::lex(segment, &mut budget, &mut None, true, false) else {
        return false;
    };
    let runs = |body: &str| {
        !work.spend(body.len())
            || split_command_segments(body)
                .iter()
                .any(|part| check(part, depth + 1))
    };
    let blanks = has_powershell_blank(segment);
    // A PowerShell escape or here-string can hide a substitution from a POSIX shell.
    if blanks || segment.contains(['@', '\x60', '\\']) || segment.contains("<#") {
        let mut budget = shell::Budget::default();
        let commands = shell::lex(segment, &mut budget, &mut None, true, true).unwrap_or_default();
        let mut subs = commands
            .iter()
            .flat_map(|command| &command.double_quoted_subs);
        if subs.any(|body| runs(body)) {
            return true;
        }
        // Its blanks hide where the arguments of a program start.
        let mut commands = commands.iter().filter(|_| blanks);
        if commands.any(|command| any_program_argument(&command.words, work, &runs)) {
            return true;
        }
    }
    commands.iter().any(|command| {
        command.double_quoted_subs.iter().any(|body| runs(body))
            || word_views(&command.words, &command.quoted)
                .iter()
                .any(|words| any_program_argument(words, work, &runs))
    })
}

/// Runs `check` on the command lines that programs in `words` are told to start.
fn any_program_argument(words: &[String], work: &ScanWork, check: &dyn Fn(&str) -> bool) -> bool {
    words.iter().enumerate().any(|(at, word)| {
        let (exe, args) = (exe_name(word), &words[at + 1..]);
        if matches!(exe.as_str(), "rg" | "git") {
            return !work.spend(args.len())
                || search_programs(&exe, args)
                    .is_none_or(|programs| programs.iter().any(|program| check(program)));
        }
        extract_nested_shell_body(&exe, args).is_some_and(|body| check(&body))
    })
}
