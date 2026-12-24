//! The operations of `${x#a}` and the like on a value that is known.
#![forbid(unsafe_code)]

/// The value after the operation of `${x#a}`, `${x%a}`, `${x/a/b}`, `${x:1:2}`, or `${x^^}`, when its
/// pattern is plain text.
pub(super) fn changed(value: &str, operation: &str) -> Option<String> {
    let plain = |x: &str| !x.contains(['*', '?', '[', '$', '`', '\\', '(']);
    let unquoted = |x: &str| x.replace(['\'', '"'], "");
    if operation.is_empty() || operation.starts_with('@') {
        return Some(value.to_owned());
    }
    if operation.starts_with([':', '-', '=', '?', '+']) {
        let (range, alternative) = (
            operation[1..].trim_start(),
            operation.trim_start_matches(':'),
        );
        if let Some(alternative) = alternative.strip_prefix('+') {
            return plain(alternative).then(|| unquoted(alternative));
        }
        if alternative.starts_with(['-', '=', '?']) {
            return Some(value.to_owned());
        }
        let (from, length) = range.split_once(':').unwrap_or((range, ""));
        let from = value.char_indices().nth(from.trim().parse().ok()?);
        let rest = from.map_or("", |(at, _)| &value[at..]);
        let length = length.trim();
        let length = if length.is_empty() {
            Some(rest.len())
        } else {
            length.parse().ok()
        };
        return Some(rest.chars().take(length?).collect());
    }
    if !plain(operation) {
        return None;
    }
    let text = unquoted(operation.trim_start_matches(['#', '%', '/']));
    Some(match operation.as_bytes()[0] {
        b'#' => value.strip_prefix(&text).unwrap_or(value).to_owned(),
        b'%' => value.strip_suffix(&text).unwrap_or(value).to_owned(),
        b'/' => {
            let (old, new) = text.split_once('/').unwrap_or((&text, ""));
            if old.is_empty() {
                return None;
            }
            value.replacen(
                old,
                new,
                if operation.starts_with("//") {
                    usize::MAX
                } else {
                    1
                },
            )
        }
        b'^' => value.to_uppercase(),
        b',' => value.to_lowercase(),
        _ => return None,
    })
}
