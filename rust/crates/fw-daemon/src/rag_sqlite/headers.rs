//! Deterministic zero-LLM `[repo | path | symbol]` context headers for indexed and formatted
//! RAG chunks.
//!
//! Headers give lexical FTS5 and semantic retrieval exact provenance without calling any LLM,
//! and are strictly idempotent so re-indexing or re-formatting never duplicates a header line.

/// Clean one header segment into a single line without control characters or field delimiters.
fn clean_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() || matches!(ch, '|' | '[' | ']') {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

/// Format a deterministic single-line `[repo | path | symbol]` header, omitting empty fields.
/// Returns an empty string when all three fields are empty after cleaning.
#[must_use]
pub(crate) fn format_context_header(repo: &str, path: &str, symbol: &str) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(3);
    for raw in [repo, path, symbol] {
        let cleaned = clean_segment(raw);
        if !cleaned.is_empty() {
            parts.push(cleaned);
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("[{}]", parts.join(" | "))
    }
}

/// True when `text` (ignoring leading whitespace) already begins with the exact `header` token
/// followed by end-of-string or whitespace/newline.
#[must_use]
pub(crate) fn has_context_header(text: &str, header: &str) -> bool {
    if header.is_empty() {
        return true;
    }
    let trimmed = text.trim_start();
    let Some(rest) = trimmed.strip_prefix(header) else {
        return false;
    };
    rest.is_empty() || rest.starts_with(char::is_whitespace)
}

/// Prepend `[repo | path | symbol]` on its own line ahead of `body` unless already present.
#[must_use]
pub(crate) fn prepend_context_header(repo: &str, path: &str, symbol: &str, body: &str) -> String {
    let header = format_context_header(repo, path, symbol);
    if header.is_empty() || has_context_header(body, &header) {
        return body.to_owned();
    }
    if body.trim().is_empty() {
        return header;
    }
    format!("{header}\n{body}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_canonical_header_and_omits_empty_segments() {
        assert_eq!(
            format_context_header("orbis", "src/lib.rs", "main"),
            "[orbis | src/lib.rs | main]"
        );
        assert_eq!(
            format_context_header("orbis", "docs/guide.md", ""),
            "[orbis | docs/guide.md]"
        );
        assert_eq!(
            format_context_header("  ", "src/lib.rs", "dispatch"),
            "[src/lib.rs | dispatch]"
        );
        assert_eq!(format_context_header("", "  \n\t ", ""), "");
    }

    #[test]
    fn sanitizes_control_chars_and_newlines_into_single_line() {
        assert_eq!(
            format_context_header("orbis\r\n", "src/\tfoo.rs", "fn\n bar"),
            "[orbis | src/ foo.rs | fn bar]"
        );
        assert_eq!(
            format_context_header("orbis|fake", "src/[mod].rs", "fn|bar]baz"),
            "[orbis fake | src/ mod .rs | fn bar baz]"
        );
    }

    #[test]
    fn prepend_is_idempotent_and_avoids_false_prefix_matches() {
        let once = prepend_context_header("orbis", "src/rag.rs", "search", "body line");
        assert_eq!(once, "[orbis | src/rag.rs | search]\nbody line");

        let twice = prepend_context_header("orbis", "src/rag.rs", "search", &once);
        assert_eq!(twice, once);

        let with_leading_ws = format!("  \n{once}");
        assert!(has_context_header(
            &with_leading_ws,
            "[orbis | src/rag.rs | search]"
        ));
        assert_eq!(
            prepend_context_header("orbis", "src/rag.rs", "search", &with_leading_ws),
            with_leading_ws
        );

        // Header-only body stays unchanged and is not duplicated.
        let header_only = prepend_context_header("orbis", "src/rag.rs", "search", "   ");
        assert_eq!(header_only, "[orbis | src/rag.rs | search]");
        assert_eq!(
            prepend_context_header("orbis", "src/rag.rs", "search", &header_only),
            header_only
        );

        // Longer non-matching prefix must still receive the exact header.
        let other_prefix = "[orbis | src/rag.rs | search]_extra\nbody";
        assert!(!has_context_header(
            other_prefix,
            "[orbis | src/rag.rs | search]"
        ));
        assert_eq!(
            prepend_context_header("orbis", "src/rag.rs", "search", other_prefix),
            "[orbis | src/rag.rs | search]\n[orbis | src/rag.rs | search]_extra\nbody"
        );

        // All-empty fields return body untouched.
        assert_eq!(prepend_context_header("", "", "", "raw body"), "raw body");
    }
}
