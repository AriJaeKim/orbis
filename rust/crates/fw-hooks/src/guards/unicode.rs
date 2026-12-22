//! Invisible, variation-selector, and bidirectional Unicode detection.
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/detection/variation_selectors.py` and `approval/detection/patterns.py`.
#![forbid(unsafe_code)]

/// Code points that legitimately take VS15/VS16 for text/emoji presentation
/// (matches Hermes `_EMOJI_PRESENTATION_BASES`). Digits, `#`, and `*` are
/// deliberately excluded unless followed by U+20E3 (keycap).
pub(super) fn is_emoji_presentation_base(c: char) -> bool {
    matches!(
        c,
        '\u{00a9}'
            | '\u{00ae}'
            | '\u{203c}'
            | '\u{2049}'
            | '\u{2122}'
            | '\u{2139}'
            | '\u{2194}'..='\u{2199}'
            | '\u{21a9}'..='\u{21aa}'
            | '\u{231a}'..='\u{231b}'
            | '\u{2328}'
            | '\u{23cf}'
            | '\u{23e9}'..='\u{23f3}'
            | '\u{23f8}'..='\u{23fa}'
            | '\u{24c2}'
            | '\u{25aa}'..='\u{25ab}'
            | '\u{25b6}'
            | '\u{25c0}'
            | '\u{25fb}'..='\u{25fe}'
            | '\u{2600}'..='\u{27bf}'
            | '\u{2934}'..='\u{2935}'
            | '\u{2b05}'..='\u{2b07}'
            | '\u{2b1b}'..='\u{2b1c}'
            | '\u{2b50}'
            | '\u{2b55}'
            | '\u{3030}'
            | '\u{303d}'
            | '\u{3297}'
            | '\u{3299}'
            | '\u{1f000}'..='\u{1faff}'
    )
}

fn is_emoji_block(c: char) -> bool {
    matches!(c, '\u{2600}'..='\u{27bf}' | '\u{1f000}'..='\u{1faff}')
}

fn is_always_invisible_or_bidi(c: char) -> bool {
    matches!(
        c,
        '\x1b'
            | '\u{00ad}'
            | '\u{034f}'
            | '\u{061c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200c}'
            | '\u{200e}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{e0000}'..='\u{e007f}'
    )
}

/// Detect hidden variation selectors, Unicode tags, zero-width controls, and
/// bidirectional overrides/isolates on the RAW command (before NFKC/fullwidth folding).
pub(super) fn has_invisible_or_bidi(raw: &str) -> bool {
    let mut prev: Option<char> = None;
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        let next = chars.peek().copied();
        if is_always_invisible_or_bidi(c) {
            return true;
        }
        match c {
            // ZWJ is ordinary only between emoji (or emoji+VS16 and emoji).
            '\u{200d}' => {
                let prev_ok = prev.is_some_and(|p| is_emoji_block(p) || p == '\u{fe0f}');
                let next_ok = next.is_some_and(is_emoji_block);
                if !(prev_ok && next_ok) {
                    return true;
                }
            }
            // VS15 / VS16: allowed after emoji presentation bases, or keycap [0-9#*] + VS16 + U+20E3.
            '\u{fe0e}' => {
                if !prev.is_some_and(is_emoji_presentation_base) {
                    return true;
                }
            }
            '\u{fe0f}' => {
                let emoji_ok = prev.is_some_and(is_emoji_presentation_base);
                let keycap_ok =
                    prev.is_some_and(|p| p.is_ascii_digit() || matches!(p, '#' | '*'))
                        && next == Some('\u{20e3}');
                if !(emoji_ok || keycap_ok) {
                    return true;
                }
            }
            // VS1..VS14 and Variation Selectors Supplement (VS17..VS256 / smuggling).
            '\u{fe00}'..='\u{fe0d}' | '\u{e0100}'..='\u{e01ef}' => return true,
            _ => {}
        }
        prev = Some(c);
    }
    false
}

/// Try to match a well-formed ANSI CSI sequence (`ESC [ P* I* F`) starting at `start`.
/// Rejects quotes, whitespace, and shell separators inside intermediate bytes so an
/// unterminated or crafted `ESC [` can never swallow subsequent commands.
fn try_strip_csi(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&0x1b) || bytes.get(start + 1) != Some(&b'[') {
        return None;
    }
    let limit = (start + 64).min(bytes.len());
    let mut j = start + 2;
    while j < limit && (0x30..=0x3f).contains(&bytes[j]) {
        if bytes[j] == b';'
            && !bytes
                .get(j + 1)
                .is_some_and(|&n| (0x30..=0x3f).contains(&n) || matches!(n, b'm' | b'K' | b'J' | b'H' | b'f'))
        {
            return None;
        }
        j += 1;
    }
    while j < limit
        && (0x21..=0x2f).contains(&bytes[j])
        && !matches!(bytes[j], b'"' | b'\'' | b'&' | b'(' | b')')
    {
        j += 1;
    }
    if j < limit && (0x40..=0x7e).contains(&bytes[j]) {
        Some(j + 1)
    } else {
        None
    }
}

/// Try to match a bounded, properly terminated ANSI OSC sequence (`ESC ] ... (BEL | ST)`).
/// Stops before newlines, quotes, or command separators (after an optional `Ps;` prefix) so
/// unterminated OSC sequences never truncate the remainder of the command.
fn try_strip_osc(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&0x1b) || bytes.get(start + 1) != Some(&b']') {
        return None;
    }
    let limit = (start + 128).min(bytes.len());
    let mut j = start + 2;
    // Allow a single numeric OSC parameter followed by `;` (e.g. `0;title`).
    let digits_start = j;
    while j < limit && bytes[j].is_ascii_digit() {
        j += 1;
    }
    if j > digits_start && bytes.get(j) == Some(&b';') {
        j += 1;
    } else {
        j = start + 2;
    }
    while j < limit {
        let b = bytes[j];
        if b == 0x07 {
            return Some(j + 1);
        }
        if b == 0x1b && bytes.get(j + 1) == Some(&b'\\') {
            return Some(j + 2);
        }
        if matches!(b, b'\n' | b'\r' | b'"' | b'\'' | b';' | b'|' | b'&') {
            return None;
        }
        j += 1;
    }
    None
}

/// Strip well-formed ANSI CSI/OSC escape sequences, invisible/bidi/tag/variation-selector code
/// points, and fold fullwidth ASCII / ideographic space so obfuscated commands normalize cleanly.
/// Malformed or unterminated escape sequences drop only `ESC` (`0x1b`), preserving all following text.
pub(super) fn strip_ansi_invisible_and_fold(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if let Some(next) = try_strip_csi(bytes, i).or_else(|| try_strip_osc(bytes, i)) {
                i = next;
                continue;
            }
            // Unterminated or invalid escape sequence: drop only ESC, keep remaining bytes.
            i += 1;
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        i += ch.len_utf8();
        if ch == '\0'
            || is_always_invisible_or_bidi(ch)
            || matches!(
                ch,
                '\u{200d}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}'
            )
        {
            continue;
        }
        // Fold fullwidth ASCII (U+FF01..=U+FF5E) and ideographic space (U+3000).
        if ('\u{ff01}'..='\u{ff5e}').contains(&ch) {
            let folded = char::from_u32(u32::from(ch) - 0xfee0).unwrap_or(ch);
            out.push(folded);
        } else if ch == '\u{3000}' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}
