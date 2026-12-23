//! Names of variables.

use super::ansi_end;

pub(in crate::guards) fn is_name(word: &str) -> bool {
    !word.starts_with(|c: char| c.is_ascii_digit())
        && !word.is_empty()
        && word.bytes().all(|c| c == b'_' || c.is_ascii_alphanumeric())
}

/// The length of the `{a}` or `{a[1]}` at the start of `text`, with which a redirect names
/// its descriptor, or 0. Also returns how many bytes were read.
pub(in crate::guards) fn descriptor_name(text: &str) -> (usize, usize) {
    let Some(rest) = text.strip_prefix('{') else {
        return (0, 0);
    };
    let end = rest.find(|c: char| c != '_' && !c.is_ascii_alphanumeric());
    let (name, rest) = rest.split_at(end.unwrap_or(rest.len()));
    let mut len = 1 + name.len();
    if !is_name(name) {
        return (0, len);
    }
    if let Some(index) = rest.strip_prefix('[') {
        let (closes, read) = subscript(index);
        len += 1 + read;
        if !closes || read == 1 {
            return (0, len);
        }
    }
    let closes = text[len..].starts_with('}');
    (if closes { len + 1 } else { 0 }, len + 1)
}

/// Reads up to the `]` that ends the subscript at the start of `text`. It may hold blanks
/// and operators only in quotes and expansions. Returns whether it ends, and the bytes
/// that were read.
fn subscript(text: &str) -> (bool, usize) {
    let mut closers = vec![']'];
    let mut at = 0;
    while let (Some(&closer), Some(c)) = (closers.last(), text[at..].chars().next()) {
        at += c.len_utf8();
        let rest = &text[at..];
        let next = rest.chars().next();
        match c {
            '\\' => at += next.map_or(0, char::len_utf8),
            _ if c == closer => {
                closers.pop();
            }
            '\'' if closer != '"' => {
                let ansi = text[..at - 1].ends_with('$');
                let end = if ansi { ansi_end(rest) } else { rest.find(c) };
                at += end.map_or(rest.len(), |end| end + 1);
            }
            '"' | '`' => closers.push(c),
            // Bash 5.3 runs commands in `${ ...; }`.
            '$' if rest.starts_with("{ ") || rest.starts_with("{|") => return (false, at),
            '$' if matches!(next, Some('(' | '{')) => {
                closers.push(if next == Some('(') { ')' } else { '}' });
                at += 1;
            }
            '(' if closer == ')' => closers.push(')'),
            '[' if closer == ']' => closers.push(']'),
            _ if closer == ']' && (c.is_ascii_whitespace() || ";|&()<>".contains(c)) => {
                return (false, at);
            }
            _ => {}
        }
    }
    (closers.is_empty(), at)
}

/// Whether `word` is one like `a=b`, `a+=b` or `a[1]=b`.
pub(in crate::guards) fn is_assignment(word: &str) -> bool {
    let end = word.find(['=', '+', '[']).unwrap_or(word.len());
    let rest = &word[end..];
    is_name(&word[..end])
        && (rest.starts_with('=')
            || rest.starts_with("+=")
            || (rest.starts_with('[') && (rest.contains("]=") || rest.contains("]+="))))
}
