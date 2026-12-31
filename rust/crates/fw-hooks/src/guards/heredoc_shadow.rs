//! Shell state that makes a heredoc body more than data: redefined command names, and open
//! groups or loops whose output is piped later. Both keep a body visible to inspection.
#![forbid(unsafe_code)]

use super::heredoc::{self, find_heredoc_close, parse_heredoc_operator};
use super::{
    ansi_c, fetch_exec, lex_words, redirects, shell, windows_hardline as win, wrappers, Failure,
};
use regex::Regex;
use std::sync::OnceLock;

const MAX_NESTING: usize = 32;
/// Bytes read while looking for the end of each `${...}`.
const MAX_PARAM_STEPS: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Until {
    End,
    Paren,
    Quote,
}

/// Copy shell text without comments, heredoc bodies, and substitution bodies. A substitution
/// runs in its own shell, so nothing it defines changes the commands around it.
fn own_code(
    text: &str,
    mut i: usize,
    until: Until,
    nesting: usize,
    steps: &mut usize,
    out: &mut Option<String>,
) -> Result<usize, Failure> {
    if nesting > MAX_NESTING {
        return Err(Failure::ParserBudgetExceeded);
    }
    let bytes = text.as_bytes();
    let quoted = until == Until::Quote;
    let (mut depth, mut pending) = (0usize, Vec::new());
    let emit = |out: &mut Option<String>, part: &str| {
        if let Some(out) = out {
            out.push_str(part);
        }
    };
    while i < bytes.len() {
        let rest = &text[i..];
        let substitution = rest.starts_with("$(") || (!quoted && rest.starts_with("<("));
        let end = match bytes[i] {
            b'\\' => i + 1 + rest[1..].chars().next().map_or(0, char::len_utf8),
            b'"' if quoted => {
                emit(out, "\"");
                return Ok(i + 1);
            }
            b'"' => {
                emit(out, "\"");
                i = own_code(text, i + 1, Until::Quote, nesting + 1, steps, out)?;
                continue;
            }
            b'\'' if !quoted => rest[1..].find('\'').map_or(bytes.len(), |at| i + at + 2),
            b'`' => {
                emit(out, "$");
                i += 1;
                while i < bytes.len() && bytes[i] != b'`' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(bytes.len());
                while !text.is_char_boundary(i) {
                    i += 1;
                }
                continue;
            }
            b'$' if ansi_c::skip_dollar(text, i, true).is_some() => {
                ansi_c::skip_dollar(text, i, true).unwrap_or(i + 1)
            }
            _ if substitution => {
                emit(out, "$");
                i = own_code(text, i + 2, Until::Paren, nesting + 1, steps, &mut None)?;
                continue;
            }
            b'$' if !quoted && rest.starts_with("${") => {
                match lex_words::param(text, i + 1, false, false, steps)? {
                    // Its substitutions run in their own shell.
                    Some(param) if !param.bodies.is_empty() => {
                        emit(out, "$");
                        i = param.end + 1;
                        continue;
                    }
                    Some(param) => param.end + 1,
                    None => i + 2,
                }
            }
            b'#' if !quoted && ansi_c::is_shell_comment_start(text, i) => {
                i += rest.find('\n').unwrap_or(rest.len());
                continue;
            }
            b'(' if !quoted => {
                depth += 1;
                i + 1
            }
            b')' if until == Until::Paren && depth == 0 => return Ok(i + 1),
            b')' if !quoted => {
                depth = depth.saturating_sub(1);
                i + 1
            }
            b'<' if !quoted && rest.starts_with("<<<") => i + 3,
            b'<' if !quoted && rest.starts_with("<<") => match parse_heredoc_operator(text, i) {
                Some(op) => {
                    let end = op.end;
                    pending.push(op);
                    end
                }
                None => i + 2,
            },
            b'\n' if !pending.is_empty() => {
                emit(out, "\n");
                i += 1;
                for op in pending.drain(..) {
                    let close = find_heredoc_close(
                        text,
                        i,
                        &op.delimiter,
                        op.strip_tabs,
                        !op.quoted,
                        None,
                    )?;
                    i = close.unwrap_or(bytes.len());
                }
                continue;
            }
            _ => i + rest.chars().next().map_or(1, char::len_utf8),
        };
        emit(out, &text[i..end.min(bytes.len())]);
        i = end;
    }
    Ok(bytes.len())
}

fn code_only(text: &str) -> Result<String, Failure> {
    let mut out = Some(String::with_capacity(text.len()));
    let mut steps = MAX_PARAM_STEPS;
    own_code(text, 0, Until::End, 0, &mut steps, &mut out)?;
    Ok(out.unwrap_or_default())
}

