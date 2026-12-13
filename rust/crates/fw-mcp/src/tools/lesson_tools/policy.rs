//! Credential checks and deny phrase matching, including Unicode normalization.

use crate::strict_json::{casefold, redact_secrets};
use regex::Regex;
use std::sync::OnceLock;

const DENY_PREFIXES: [&str; 6] = ["re", "pre", "un", "non", "auto", "post"];
const DENY_SUFFIXES: [&str; 15] = [
    "s", "es", "d", "ed", "er", "ers", "ing", "ings", "al", "als", "ion", "ions", "ment", "ments",
    "ly",
];
const DENY_E_SUFFIXES: [&str; 10] = [
    "ing", "ings", "al", "als", "ion", "ions", "ed", "es", "er", "ers",
];
const DENY_Y_SUFFIXES: [&str; 5] = ["ies", "ied", "ier", "iers", "ily"];
const DENY_ALLOW_SUFFIXES: [&str; 2] = ["s", "es"];

fn deny_sep_split_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\s_-]+").expect("deny separator split regex"))
}

fn credential_secret_patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        vec![
            Regex::new(r"(?i)(?:authorization\s*[:=]\s*(?:bearer|basic)\s+)[^\s,;]+")
                .expect("auth secret regex"),
            Regex::new(r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]{8,}").expect("bearer secret regex"),
            Regex::new(
                r"\b(?:sk-[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9]{12,}|xox[baprs]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{20,}|AKIA[0-9A-Z]{16})\b",
            )
            .expect("provider token regex"),
            Regex::new(r"(?i)\b(?:api[_-]?key|token|secret|password)\s*[:=]\s*[^\s,;'\x22]+")
                .expect("kv secret regex"),
            Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----").expect("pem key regex"),
        ]
    })
}

fn has_credential_secret(text: &str) -> bool {
    credential_secret_patterns()
        .iter()
        .any(|re| re.is_match(text))
}

fn has_secret(text: &str) -> bool {
    has_credential_secret(text) || redact_secrets(text) != text
}

pub(super) fn check_no_secrets(text: &str, field: &str) -> Result<(), String> {
    if has_secret(text) {
        return Err(format!("secret or credential pattern rejected in {field}"));
    }
    Ok(())
}

pub(super) fn check_no_secrets_allow_path(text: &str, field: &str) -> Result<(), String> {
    if has_credential_secret(text) {
        return Err(format!("secret or credential pattern rejected in {field}"));
    }
    Ok(())
}

fn strip_invisible_and_fold(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .filter(|c| {
            !matches!(
                *c,
                '\u{00AD}'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{206F}'
                    | '\u{FEFF}'
            )
        })
        .collect();
    casefold(&cleaned)
}

fn is_combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{0483}'..='\u{0489}'
            | '\u{0591}'..='\u{05BD}'
            | '\u{05BF}'
            | '\u{05C1}'..='\u{05C2}'
            | '\u{05C4}'..='\u{05C5}'
            | '\u{05C7}'
            | '\u{0610}'..='\u{061A}'
            | '\u{064B}'..='\u{065F}'
            | '\u{0670}'
            | '\u{06D6}'..='\u{06DC}'
            | '\u{06DF}'..='\u{06E4}'
            | '\u{06E7}'..='\u{06E8}'
            | '\u{06EA}'..='\u{06ED}'
            | '\u{0730}'..='\u{074A}'
            | '\u{0900}'..='\u{0903}'
            | '\u{093A}'..='\u{094F}'
            | '\u{0951}'..='\u{0957}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FE20}'..='\u{FE2F}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

pub(super) fn has_non_ascii_confusable(texts: &[&str]) -> bool {
    texts.iter().any(|t| {
        strip_invisible_and_fold(t)
            .chars()
            .any(|c| !c.is_ascii() && (c.is_alphabetic() || c.is_numeric() || is_combining_mark(c)))
    })
}

fn is_deny_boundary_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit()
}

fn deny_choice(parts: &[&str]) -> String {
    let mut sorted: Vec<&str> = parts.to_vec();
    sorted.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    let escaped: Vec<String> = sorted.into_iter().map(regex::escape).collect();
    format!("(?:{})", escaped.join("|"))
}

