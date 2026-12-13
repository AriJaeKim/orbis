//! Deterministic ledger ordering and bounded Markdown output.

use super::{
    DispatchLedgerDocument, DispatchLedgerError, DispatchRow, RENDER_BYTES_DEFAULT,
    RENDER_BYTES_MAX, RENDER_BYTES_MIN, SHORT_SHA_CHARS,
};

/// Render one deterministic Markdown line for a dispatch row.
#[must_use]
pub fn render_row_line(row: &DispatchRow) -> String {
    let mut parts = vec![format!(
        "- `{}` **{}** {}: {}",
        row.id,
        row.state.as_str(),
        row.owner,
        row.task
    )];
    let mut where_parts = Vec::new();
    if let Some(ref repo) = row.repo {
        where_parts.push(repo.clone());
    }
    if let Some(pr) = row.pr {
        where_parts.push(format!("#{pr}"));
    }
    if let Some(ref sha) = row.head_sha {
        let short: String = sha.chars().take(SHORT_SHA_CHARS).collect();
        where_parts.push(format!("@{short}"));
    }
    if !where_parts.is_empty() {
        parts.push(where_parts.join(" "));
    }
    if let Some(ref next_check) = row.next_check {
        parts.push(format!("next: {next_check}"));
    }
    if let Some(ref dod_profile) = row.dod_profile {
        parts.push(format!("dod: {dod_profile}"));
    }
    if let Some(ref thread_id) = row.thread_id {
        parts.push(format!("thread: {thread_id}"));
    }
    parts.join(" · ")
}

fn fit_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Return rows ordered by urgency (`state.sort_rank()`) then `id`.
#[must_use]
pub fn list_rows(
    doc: &DispatchLedgerDocument,
    active_only: bool,
    owner: Option<&str>,
) -> Vec<DispatchRow> {
    let mut out: Vec<DispatchRow> = doc
        .rows
        .values()
        .filter(|r| (!active_only || r.state.is_active()) && owner.is_none_or(|o| r.owner == o))
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        a.state
            .sort_rank()
            .cmp(&b.state.sort_rank())
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

/// Render the compact deterministic Markdown summary of active rows, bounded to `max_bytes`.
pub fn render_markdown(
    doc: &DispatchLedgerDocument,
    max_bytes: Option<usize>,
) -> Result<String, DispatchLedgerError> {
    let limit = max_bytes.unwrap_or(RENDER_BYTES_DEFAULT);
    if !(RENDER_BYTES_MIN..=RENDER_BYTES_MAX).contains(&limit) {
        return Err(DispatchLedgerError::InvalidInput("invalid_max_bytes"));
    }
    let active = list_rows(doc, true, None);
    let closed = doc.rows.len().saturating_sub(active.len());
    let updated = doc.updated_at.as_deref().unwrap_or("never");
    let mut text = format!(
        "# Dispatch ledger\n\nupdated {updated} · {} active · {closed} closed\n\n",
        active.len()
    );
    if active.is_empty() {
        text.push_str("Nothing in flight.\n");
        return Ok(fit_utf8(&text, limit));
    }
    for (idx, row) in active.iter().enumerate() {
        let mut line = render_row_line(row);
        line.push('\n');
        let remaining_after = active.len().saturating_sub(idx + 1);
        let tail = format!(
            "- … {} more active row(s) not shown (see the ledger JSON)\n",
            remaining_after + 1
        );
        let reserve = if remaining_after > 0 { tail.len() } else { 0 };
        if text.len() + line.len() + reserve > limit {
            text.push_str(&tail);
            return Ok(fit_utf8(&text, limit));
        }
        text.push_str(&line);
    }
    Ok(fit_utf8(&text, limit))
}
