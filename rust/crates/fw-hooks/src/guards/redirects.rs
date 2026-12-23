//! Leaves redirects out of a command, as a shell does before it runs the command.

/// Two of these may overlap, so the longer one comes first.
const OPERATORS: [&str; 12] = [
    "&>>", "&>", "<<<", "<<-", "<<", "<>", "<&", ">>", ">&", ">|", "<", ">",
];

/// The word that takes the next one as input text.
pub(super) const HERE_STRING: &str = "<<<";

/// The bytes that a quote, an escape or one character takes at the start of `text`.
fn unit(text: &str) -> usize {
    let mut chars = text.chars();
    let Some(c) = chars.next() else {
        return 0;
    };
    let rest = chars.as_str();
    let end = match c {
        '\\' => rest.chars().next().map(char::len_utf8),
        '\'' => rest.find('\'').map(|end| end + 1),
        '"' => {
            let mut escaped = false;
            let end = rest.find(|c| {
                let ends = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                ends
            });
            end.map(|end| end + 1)
        }
        _ => Some(0),
    };
    end.map_or(text.len(), |end| c.len_utf8() + end)
}

/// The bytes of the word at the start of `text`, and whether it holds commands, as in
/// `$(...)`. Nothing if such a command has no end.
fn target(text: &str) -> Option<(usize, bool)> {
    let (mut at, mut depth, mut backtick, mut commands) = (0, 0_usize, false, false);
    while let Some(c) = text[at..].chars().next() {
        let opens = c == '(' && (depth > 0 || text[..at].ends_with(['$', '<', '>']));
        let process = matches!(c, '<' | '>') && text[at + 1..].starts_with('(');
        if depth == 0 && !backtick && !opens && !process && " \t\r\n;|&()<>".contains(c) {
            break;
        }
        commands |= opens || c == '`';
        backtick ^= c == '`';
        depth += usize::from(opens);
        depth -= usize::from(c == ')' && depth > 0);
        at += unit(&text[at..]);
    }
    (depth == 0 && !backtick).then_some((at, commands))
}

/// `2` or `{name}`, which a redirect takes as its descriptor.
fn is_descriptor(word: &str) -> bool {
    let word = word.replace('\'', "");
    let name = word.strip_prefix('{').and_then(|w| w.strip_suffix('}'));
    let part = name.unwrap_or(&word);
    !part.is_empty()
        && part.bytes().all(|c| {
            c.is_ascii_digit() || (name.is_some() && (c == b'_' || c.is_ascii_alphabetic()))
        })
}

/// Writes `text` without redirects such as `2>&1` and `>file`. The text of `<<<` stays,
/// since a shell may run it. Commands in the name of a file follow at the end.
pub(super) fn drop_redirects(text: &str) -> String {
    if !text.contains(['<', '>']) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut commands = String::new();
    let (mut at, mut word) = (0, 0);
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        if c == '#' && word == out.len() {
            let len = rest.find('\n').unwrap_or(rest.len());
            out.push_str(&rest[..len]);
            at += len;
            continue;
        }
        let process = matches!(c, '<' | '>') && rest[1..].starts_with('(');
        let operator = OPERATORS.iter().find(|op| rest.starts_with(**op));
        let Some(operator) = operator.filter(|_| !process) else {
            let len = unit(rest);
            out.push_str(&rest[..len]);
            at += len;
            if " \t\r\n;|&(){}`".contains(c) {
                word = out.len();
            }
            continue;
        };
        if !operator.starts_with('&') && is_descriptor(&out[word..]) {
            out.truncate(word);
        }
        at += operator.len();
        out.push(' ');
        if *operator == HERE_STRING {
            out.push_str(HERE_STRING);
            out.push(' ');
        } else {
            while let Some(blank) = [" ", "\t", "\\\n"]
                .into_iter()
                .find(|blank| text[at..].starts_with(blank))
            {
                at += blank.len();
            }
            if let Some((len, runs)) = target(&text[at..]) {
                if runs {
                    commands.push('\n');
                    commands.push_str(&text[at..at + len]);
                }
                at += len;
            }
        }
        word = out.len();
    }
    out + &commands
}

/// Takes the texts of `<<<` out of `words`.
pub(super) fn take_here_strings(words: &mut Vec<String>) -> Vec<String> {
    let mut texts = Vec::new();
    while let Some(at) = words.iter().position(|word| word == HERE_STRING) {
        texts.extend(words.drain(at..words.len().min(at + 2)).skip(1));
    }
    texts
}
