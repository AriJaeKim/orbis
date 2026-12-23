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
                let keycap_ok = prev.is_some_and(|p| p.is_ascii_digit() || matches!(p, '#' | '*'))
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

/// Try to match a common ANSI CSI sequence (`ESC [ params letter`) starting at `start`.
/// `;` must join two parameters. Redirections, separators, and intermediate bytes are
/// rejected so a crafted `ESC [` cannot swallow shell syntax.
fn try_strip_csi(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&0x1b) || bytes.get(start + 1) != Some(&b'[') {
        return None;
    }
    let limit = (start + 64).min(bytes.len());
    let mut j = start + 2;
    if bytes.get(j) == Some(&b'?') {
        j += 1;
    }
    while j < limit {
        match bytes[j] {
            b'0'..=b'9' => {}
            b';' if bytes[j - 1].is_ascii_digit()
                && bytes.get(j + 1).is_some_and(u8::is_ascii_digit) => {}
            b if b.is_ascii_alphabetic() => return Some(j + 1),
            _ => return None,
        }
        j += 1;
    }
    None
}

/// Try to match a bounded, properly terminated ANSI OSC sequence (`ESC ] ... (BEL | ST)`).
/// After an optional `Ps;` prefix, any quote, separator, redirection, expansion, or escape
/// rejects the match so an OSC sequence never hides shell syntax.
fn try_strip_osc(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&0x1b) || bytes.get(start + 1) != Some(&b']') {
        return None;
    }
    let limit = (start + 128).min(bytes.len());
    let mut j = start + 2;
    while j < limit && bytes[j].is_ascii_digit() {
        j += 1;
    }
    if j > start + 2 && bytes.get(j) == Some(&b';') {
        j += 1;
    }
    while j < limit {
        match bytes[j] {
            0x07 => return Some(j + 1),
            0x1b if bytes.get(j + 1) == Some(&b'\\') => return Some(j + 2),
            b if b.is_ascii_control() || b"\"';|&<>()$`\\#".contains(&b) => return None,
            _ => j += 1,
        }
    }
    None
}

/// Whether the last character is a `$` that is neither escaped nor a part of `$$`.
fn ends_in_plain_dollar(text: &str) -> bool {
    let before = text.trim_end_matches('$');
    let escapes = before.len() - before.trim_end_matches('\\').len();
    (text.len() - before.len()) % 2 != escapes % 2 && text.len() > before.len()
}

/// Whether `strip_ansi_invisible_and_fold` drops the character. A shell reads it as plain text.
fn is_dropped(ch: char) -> bool {
    is_always_invisible_or_bidi(ch)
        || matches!(
            ch,
            '\u{200d}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}'
        )
}

/// The text with every character that the shell reads as plain text, but a rule may fold, drop, or
/// take for a blank or a line break, replaced by one without a meaning. `None` if it has none.
/// Such a character can turn plain text such as `；` or the `#` after it into syntax that hides a
/// command.
pub(super) fn as_plain(text: &str, ps: bool) -> Option<String> {
    let mut found = false;
    let mut chars = text.chars().peekable();
    let mut out = String::with_capacity(text.len());
    while let Some(ch) = chars.next() {
        let plain = matches!(ch, '\u{ff01}'..='\u{ff5e}')
            || is_dropped(ch)
            // Only these are blanks in Bash. PowerShell reads all of them as a blank or a break.
            || (!ps
                && match ch {
                    ' ' | '\t' | '\n' => false,
                    '\r' => chars.peek() != Some(&'\n'),
                    '\x1b' => true,
                    _ => ch.is_whitespace(),
                });
        found |= plain;
        out.push(if plain { '\u{fffd}' } else { ch });
    }
    found.then_some(out)
}

/// The plain reading of a nested Bash command, which quotes may have held as an escape. The caller
/// gives the outer command in both readings.
pub(super) fn decoded_plain(text: &str, depth: usize, ps: bool) -> Option<String> {
    (depth > 0 && !ps).then(|| as_plain(text, false)).flatten()
}

/// Strip well-formed ANSI CSI/OSC escape sequences, invisible/bidi/tag/variation-selector code
/// points, and fold fullwidth ASCII / ideographic space so obfuscated commands normalize cleanly.
/// Malformed or unterminated escape sequences drop only `ESC` (`0x1b`), preserving all following text.
pub(super) fn strip_ansi_invisible_and_fold(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    // The length of the output where the text was last changed.
    let mut changed = None;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if let Some(next) = try_strip_csi(bytes, i).or_else(|| try_strip_osc(bytes, i)) {
                i = next;
                changed = Some(out.len());
                continue;
            }
            // Unterminated or invalid escape sequence: drop only ESC, keep remaining bytes.
            i += 1;
            changed = Some(out.len());
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        i += ch.len_utf8();
        if ch == '\0' || is_dropped(ch) {
            changed = Some(out.len());
            continue;
        }
        if matches!(ch, '$' | '\u{ff04}')
            && changed == Some(out.len())
            && ends_in_plain_dollar(&out)
        {
            // The shell does not read these two as the process ID.
            out.insert(out.len() - 1, '\\');
        }
        if (matches!(ch, '\u{ff5b}' | '\u{ff08}')
            || (matches!(ch, '{' | '(') && changed == Some(out.len())))
            && ends_in_plain_dollar(&out)
        {
            // The shell does not read these two as the start of an expansion.
            out.insert(out.len() - 1, '\\');
        }
        // Fold fullwidth ASCII (U+FF01..=U+FF5E) and ideographic space (U+3000), but not into a
        // quote, a comment, an escape, or a backtick, which would hide the text after it.
        if ('\u{ff01}'..='\u{ff5e}').contains(&ch)
            && !matches!(
                ch,
                '\u{ff02}' | '\u{ff03}' | '\u{ff07}' | '\u{ff3c}' | '\u{ff40}'
            )
        {
            let folded = char::from_u32(u32::from(ch) - 0xfee0).unwrap_or(ch);
            out.push(folded);
            changed = Some(out.len());
        } else if ch == '\u{3000}' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}
