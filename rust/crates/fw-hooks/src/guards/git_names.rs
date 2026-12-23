//! Finds the names of Git and of shells in a text, before the text is read in full.

use super::bash_escapes::{decode_anywhere, AfterZero};
use super::bash_quotes::{strip_quotes, Heredocs};
use fw_core::threat_patterns::shell_args::{is_posix_shell, is_powershell};

/// How deep commands within a command are read.
pub(super) const MAX_DEPTH: usize = 3;

/// Shells drop these before a letter: Bash and cmd.
pub(super) const ESCAPES: [char; 2] = ['\\', '^'];

/// A text with its line breaks as one kind of shell reads them.
pub(super) struct Form {
    pub text: String,
    /// Whether a shell surely reads the text like this.
    pub exact: bool,
    /// Whether the text lacks its lone carriage returns, or has blanks instead.
    pub changed: bool,
}

/// The ways to read the line breaks of `text`, with the text itself first. A shell joins
/// the lines around a backslash, but not after a comment. Git for Windows also joins
/// lines that end with `\r\n`, and it may drop a lone `\r`.
pub(super) fn forms(text: &str) -> Vec<Form> {
    let mut texts = vec![text.to_owned()];
    if text.contains('\r') {
        // Without lone ones a text has only pairs.
        let pairs = text.replace("\r\n", "\n");
        if pairs.contains('\r') {
            for with in ["", " "] {
                texts.push(pairs.replace('\r', with));
            }
        }
    }
    let mut forms: Vec<Form> = Vec::new();
    for (i, text) in texts.into_iter().enumerate() {
        let windows = text.contains("\\\r\n");
        let changed = i > 0;
        let joined = text.replace("\\\r\n", "").replace("\\\n", "");
        let mut others = vec![(joined, windows)];
        if windows {
            others.push((text.replace("\r\n", "\n"), true));
        }
        others.insert(0, (text, true));
        for (text, exact) in others {
            if !forms.iter().any(|form| form.text == text) {
                forms.push(Form {
                    text,
                    exact: exact && !changed,
                    changed,
                });
            }
        }
    }
    forms
}

pub(super) fn is_git(program: &str) -> bool {
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    base.eq_ignore_ascii_case("git") || base.eq_ignore_ascii_case("git.exe")
}

fn ends_name(c: char) -> bool {
    c.is_whitespace() || ";|&(){}<>`'\"\0".contains(c)
}

fn named(text: &str) -> bool {
    text.split(ends_name).any(is_git)
}

/// Whether a zero byte cuts a word that starts like the name of Git. The rest of the name
/// may follow the closing quote.
fn cut_name(text: &str) -> bool {
    text.match_indices('\0').any(|(at, _)| {
        let word = text[..at].rsplit(ends_name).next().unwrap_or_default();
        let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
        base.eq_ignore_ascii_case("g") || base.eq_ignore_ascii_case("gi")
    })
}

/// Whether `text` names Git once its quotes and escapes are gone, wherever they stand.
/// The text may hold a command for another shell, with quotes of its own.
pub(super) fn names_git(text: &str) -> bool {
    if named(text) {
        return true;
    }
    if !text.contains(['\'', '"']) && !text.contains(ESCAPES) {
        return false;
    }
    // Shells drop quotes and backslashes in a name, as in `g""it`.
    let bare = |text: &str| {
        let text = text.replace("$'", "'").replace("$\"", "\"");
        text.replace(['\'', '"'], "")
    };
    let either =
        |text: String, found: fn(&str) -> bool| found(&text) || found(&text.replace(ESCAPES, ""));
    let decoded = |after_zero| bare(&decode_anywhere(text, after_zero));
    either(bare(text), named)
        || (text.contains('$')
            && (either(decoded(AfterZero::ToQuote), named)
                || either(decoded(AfterZero::ToBareQuote), named)
                || either(decoded(AfterZero::Kept), cut_name)))
}

/// Whether quotes, escapes or line breaks can hide the name of Git in `text`.
fn may_hide_git(text: &str) -> bool {
    let coded = |(at, _): (usize, &str)| {
        let next = text[at + 1..].chars().next();
        next.is_some_and(|c| "xuUc01234567".contains(c))
    };
    if text.contains('$') && text.match_indices('\\').any(coded) {
        return true;
    }
    let mut last = ['\0'; 3];
    text.chars()
        .filter(|c| !"'\"\\^$\r\n".contains(*c))
        .any(|c| {
            last = [last[1], last[2], c.to_ascii_lowercase()];
            last == ['g', 'i', 't']
        })
}

/// Whether a command in `text` may run Git.
pub(super) fn mentions_git(text: &str) -> bool {
    if named(text) {
        return true;
    }
    if !may_hide_git(text) {
        return false;
    }
    forms(text).into_iter().any(|form| {
        names_git(&form.text)
            || [Heredocs::Ignored, Heredocs::Text, Heredocs::Commands]
                .into_iter()
                .any(|heredocs| {
                    // Each nested command drops one level of quotes.
                    let mut text = form.text.clone();
                    (0..=MAX_DEPTH).any(|_| {
                        text = strip_quotes(&text, heredocs);
                        named(&text)
                    })
                })
    })
}

/// Whether a command in `text` may run what it reads from its input, or another text.
pub(super) fn runs_text(text: &str) -> bool {
    let text = strip_quotes(text, Heredocs::Ignored);
    text.split(|c: char| ";|&(){}<>`\n".contains(c))
        .any(|part| {
            let mut before = "then";
            part.split_whitespace().any(|word| {
                let last = std::mem::replace(&mut before, word);
                let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
                let name = name.to_ascii_lowercase();
                let name = name.strip_suffix(".exe").unwrap_or(&name);
                let shell = is_posix_shell(name)
                    || is_powershell(name)
                    || matches!(
                        name,
                        "su" | "sudo"
                            | "doas"
                            | "wsl"
                            | "ssh"
                            | "cmd"
                            | "eval"
                            | "source"
                            | "xargs"
                    )
                    || word.trim_start_matches('$') == "SHELL";
                // `git add .` names a folder.
                let starts = matches!(
                    last,
                    "if" | "then" | "else" | "elif" | "while" | "until" | "do" | "!" | "time"
                ) || matches!(last, "command" | "builtin" | "exec" | "env");
                shell || (word == "." && starts)
            })
        })
}
