//! Pure deterministic bookmark hashing, redaction, Markdown rendering, and managed-section splicing.
#![forbid(unsafe_code)]

use crate::threads::{
    MAX_BOOKMARK_ITEM_BYTES, MAX_BOOKMARK_LIST_ITEMS, MAX_BOOKMARK_NEXT_STEP_BYTES,
    MAX_MESSAGE_CONTENT_BYTES, MAX_SUMMARY_BYTES, StoreError,
    handoff::{redact_portable, require_safe_text, sanitize_handoff},
};
use fw_contract::thread_bookmark::{
    BookmarkPaths, BookmarkSource, MANAGED_SECTION_END, MANAGED_SECTION_START, ThreadBookmark,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(Serialize)]
struct DigestInput<'a> {
    schema_version: u32,
    thread_key: &'a str,
    generation: u64,
    revision: u64,
    saved_at: &'a str,
    source: BookmarkSource,
    message_id: Option<&'a str>,
    summary: &'a str,
    active_goals: &'a [String],
    pending_tasks: &'a [String],
    open_files: &'a [String],
    key_decisions: &'a [String],
    next_step: Option<&'a str>,
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn compute_content_sha256(bookmark: &ThreadBookmark) -> Result<String, StoreError> {
    let input = DigestInput {
        schema_version: bookmark.schema_version,
        thread_key: &bookmark.thread_key,
        generation: bookmark.generation,
        revision: bookmark.revision,
        saved_at: &bookmark.saved_at,
        source: bookmark.source,
        message_id: bookmark.message_id.as_deref(),
        summary: &bookmark.summary,
        active_goals: &bookmark.active_goals,
        pending_tasks: &bookmark.pending_tasks,
        open_files: &bookmark.open_files,
        key_decisions: &bookmark.key_decisions,
        next_step: bookmark.next_step.as_deref(),
    };
    let bytes = serde_json::to_vec(&input).map_err(std::io::Error::other)?;
    Ok(sha256_hex(&bytes))
}

pub(crate) fn escape_markers(text: &str) -> String {
    [MANAGED_SECTION_START, MANAGED_SECTION_END].into_iter().fold(text.to_owned(), |s, marker| {
        s.replace(marker, &marker.replace('<', "&lt;"))
    })
}

fn reject_markers(text: &str) -> Result<(), StoreError> {
    if text.contains(MANAGED_SECTION_START) || text.contains(MANAGED_SECTION_END) {
        return Err(StoreError::InvalidInput(
            "bookmark content must not contain managed section markers".into(),
        ));
    }
    Ok(())
}

fn bound_utf8_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub(crate) fn sanitize_summary(raw: &str) -> Result<String, StoreError> {
    reject_markers(raw)?;
    let redacted = crate::harness_api::redact_text(raw);
    let clean = sanitize_handoff(&redacted)?;
    reject_markers(&clean)?;
    Ok(clean)
}

/// Bound already redacted text, dropping a trailing partial line. When that would discard
/// more than half of the budget (one very long line), keep the bytes up to the limit.
fn bound_redacted_lines(text: &str, max_bytes: usize) -> &str {
    let bounded = bound_utf8_bytes(text, max_bytes);
    if bounded.len() == text.len() || text.as_bytes()[bounded.len()] == b'\n' {
        return bounded;
    }
    match bounded.rfind('\n') {
        Some(end) if end >= max_bytes / 2 => &bounded[..end],
        _ => bounded,
    }
}

/// Escape managed markers, redact secrets, then bound to `MAX_SUMMARY_BYTES` (32 KiB) so
/// backstop `AutoCompact` snapshots succeed on long or marker-containing messages.
///
/// Redaction can lengthen the text, so it runs without an output limit on input already
/// capped at `MAX_MESSAGE_CONTENT_BYTES`. The final cut happens once, after every secret is
/// gone, and is not redacted again: that could push the text back over the limit.
pub(crate) fn sanitize_auto_compact_summary(raw: &str) -> Result<String, StoreError> {
    let pre_bounded = bound_utf8_bytes(raw, MAX_MESSAGE_CONTENT_BYTES);
    let escaped = escape_markers(pre_bounded);
    let redacted = crate::harness_api::redact_text(&escaped);
    let portable = redact_portable(&redacted, usize::MAX)?;
    let bounded = bound_redacted_lines(&portable, MAX_SUMMARY_BYTES).trim_end();
    require_safe_text(bounded)?;
    reject_markers(bounded)?;
    Ok(bounded.to_owned())
}

