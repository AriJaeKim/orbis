#![forbid(unsafe_code)]

#[path = "../benches/support/paths.rs"]
mod paths;
use paths::{TRANSCRIPT_COMPACTION_CHUNK_BYTES as CHUNK, check_parity};

#[test]
fn preserves_empty_lines_crlf_and_unterminated_records() {
    for text in ["", "\n", "\r\n\n", "α\nβ\r\n終"] {
        check_parity(text);
    }
}

#[test]
fn guard_bytes_match_whole_input_across_utf8_splits() {
    for offset in 1.."🦀".len() {
        let text = format!("{}🦀{}", "a".repeat(CHUNK - offset), "界".repeat(CHUNK));
        assert!(!text.is_char_boundary(CHUNK));
        check_parity(&text);
        // Keep the split code point inside the final hash window, too.
        check_parity(&text[..CHUNK - offset + "🦀".len()]);
    }
}

#[test]
fn repeated_compactions_preserve_distinct_first_and_last_records() {
    let text: String = (0..CHUNK).map(|id| format!("{id} 界\n")).collect();
    check_parity(&text);
}

#[test]
fn preserves_crlf_split_across_chunks() {
    let text = format!("{}\r\nnext", "a".repeat(CHUNK - 1));
    for len in [CHUNK - 1, CHUNK, CHUNK + 1, text.len()] {
        check_parity(&text[..len]);
    }
}
