//! Pure character/token classification helpers for `threat_patterns::shell`.
#![forbid(unsafe_code)]

use std::str::Chars;

use super::{
    braces::Braces,
    shell::{Budget, CLOSE_BRACE, LexIssue, OPEN_BRACE},
    words::{is_paren_control_keyword, is_powershell_lhs},
};

pub(super) fn is_invisible(c: char, prev: Option<char>) -> bool {
    match c {
        // A presentation selector after an emoji is ordinary display text.
        '\u{fe0e}' | '\u{fe0f}'
            if matches!(
                prev,
                Some('\u{2600}'..='\u{27bf}' | '\u{1f000}'..='\u{1faff}')
            ) =>
        {
            false
        }
        '\u{ad}'
        | '\u{034f}'
        | '\u{61c}'
        | '\u{115f}'..='\u{1160}'
        | '\u{17b4}'..='\u{17b5}'
        | '\u{180e}'
        | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}'
        | '\u{2800}'
        | '\u{3164}'
        | '\u{fe00}'..='\u{fe0f}'
        | '\u{feff}'
        | '\u{ffa0}'
        | '\u{fff9}'..='\u{fffb}'
        | '\u{e0000}'..='\u{e007f}'
        | '\u{e0100}'..='\u{e01ef}' => true,
        _ => false,
    }
}

/// Ends a word. POSIX shells split words only at these three characters, so `\r#` and
/// `\x0c#` are ordinary text. PowerShell splits at any Unicode white space.
pub(super) fn is_blank(c: char, posix: bool, powershell: bool) -> bool {
    if posix {
        matches!(c, ' ' | '\t' | '\n')
    } else if powershell {
        c.is_whitespace()
    } else {
        c.is_ascii_whitespace()
    }
}

/// `text` has a character that splits words only in PowerShell, as in `pwsh\u{a0}-c`.
pub(super) fn has_powershell_blank(text: &str) -> bool {
    text.chars()
        .any(|c| c.is_whitespace() && !is_blank(c, true, false))
}

/// The blank or operator `c` also ends the command, not only a word in it.
pub(super) fn ends_command(c: char) -> bool {
    !c.is_whitespace() || matches!(c, '\n' | '\r')
}

pub(super) fn empty_paren_ahead(rest: &str) -> bool {
    rest.trim_start_matches([' ', '\t']).starts_with(')')
}

/// `before` ends with a brace, with nothing but joined line breaks after it.
pub(super) fn after_brace(before: &str) -> bool {
    before.trim_end_matches("\\\n").ends_with(['{', '}'])
}

/// Redirect operator starting at `c`, given the next two characters.
pub(super) fn redirect_op(
    c: char,
    next: Option<char>,
    after: Option<char>,
    powershell: bool,
) -> Option<&'static str> {
    Some(match (c, next) {
        ('&', Some('>')) if !powershell => {
            if after == Some('>') {
                "&>>"
            } else {
                "&>"
            }
        }
        ('>', Some('|')) => ">|",
        ('>', Some('>')) => ">>",
        // PowerShell merges streams only with a digit, as in `2>&1`.
        ('>', Some('&')) if !powershell || after.is_some_and(|v| v.is_ascii_digit()) => ">&",
        ('>', _) => ">",
        ('<', Some('<')) => match after {
            Some('<') => "<<<",
            Some('-') => "<<-",
            _ => "<<",
        },
        ('<', Some('&')) if !powershell => "<&",
        ('<', Some('>')) => "<>",
        ('<', _) => "<",
        _ => return None,
    })
}

/// `word` directly before `<` or `>` names the descriptor or stream to redirect.
/// Bash accepts any int, and `{name}` as read by [`named_descriptor`].
/// PowerShell has streams 1 to 6 and `*` for all of them.
pub(super) fn is_descriptor(word: &str, powershell: bool) -> bool {
    if powershell {
        return matches!(word, "*" | "1" | "2" | "3" | "4" | "5" | "6");
    }
    word.starts_with('{')
        || (word.bytes().all(|b| b.is_ascii_digit()) && word.parse::<i32>().is_ok())
}

