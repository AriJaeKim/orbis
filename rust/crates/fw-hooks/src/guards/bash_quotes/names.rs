//! Names of variables, and the words around them.

pub(in crate::guards) fn is_name(word: &str) -> bool {
    !word.starts_with(|c: char| c.is_ascii_digit())
        && !word.is_empty()
        && word.bytes().all(|c| c == b'_' || c.is_ascii_alphanumeric())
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

/// Leaves out the line breaks that a backslash hides.
pub(super) fn unfold(text: &str) -> String {
    text.replace("\\\n", "")
}
