//! Names of variables.

pub(in crate::guards) fn is_name(word: &str) -> bool {
    !word.starts_with(|c: char| c.is_ascii_digit())
        && !word.is_empty()
        && word.bytes().all(|c| c == b'_' || c.is_ascii_alphanumeric())
}

/// The length of the `{a}` or `{a[1]}` at the start of `text`, with which a redirect names
/// its descriptor.
pub(in crate::guards) fn descriptor_name(text: &str) -> Option<usize> {
    let end = text.strip_prefix('{')?.find('}')? + 1;
    let (name, index) = match text[1..end].split_once('[') {
        Some((name, index)) => (name, index.strip_suffix(']')?),
        None => (&text[1..end], "0"),
    };
    let plain = |c: char| c.is_ascii_alphanumeric() || "_$+-*@".contains(c);
    (is_name(name) && !index.is_empty() && index.chars().all(plain)).then_some(end + 1)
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