pub(crate) fn sanitize_next_step(raw: Option<&str>) -> Result<Option<String>, StoreError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_BOOKMARK_NEXT_STEP_BYTES {
        return Err(StoreError::InvalidInput(
            "next_step exceeds size limit".into(),
        ));
    }
    reject_markers(trimmed)?;
    let redacted = crate::harness_api::redact_text(trimmed);
    let clean = redact_portable(&redacted, MAX_BOOKMARK_NEXT_STEP_BYTES)?;
    reject_markers(&clean)?;
    Ok(Some(clean))
}

pub(crate) fn sanitize_items(items: &[String], field: &str) -> Result<Vec<String>, StoreError> {
    if items.len() > MAX_BOOKMARK_LIST_ITEMS {
        return Err(StoreError::InvalidInput(format!(
            "{field} exceeds maximum item count"
        )));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() > MAX_BOOKMARK_ITEM_BYTES {
            return Err(StoreError::InvalidInput(format!(
                "{field} item exceeds size limit"
            )));
        }
        reject_markers(trimmed)?;
        let redacted = crate::harness_api::redact_text(trimmed);
        let clean = redact_portable(&redacted, MAX_BOOKMARK_ITEM_BYTES)?;
        let single_line = clean.replace(['\r', '\n'], " ");
        reject_markers(&single_line)?;
        out.push(single_line);
    }
    Ok(out)
}

fn push_list(out: &mut String, heading: &str, items: &[String], code: bool) {
    if items.is_empty() {
        return;
    }
    out.push_str("\n## ");
    out.push_str(heading);
    out.push('\n');
    for item in items {
        out.push_str("- ");
        if code {
            out.push('`');
            out.push_str(item);
            out.push('`');
        } else {
            out.push_str(item);
        }
        out.push('\n');
    }
}

fn render_body(bookmark: &ThreadBookmark, heading_prefix: &str) -> String {
    let mut out = String::new();
    out.push_str(heading_prefix);
    out.push_str(" Thread Bookmark — `");
    out.push_str(&bookmark.thread_key);
    out.push_str("`\n\n");
    out.push_str("- **Thread Key:** `");
    out.push_str(&bookmark.thread_key);
    out.push_str("`\n");
    out.push_str("- **Source:** `");
    out.push_str(bookmark.source.as_str());
    out.push_str("`\n");
    out.push_str("- **Generation:** ");
    out.push_str(&bookmark.generation.to_string());
    out.push('\n');
    out.push_str("- **Revision:** ");
    out.push_str(&bookmark.revision.to_string());
    out.push('\n');
    out.push_str("- **Saved At:** ");
    out.push_str(&bookmark.saved_at);
    out.push('\n');
    if let Some(mid) = &bookmark.message_id {
        out.push_str("- **Message ID:** `");
        out.push_str(mid);
        out.push_str("`\n");
    }
    out.push_str("- **Content SHA-256:** `");
    out.push_str(&bookmark.content_sha256);
    out.push_str("`\n\n## Summary\n\n");
    out.push_str(&bookmark.summary);
    out.push('\n');
    push_list(&mut out, "Active Goals", &bookmark.active_goals, false);
    push_list(&mut out, "Pending Tasks", &bookmark.pending_tasks, false);
    push_list(&mut out, "Open Files", &bookmark.open_files, true);
    push_list(&mut out, "Key Decisions", &bookmark.key_decisions, false);
    if let Some(next_step) = &bookmark.next_step {
        out.push_str("\n## Next Step\n\n");
        out.push_str(next_step);
        out.push('\n');
    }
    out
}

/// Deterministic human-readable canonical Markdown rendered from a verified `ThreadBookmark`.
pub(crate) fn render_canonical_markdown(bookmark: &ThreadBookmark) -> String {
    render_body(bookmark, "#")
}

/// Managed section written into an optional user-owned Markdown mirror.
pub(crate) fn render_managed_section(bookmark: &ThreadBookmark) -> String {
    let body = render_body(bookmark, "##");
    format!("{MANAGED_SECTION_START}\n{body}{MANAGED_SECTION_END}")
}