/// Whether the command defines functions or aliases, runs text that could, or changes how
/// names resolve. `cat` and `grep` may then run their input.
pub(super) fn redefines_commands(command: &str) -> Result<bool, Failure> {
    static FUNCTION: OnceLock<Regex> = OnceLock::new();
    if !command.contains("<<") {
        return Ok(false);
    }
    let code = code_only(command)?;
    let function = FUNCTION.get_or_init(|| {
        Regex::new(r#"[^\s;|&()<>'"`$=]\s*\(\s*\)|\bfunction\s+[^\s;|&]"#).unwrap()
    });
    if function.is_match(&heredoc::mask_simple_quotes(&code)) {
        return Ok(true);
    }
    Ok(shell::split_lenient(&code, false)?
        .iter()
        .any(|words| changes_shell(redirects::plain(words), words)))
}

fn changes_shell(plain: &[String], all: &[String]) -> bool {
    let changes_lookup = |word: &String| {
        let name = word.split('=').next().unwrap_or("").trim_end_matches('+');
        matches!(
            name,
            "PATH" | "BASH_ENV" | "ENV" | "LD_PRELOAD" | "LD_LIBRARY_PATH"
        ) && (name.len() < word.len() || matches!(name, "PATH" | "BASH_ENV"))
            || name.starts_with("DYLD_")
            || word.starts_with("BASH_FUNC_")
    };
    if plain.iter().any(changes_lookup) {
        return true;
    }
    let mut words = plain;
    while let Some((first, rest)) = words.split_first() {
        if first == "coproc" || (first == "exec" && rest.is_empty() && all.len() > plain.len()) {
            return true;
        }
        words = match wrappers::keywords(words) {
            0 if wrappers::is_env_assignment(first) => rest,
            0 => break,
            count => &words[count..],
        };
    }
    let Some((program, _)) = wrappers::peel_wrappers(plain) else {
        return false;
    };
    program.contains('$')
        || matches!(
            win::normalize_exe(program).as_str(),
            "alias"
                | "eval"
                | "source"
                | "."
                | "builtin"
                | "enable"
                | "hash"
                | "trap"
                | "shopt"
                | "mkfifo"
                | "mknod"
        )
}

/// Groups, subshells, and compound commands left open by the text read so far.
#[derive(Default)]
pub(super) struct Compounds {
    keywords: usize,
    parens: usize,
    braces: usize,
    /// `case` patterns close parentheses that nothing opened.
    saw_case: bool,
}

impl Compounds {
    /// Read the next command line. Returns whether any part of it is inside a compound.
    pub(super) fn read(&mut self, line: &str) -> Result<bool, Failure> {
        let mut inside = self.is_open();
        let code = heredoc::mask_simple_quotes(&code_only(line)?);
        let mut before = ' ';
        let mut chars = code.chars().peekable();
        while let Some(c) = chars.next() {
            let starts_word = before.is_whitespace() || ";|&()".contains(before);
            match c {
                '(' => self.parens += 1,
                ')' => self.parens = self.parens.saturating_sub(1),
                '{' if starts_word && chars.peek().is_none_or(|n| n.is_whitespace()) => {
                    self.braces += 1;
                }
                '}' if starts_word => self.braces = self.braces.saturating_sub(1),
                _ => {}
            }
            inside |= self.is_open();
            before = c;
        }
        for words in shell::split_lenient(&code, false)? {
            self.saw_case |= words.iter().any(|w| w == "case");
            let (closed, opened) = fetch_exec::compound_edges(&words);
            self.keywords = self.keywords.saturating_sub(closed) + opened;
            inside |= self.is_open();
        }
        Ok(inside)
    }

    fn is_open(&self) -> bool {
        self.saw_case || self.keywords + self.parens + self.braces > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_code_drops_bodies_and_comments() {
        let text =
            "a \"b $(cat <<'X'\nsay \"hi\" ) f()\nX\n) c\" # it's\nd <<E 'q'\nbody\nE\ne $(f) `g`";
        assert_eq!(code_only(text).unwrap(), "a \"b $ c\" \nd <<E 'q'\ne $ $");
    }

    #[test]
    fn names_can_be_redefined_outside_bodies_only() {
        for text in [
            "f() { sh; }; cat <<'E'\nE\n",
            "function f { sh; }; cat <<'E'\nE\n",
            "'al'ias tr=sh; cat <<'E'\nE\n",
            "export 'PATH=/x'; cat <<'E'\nE\n",
            "exec > >(sh)\ncat <<'E'\nE\n",
            "$x\ncat <<'E'\nE\n",
        ] {
            assert!(redefines_commands(text).unwrap(), "{text:?}");
        }
        for text in [
            "cat <<'E'\nf() { eval; }\nPATH=/x\nE\n",
            "echo 'f() eval' \"alias x=y\"; cat <<'E'\nE\n",
            "x=$PATH; echo $PATH; cat <<'E'\nE\n",
            "gh api -f body=\"$(cat <<'E'\nsay \"f()\"\neval it's\nE\n)\"",
        ] {
            assert!(!redefines_commands(text).unwrap(), "{text:?}");
        }
    }
}
