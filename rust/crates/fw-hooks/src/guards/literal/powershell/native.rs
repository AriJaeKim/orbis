//! How Windows PowerShell passes arguments to a program, which is not always as they are.

use super::statement::Link;
use super::{is_dash, UNKNOWN};
use crate::guards::literal::cmd;

/// Whether PowerShell may stop to parse at a `--%` in quotes. It does so after the name of a
/// command, and after a parameter that follows such an argument. No real command needs this.
pub(super) fn may_stop<'a>(words: impl Iterator<Item = &'a str>) -> bool {
    let mut rest = words
        .enumerate()
        .skip_while(|(_, word)| !word.starts_with("--%"));
    match rest.next() {
        Some((at, _)) => at == 0 || rest.any(|(_, word)| word.starts_with(is_dash)),
        None => false,
    }
}

/// Puts the parts of each list in `words` together, as in `a,b`.
pub(super) fn join(words: Vec<(Link, String)>) -> Vec<String> {
    let mut out = Vec::new();
    let mut words = words.into_iter().peekable();
    while let Some((_, word)) = words.next() {
        let (mut list, mut gap) = (vec![word], false);
        while let Some((link, word)) =
            words.next_if(|(link, _)| matches!(link, Link::Comma | Link::Gap))
        {
            gap |= link == Link::Gap;
            list.push(word);
        }
        if gap {
            out.append(&mut list);
        } else {
            out.push(list.join(","));
        }
    }
    out
}

/// Reads a command line as most programs for Windows do.
pub(in crate::guards) fn split(line: &str) -> Vec<String> {
    let (mut words, mut word, mut quoted) = (Vec::new(), None::<String>, false);
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if !quoted && c.is_ascii_whitespace() {
            words.extend(word.take());
            continue;
        }
        let word = word.get_or_insert_with(String::new);
        match c {
            '\\' => {
                let mut count = 1;
                while chars.next_if_eq(&'\\').is_some() {
                    count += 1;
                }
                // Only before a quote does one escape the next.
                let quote = chars.peek() == Some(&'"');
                let kept = if quote { count / 2 } else { count };
                word.extend(std::iter::repeat_n('\\', kept));
                if quote && count % 2 == 1 {
                    word.extend(chars.next());
                }
            }
            '"' if quoted && chars.next_if_eq(&'"').is_some() => word.push('"'),
            '"' => quoted = !quoted,
            _ => word.push(c),
        }
    }
    words.extend(word);
    words
}

/// Whether PowerShell puts quotes around `arg`. It does not escape the ones in it.
pub(in crate::guards) fn needs_quotes(arg: &str) -> bool {
    let (mut quoted, mut before) = (false, ' ');
    arg.chars().any(|c| {
        quoted ^= c == '"' && before != '\\';
        before = c;
        c.is_whitespace() && !quoted
    })
}

/// The arguments that a program gets for `args`.
pub(super) fn pass(args: &[String]) -> Vec<String> {
    let mut line = String::new();
    for arg in args.iter().filter(|arg| !arg.is_empty()) {
        let quote = if needs_quotes(arg) { "\"" } else { "" };
        line.extend([" ", quote, arg, quote]);
    }
    // The line ends at the first zero byte.
    split(line.split('\0').next().unwrap_or_default())
}

/// Writes a command, and again as the program gets it if that differs.
pub(super) fn write_passed(words: &[String], out: &mut String) {
    write(words, out);
    let (program, args) = words.split_at(1);
    let passed = pass(args);
    // `cmd` gets the whole line, so it needs them as they are.
    if passed != args && !cmd::is_cmd(&program[0]) {
        write(&[program, &passed].concat(), out);
    }
}

/// Writes a command with quotes that all shells read in the same way.
pub(in crate::guards) fn write(words: &[String], out: &mut String) {
    for (i, word) in words.iter().enumerate() {
        out.push_str(if i > 0 { " " } else { "" });
        let plain = |c: char| c.is_ascii_alphanumeric() || "_./:=@%+,-".contains(c);
        if !word.is_empty() && word.chars().all(plain) {
            out.push_str(word);
        } else {
            let word = word.replace('\0', UNKNOWN).replace('\'', "'\"'\"'");
            out.extend(["'", &word, "'"]);
        }
    }
    out.push('\n');
}
