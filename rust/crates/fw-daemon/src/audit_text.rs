//! Shared filtering for operator audit fields and emergency stop status.

fn filtered(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

pub(crate) fn clean_text(mut value: String) -> Option<String> {
    value.retain(|c| !filtered(c));
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

// Preserve word boundaries even when a reason passes through the ESTOP sentinel
// before it is copied to the clear record. "Bearer\ttoken" must stay two words.
pub(crate) fn clean_reason(value: String) -> Option<String> {
    let spaced = value.replace(filtered, " ");
    let trimmed = spaced.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub(crate) fn sanitize_bounded(value: &str, max_bytes: usize) -> Option<String> {
    let normalized = clean_reason(value.to_owned())?;
    let mut text = fw_core::redact::scrub_diagnostics_text_fail_closed(&normalized, None);
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    Some(text)
}