/// Bash's `{name}` or `{name[subscript]}` directly before `<` or `>`, which stores
/// a new descriptor in that variable. `rest` follows the `{`. Returns the word and
/// the characters read from `rest`. A subscript that runs a command is refused, so
/// that command is still inspected.
pub(super) fn named_descriptor(rest: impl Iterator<Item = char>) -> Option<(String, usize)> {
    let mut rest = rest.peekable();
    let (mut word, mut read, mut subscript) = (String::from("{"), 0usize, false);
    loop {
        let c = rest.next()?;
        if c == '\\' && rest.next_if_eq(&'\n').is_some() {
            read += 2;
            continue;
        }
        if word.ends_with('}') {
            return matches!(c, '<' | '>').then_some((word, read));
        }
        let first = word.len() == 1;
        let accepted = match c {
            '}' => !first && (!subscript || word.ends_with(']')),
            _ if subscript => c.is_ascii_graphic() && !"{(\x60<>;|&\\".contains(c),
            '[' => !first,
            '0'..='9' => !first,
            _ => c.is_ascii_alphabetic() || c == '_',
        };
        if !accepted {
            return None;
        }
        subscript |= c == '[';
        word.push(c);
        read += 1;
    }
}

/// Splits `word` followed by `=` into a PowerShell assignment target and operator.
/// `statement` is the first word of the statement, if it is already complete.
pub(super) fn powershell_assignment(
    statement: Option<&String>,
    word: &str,
) -> Option<(String, String)> {
    let target = ["??", "+", "-", "*", "/", "%"]
        .iter()
        .find_map(|op| word.strip_suffix(op))
        .unwrap_or(word);
    let assigns = statement.is_none_or(|first| is_powershell_lhs(first))
        && (target.is_empty() || is_powershell_lhs(target));
    assigns.then(|| (target.to_owned(), format!("{}=", &word[target.len()..])))
}

/// True when a printf-style command receives an encoded character here.
pub(super) fn encoded_escape(next: Option<char>, after: Option<char>, words: &[String]) -> bool {
    matches!(next, Some('x' | 'u' | 'U' | '0'..='7'))
        && after.is_some_and(|v| v.is_ascii_hexdigit())
        && (words.first().is_some_and(|v| v == "printf")
            || (words.first().is_some_and(|v| v == "echo")
                && words.get(1).is_some_and(|v| v == "-e")))
}

/// Ends a word and adds it to the command in `words` and `quoted`.
pub(super) fn push_word(
    (word, word_quoted): (String, bool),
    (words, quoted): (&mut Vec<String>, &mut Vec<bool>),
    braces: &mut Option<&mut Braces>,
    budget: &mut Budget,
) -> Result<(), LexIssue> {
    let tokens = budget.tokens.checked_sub(1);
    budget.tokens = tokens.ok_or(LexIssue::ParserBudgetExceeded)?;
    if let Some(braces) = braces {
        braces.finish_word(word, word_quoted, words, quoted)?;
    } else {
        quoted.push(word_quoted);
        words.push(word);
    }
    Ok(())
}

/// Reads up to the end of a PowerShell `<# ... #>` comment. False if it has none.
pub(super) fn skip_block_comment(
    chars: &mut Chars<'_>,
    budget: &mut Budget,
    review: &mut Option<LexIssue>,
) -> Result<bool, LexIssue> {
    let mut prev = '\0';
    for c in chars {
        budget.charge(1)?;
        if is_invisible(c, None) {
            *review = Some(LexIssue::Invisible);
        }
        if prev == '#' && c == '>' {
            return Ok(true);
        }
        prev = c;
    }
    Ok(false)
}

/// The `separator_after` of a command that `c` ends. `next` is part of `||` and `&&`.
pub(super) fn separator(c: char, next: Option<char>, scan: bool, powershell: bool) -> &'static str {
    match c {
        '|' if next == Some('|') => " || ",
        '|' => " | ",
        '&' if next == Some('&') => " && ",
        '\n' | '\r' => "\n",
        '{' if scan => OPEN_BRACE,
        '}' if scan && !powershell => CLOSE_BRACE,
        _ => " ; ",
    }
}

/// Counts the `case` commands that are open after `word`, which follows `words`.
pub(super) fn track_case(word: &str, words: &[String], depth: &mut usize) {
    if word == "case" && words.iter().all(|w| is_paren_control_keyword(w)) {
        *depth += 1;
    } else if word == "esac" {
        *depth = depth.saturating_sub(1);
    }
}