fn deny_inflected(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    let Some(&last) = chars.last() else {
        return String::new();
    };
    let is_vowel = |c: char| matches!(c, 'a' | 'e' | 'i' | 'o' | 'u');
    let double = if last.is_ascii_alphabetic() && !is_vowel(last) && last != 'y' {
        format!("{}?", regex::escape(&last.to_string()))
    } else {
        String::new()
    };
    let mut forms = vec![format!(
        "{}(?:{}{})?",
        regex::escape(token),
        double,
        deny_choice(&DENY_SUFFIXES)
    )];
    if chars.len() > 2 && last == 'e' {
        let stem: String = chars[..chars.len() - 1].iter().collect();
        forms.push(format!(
            "{}{}",
            regex::escape(&stem),
            deny_choice(&DENY_E_SUFFIXES)
        ));
    }
    if chars.len() > 2 && last == 'y' && !is_vowel(chars[chars.len() - 2]) {
        let stem: String = chars[..chars.len() - 1].iter().collect();
        forms.push(format!(
            "{}{}",
            regex::escape(&stem),
            deny_choice(&DENY_Y_SUFFIXES)
        ));
    }
    format!("(?:{})", forms.join("|"))
}

fn deny_phrase_tokens(phrase: &str) -> Vec<String> {
    let folded = strip_invisible_and_fold(phrase);
    deny_sep_split_re()
        .split(&folded)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn build_deny_phrase_regex(tokens: &[String], inflect: bool) -> Option<Regex> {
    if tokens.is_empty() {
        return None;
    }
    let last_tok = tokens.last()?;
    let last = if inflect {
        deny_inflected(last_tok)
    } else {
        format!(
            "{}{}?",
            regex::escape(last_tok),
            deny_choice(&DENY_ALLOW_SUFFIXES)
        )
    };
    let mut parts: Vec<String> = tokens[..tokens.len() - 1]
        .iter()
        .map(|t| regex::escape(t))
        .collect();
    parts.push(last);
    let pattern = format!(
        "(?P<pre>{}[\\s_-]*)?{}",
        deny_choice(&DENY_PREFIXES),
        parts.join("[\\s_-]*")
    );
    Regex::new(&pattern).ok()
}

fn match_has_word_boundaries(text: &str, start: usize, end: usize) -> bool {
    let left_ok = text[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !is_deny_boundary_char(c));
    let right_ok = text[end..]
        .chars()
        .next()
        .is_none_or(|c| !is_deny_boundary_char(c));
    left_ok && right_ok
}

fn strip_allow_phrase(text: &str, rx: &Regex) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let mut search_pos = 0usize;
    while search_pos <= text.len() {
        let Some(caps) = rx.captures_at(text, search_pos) else {
            break;
        };
        let m = caps.get(0).expect("full match");
        if match_has_word_boundaries(text, m.start(), m.end()) {
            if caps.name("pre").is_none() {
                out.push_str(&text[cursor..m.start()]);
                out.push(' ');
                cursor = m.end();
            }
            search_pos = m.end().max(search_pos + 1);
        } else if let Some(ch) = text[m.start()..].chars().next() {
            search_pos = m.start() + ch.len_utf8();
        } else {
            break;
        }
    }
    out.push_str(&text[cursor..]);
    out
}

fn has_bounded_phrase_match(text: &str, rx: &Regex) -> bool {
    let mut search_pos = 0usize;
    while search_pos <= text.len() {
        let Some(m) = rx.find_at(text, search_pos) else {
            break;
        };
        if match_has_word_boundaries(text, m.start(), m.end()) {
            return true;
        }
        if let Some(ch) = text[m.start()..].chars().next() {
            search_pos = m.start() + ch.len_utf8();
        } else {
            break;
        }
    }
    false
}

pub(super) fn deny_hits(
    texts: &[&str],
    deny_words: &[String],
    allow_phrases: &[String],
) -> Vec<String> {
    let mut folded: Vec<String> = texts
        .iter()
        .map(|raw| strip_invisible_and_fold(raw))
        .collect();
    for phrase in allow_phrases {
        let tokens = deny_phrase_tokens(phrase);
        if let Some(rx) = build_deny_phrase_regex(&tokens, false) {
            for t in &mut folded {
                *t = strip_allow_phrase(t, &rx);
            }
        }
    }
    let mut hits = Vec::new();
    for word in deny_words {
        let tokens = deny_phrase_tokens(word);
        let Some(rx) = build_deny_phrase_regex(&tokens, true) else {
            continue;
        };
        if folded.iter().any(|t| has_bounded_phrase_match(t, &rx)) && !hits.contains(word) {
            hits.push(word.clone());
        }
    }
    hits
}