/// Replace only the delimited managed section, preserving every byte outside it.
/// Appends cleanly at EOF if neither marker is present; fails closed on malformed markers.
pub(crate) fn splice_managed_section(
    existing: &str,
    managed_block: &str,
) -> Result<String, StoreError> {
    let starts: Vec<_> = existing.match_indices(MANAGED_SECTION_START).collect();
    let ends: Vec<_> = existing.match_indices(MANAGED_SECTION_END).collect();
    match (starts.as_slice(), ends.as_slice()) {
        ([], []) => {
            if existing.is_empty() {
                Ok(format!("{managed_block}\n"))
            } else if existing.ends_with("\r\n\r\n") || existing.ends_with("\n\n") {
                Ok(format!("{existing}{managed_block}\n"))
            } else if existing.ends_with("\r\n") || existing.ends_with('\n') {
                Ok(format!("{existing}\n{managed_block}\n"))
            } else {
                Ok(format!("{existing}\n\n{managed_block}\n"))
            }
        }
        ([(start_idx, _)], [(end_idx, _)]) if start_idx < end_idx => {
            let after_end = end_idx + MANAGED_SECTION_END.len();
            let mut out =
                String::with_capacity(existing.len() + managed_block.len() + 2);
            out.push_str(&existing[..*start_idx]);
            out.push_str(managed_block);
            out.push_str(&existing[after_end..]);
            Ok(out)
        }
        _ => Err(StoreError::Corrupt(
            "malformed managed bookmark section markers".into(),
        )),
    }
}

/// Build the verified restore prompt payload returned by `POST /v1/threads/{id}/restore`
/// and step 6 of the 6-step clear transaction.
pub(crate) fn render_restore_prompt(bookmark: &ThreadBookmark, paths: Option<&BookmarkPaths>) -> String {
    let mut out = String::new();
    out.push_str("[VERIFIED_BOOKMARK_RESTORE]\n");
    out.push_str(&format!(
        "thread_key: {}\ngeneration: {}\nrevision: {}\nsource: {}\nsaved_at: {}\ncontent_sha256: {}\n",
        bookmark.thread_key,
        bookmark.generation,
        bookmark.revision,
        bookmark.source.as_str(),
        bookmark.saved_at,
        bookmark.content_sha256,
    ));
    if let Some(paths) = paths {
        out.push_str(&format!("markdown_path: {}\n", paths.markdown_path));
        if let Some(custom) = &paths.custom_markdown_path {
            out.push_str(&format!("custom_markdown_path: {custom}\n"));
        }
    }
    out.push_str("\nSummary:\n");
    out.push_str(&bookmark.summary);
    out.push('\n');
    if !bookmark.active_goals.is_empty() {
        out.push_str("\nActive goals:\n");
        for item in &bookmark.active_goals {
            out.push_str("- ");
            out.push_str(item);
            out.push('\n');
        }
    }
    if !bookmark.pending_tasks.is_empty() {
        out.push_str("\nPending tasks:\n");
        for item in &bookmark.pending_tasks {
            out.push_str("- ");
            out.push_str(item);
            out.push('\n');
        }
    }
    if !bookmark.open_files.is_empty() {
        out.push_str("\nOpen files:\n");
        for item in &bookmark.open_files {
            out.push_str("- ");
            out.push_str(item);
            out.push('\n');
        }
    }
    if !bookmark.key_decisions.is_empty() {
        out.push_str("\nKey decisions:\n");
        for item in &bookmark.key_decisions {
            out.push_str("- ");
            out.push_str(item);
            out.push('\n');
        }
    }
    if let Some(next_step) = &bookmark.next_step {
        out.push_str("\nNext step:\n");
        out.push_str(next_step);
        out.push('\n');
    }
    out
}

/// Truncate a rendered Markdown preview cleanly on a UTF-8 boundary.
pub(crate) fn markdown_preview(markdown: &str, max_bytes: usize) -> String {
    if markdown.len() <= max_bytes {
        return markdown.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !markdown.is_char_boundary(end) {
        end -= 1;
    }
    markdown[..end].to_owned()
}
