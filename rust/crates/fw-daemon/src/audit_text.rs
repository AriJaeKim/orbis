//! Shared filtering for operator audit fields and emergency stop status.

pub(crate) fn clean_text(mut value: String) -> Option<String> {
    value.retain(|c| {
        !matches!(
            c,
            '\0'..='\x1f' | '\x7f' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
    });
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}
