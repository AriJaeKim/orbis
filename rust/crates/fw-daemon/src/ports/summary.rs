use fw_meters::Survivors;
pub const MAX_SUMMARY_BYTES: usize = 32 * 1024;
/// Truncate a `&str` to at most `max_bytes` bytes on a valid UTF-8 character boundary.
pub fn truncate_utf8_str(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
pub(crate) fn truncate_summary(text: &str) -> String {
    truncate_utf8_str(text, MAX_SUMMARY_BYTES).to_owned()
}

/// Separates a summary from the survivor note that follows it.
const SURVIVOR_NOTE_MARK: &str = "; cleanup: ";

/// Appends a survivor note to `summary`. Unchanged when the tree is confirmed gone.
pub(crate) fn with_survivor_note(summary: &str, survivors: Survivors) -> String {
    match survivors.note() {
        Some(note) => append_note(summary, &note),
        None => summary.to_owned(),
    }
}

/// Moves the survivor note from the runner's own `emitted` summary onto a stored cancel
/// `reason`, which replaces that summary.
pub(crate) fn carry_survivor_note(reason: &str, emitted: Option<&str>) -> String {
    match emitted.and_then(|text| text.rsplit_once(SURVIVOR_NOTE_MARK)) {
        Some((_, note)) => append_note(reason, note),
        None => reason.to_owned(),
    }
}

/// Shortens `summary`, never the note, to stay within [`MAX_SUMMARY_BYTES`].
fn append_note(summary: &str, note: &str) -> String {
    let room = MAX_SUMMARY_BYTES.saturating_sub(SURVIVOR_NOTE_MARK.len() + note.len());
    let summary = truncate_utf8_str(summary, room);
    truncate_summary(&format!("{summary}{SURVIVOR_NOTE_MARK}{note}"))
}
