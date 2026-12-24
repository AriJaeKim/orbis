//! Finds the names of Git and of shells in a text, before the text is read in full.

use super::bash_escapes::{decode_anywhere, AfterZero};
use super::bash_quotes::{is_assignment, requote, strip_quotes, Heredocs, Rules};
use super::powershell::{self, suspects, Extent};
use super::protected_branches::may_be_git;
use super::redirects::{drop_redirects, Reading, HERE_STRING};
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
    text.split(ends_name).any(is_git) || (names_cmd(text) && named_in_cmd(text))
}

/// Whether `cmd` may read a part of `text`.
fn names_cmd(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("cmd") || text.contains("comspec")
}

/// Like `named`, but as `cmd` reads names. `@`, `,` and `=` end one, and the switch before it needs
/// no blank, as in `/cgit`.
fn named_in_cmd(text: &str) -> bool {
    let ends = |c: char| ends_name(c) || "@,=".contains(c);
    text.split(ends).any(|word| {
        let glued = word
            .rsplit('/')
            .next()
            .filter(|name| name.len() < word.len());
        let glued = glued.and_then(|name| name.strip_prefix(['c', 'C', 'k', 'K', 'r', 'R']));
        is_git(word) || glued.is_some_and(is_git)
    })
}

/// Whether a zero byte cuts a word that is the name of Git or starts like it. The rest of
/// the name may follow the closing quote.
fn cut_name(text: &str) -> bool {
    text.match_indices('\0').any(|(at, _)| {
        let word = text[..at].rsplit(ends_name).next().unwrap_or_default();
        let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
        let base = base.to_ascii_lowercase();
        !base.is_empty() && "git.exe".starts_with(&base)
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

/// Like `names_git`, but the name may also stand on two lines.
pub(super) fn joins_git(text: &str) -> bool {
    forms(text).iter().any(|form| names_git(&form.text))
}

/// Whether quotes, escapes or line breaks can hide the name of Git in `text`.
fn may_hide_git(text: &str) -> bool {
    let coded = |(at, _): (usize, &str)| {
        let next = text[at + 1..].chars().next();
        next.is_some_and(|c| "xuUc01234567".contains(c))
    };
    if text.contains('$') && text.match_indices('\\').any(coded) || text.contains("`u{") {
        return true;
    }
    // PowerShell joins the two in `'g' + ('it')`.
    let joins = text.contains('+');
    let mut last = ['\0'; 3];
    text.chars()
        .filter(|c| {
            !"'\"\\^$`\r\n\u{2018}\u{2019}\u{201a}\u{201b}\u{201c}\u{201d}\u{201e}".contains(*c)
                && !(joins && (c.is_whitespace() || "+()".contains(*c)))
        })
        .any(|c| {
            last = [last[1], last[2], c.to_ascii_lowercase()];
            last == ['g', 'i', 't']
        })
}

/// Whether texts around a `+` make the name of Git, as in `('g' + 'it').Trim()`.
pub(super) fn adds_git(text: &str) -> bool {
    if !text.contains('+') {
        return false;
    }
    let (mut plain, mut quote, mut joins) = (String::with_capacity(text.len()), None, false);
    for c in text.chars() {
        // PowerShell takes the curly ones for these.
        let kind = match c {
            '\u{2018}'..='\u{201b}' => '\'',
            '\u{201c}'..='\u{201e}' => '"',
            _ => c,
        };
        let blank = c.is_whitespace() || matches!(c, '(' | ')');
        match quote {
            Some(open) if open == kind => quote = None,
            Some(_) => plain.push(c),
            None if matches!(kind, '\'' | '"') => (quote, joins) = (Some(kind), false),
            None if c == '+' => {
                plain.truncate(plain.trim_end_matches('\0').len());
                joins = true;
            }
            None if blank && joins => {}
            // This ends a name, as does the dot of a member.
            None if blank || c == '.' => plain.push('\0'),
            None => plain.push(c),
        }
    }
    plain.split(|c| ends_name(c) || c == ',').any(is_git)
}

/// Whether only running `line` tells the name of its program, and that may be Git with a verb.
fn may_start_git(line: &str) -> bool {
    let quoted = line
        .strip_prefix('\'')
        .and_then(|line| line.split_once('\''));
    quoted.is_some_and(|(name, args)| {
        let verb = |word: &str| matches!(word, "push" | "commit");
        name.contains(powershell::UNKNOWN) && may_be_git(name) && args.split(' ').any(verb)
    })
}

/// Whether a command in `text` may run Git.
pub(super) fn mentions_git(text: &str) -> bool {
    if named(text) {
        return true;
    }
    let acts = text.contains("push") || text.contains("commit");
    if !may_hide_git(text) && !(acts && text.contains(['(', '|'])) {
        return false;
    }
    // Such as `$a=git push` and g`it, which only PowerShell reads as Git.
    let mut powershell = powershell::commands(text).into_iter();
    if powershell.any(|(commands, extent)| match extent {
        Extent::Part => true,
        Extent::Unclear | Extent::Broken if adds_git(text) => true,
        // Such as `iex ('g{0} push' -f 'it')`.
        Extent::Unclear if acts => true,
        // Such as `& ('g{0}' -f 'it') push`.
        _ if acts && commands.lines().any(may_start_git) => true,
        Extent::Broken if suspects(text).is_none_or(|found| !found.is_empty()) => true,
        _ => named(&commands),
    }) {
        return true;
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

/// Stands for a blank or an operator within quotes.
const QUOTED: char = '\u{e001}';

/// Whether `word` names a program that runs what it reads, as in `/bin/sh` and `${SHELL}`.
fn names_shell(word: &str) -> bool {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    let variable = word.trim_start_matches('$');
    let end = variable.find(|c: char| c != '_' && !c.is_ascii_alphanumeric());
    is_posix_shell(name)
        || is_powershell(name)
        || matches!(
            name,
            "su" | "sudo" | "doas" | "wsl" | "ssh" | "cmd" | "eval" | "source" | "xargs"
        )
        || matches!(
            &variable[..end.unwrap_or(variable.len())],
            "SHELL" | "BASH" | "BASH_ARGV0"
        )
}

/// Whether `word` is the name of the running shell, as in `$0` and `${0}`.
pub(super) fn names_self(word: &str) -> bool {
    let name = word.strip_prefix("${0").or_else(|| word.strip_prefix("$0"));
    name.is_some_and(|rest| !rest.starts_with(|c: char| c == '_' || c.is_ascii_alphanumeric()))
}

/// Whether a command with these words may run what it reads from its input, or another text.
pub(super) fn runs_words<'a>(words: impl IntoIterator<Item = &'a str>) -> bool {
    let mut words = words.into_iter();
    // Whether the next word is a command. `git add .` names a folder.
    let mut starts = true;
    while let Some(word) = words.next() {
        if word == HERE_STRING {
            words.next();
            continue;
        }
        let blank = |c: char| c.is_whitespace() || c == QUOTED || ";|&(){}<>`".contains(c);
        if (word == "." && starts) || names_self(word) || word.split(blank).any(names_shell) {
            return true;
        }
        let keyword = matches!(
            word,
            "if" | "then" | "else" | "elif" | "while" | "until" | "do" | "!" | "time" | "coproc"
        ) || matches!(word, "command" | "builtin" | "exec" | "env");
        starts = keyword || (starts && (word.starts_with('-') || is_assignment(word)));
    }
    false
}

/// Whether a command in `text` may be a program that runs its input, but not as a shell does.
pub(super) fn names_interpreter(text: &str) -> bool {
    let breaks = |c: char| c.is_whitespace() || ";|&(){}<>`'\"".contains(c);
    text.split(breaks).any(|word| {
        let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
        let name = name.to_ascii_lowercase();
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        // Such as `python3.12`.
        let name = name.trim_end_matches(|c: char| c == '.' || c.is_ascii_digit());
        matches!(
            name,
            "python"
                | "pythonw"
                | "pypy"
                | "py"
                | "node"
                | "nodejs"
                | "deno"
                | "bun"
                | "perl"
                | "ruby"
                | "php"
                | "lua"
                | "tclsh"
                | "expect"
                | "osascript"
                | "rscript"
                | "julia"
                | "groovy"
                | "swift"
                | "elixir"
                | "uv"
                | "tsx"
                | "ts-node"
        ) || (matches!(name, "awk" | "gawk" | "mawk" | "nawk") && text.contains("-f"))
    })
}

/// Whether a script for such a program may start others. Many only write text that names Git.
pub(super) fn starts_programs(script: &str) -> bool {
    let script = script.to_ascii_lowercase();
    let ways = [
        "system",
        "exec",
        "spawn",
        "popen",
        "subprocess",
        "`",
        "qx",
        "%x",
        "run",
        "$(",
        "fork",
        "passthru",
        "proc_open",
        "io.read",
        "io.foreach",
        "io.binread",
        "shell script",
        "getline",
        // Ruby and Perl run what stands before or after a `|` in the name of a file.
        "open(",
        "open ",
        // `awk` has `print a | "sh"`.
        "| \"",
    ];
    ways.iter().any(|way| script.contains(way))
}

/// Whether a command in `text` may run what it reads from its input, or another text.
pub(super) fn runs_text(text: &str) -> bool {
    let (bash, heredocs) = (true, Heredocs::Ignored);
    let text = drop_redirects(&requote(text, Rules { bash, heredocs }).0, Reading::Bash).0;
    // Each quote within quotes is `'"'"'`.
    let (mut plain, mut open) = (String::with_capacity(text.len()), false);
    // The brace of `${0}` starts no group.
    let text = text.replace("'\"'\"'", "").replace("${0", "$0");
    for c in text.chars() {
        let breaks = c.is_whitespace() || ";|&(){}<>`".contains(c);
        match c {
            '\'' => open = !open,
            _ if open && breaks => plain.push(QUOTED),
            _ => plain.push(c),
        }
    }
    plain
        .split(|c: char| ";|&(){}<>`\n".contains(c))
        .any(|part| runs_words(part.split_whitespace()))
}
