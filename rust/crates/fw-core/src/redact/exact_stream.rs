//! Exact-value prefix-hold streaming secret scrubber.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT License, Copyright (c) 2025 Nous Research)
//! — `agent/redaction/exact_stream.py`.
//!
//! Holds back at most `max_secret_len` trailing bytes for partial or overlapping
//! exact matches (plus up to 3 trailing bytes of an incomplete multi-byte UTF-8 sequence
//! when fed raw bytes) so a secret split across arbitrary chunk or UTF-8 boundaries is never
//! emitted raw.

#![forbid(unsafe_code)]

use std::collections::HashSet;

/// Default replacement placeholder inserted for matched exact secret values.
pub const DEFAULT_EXACT_PLACEHOLDER: &str = "<redacted>";

#[derive(Debug, Clone)]
struct SecretEntry {
    value: String,
    first_byte: u8,
    sig_a: u8,
    sig_b: u8,
    kmp_failure: Vec<usize>,
}

impl SecretEntry {
    fn new(value: String) -> Self {
        let bytes = value.as_bytes();
        let first_byte = bytes[0];
        let (sig_a, sig_b) = signature_bytes(bytes);
        let kmp_failure = build_failure_table(bytes);
        Self {
            value,
            first_byte,
            sig_a,
            sig_b,
            kmp_failure,
        }
    }
}

fn signature_bytes(bytes: &[u8]) -> (u8, u8) {
    let alnum: Vec<u8> = bytes
        .iter()
        .copied()
        .filter(u8::is_ascii_alphanumeric)
        .collect();
    let pool = if alnum.is_empty() { bytes } else { &alnum };
    (pool[pool.len() / 3], pool[(2 * pool.len()) / 3])
}

fn build_failure_table(pattern: &[u8]) -> Vec<usize> {
    let mut failure = vec![0usize; pattern.len()];
    let mut matched = 0usize;
    for idx in 1..pattern.len() {
        while matched > 0 && pattern[idx] != pattern[matched] {
            matched = failure[matched - 1];
        }
        if pattern[idx] == pattern[matched] {
            matched += 1;
        }
        failure[idx] = matched;
    }
    failure
}

/// Length of the longest suffix of `text` that is a **proper** prefix of `entry.value`
/// (`< entry.value.len()`). Linear in `entry.value.len()`.
fn partial_prefix_len(text: &[u8], entry: &SecretEntry, at_least: usize) -> usize {
    let pat = entry.value.as_bytes();
    let max_possible = (pat.len().saturating_sub(1)).min(text.len());
    if max_possible <= at_least {
        return 0;
    }
    let tail = &text[text.len() - max_possible..];
    let mut matched = 0usize;
    for &b in tail {
        while matched > 0 && pat[matched] != b {
            matched = entry.kmp_failure[matched - 1];
        }
        if pat[matched] == b {
            matched += 1;
        }
    }
    if matched > at_least { matched } else { 0 }
}

/// Find and merge matches before choosing a release boundary. Searching whole strings
/// avoids slicing at a candidate end offset inside a UTF-8 code point.
fn merged_spans(text: &str, entries: &[&SecretEntry], masked_prefix: usize) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    if masked_prefix > 0 {
        spans.push((0, masked_prefix));
    }
    for entry in entries {
        // Restart one character after the start so a match can overlap itself.
        let mut offset = 0;
        while let Some(relative) = text[offset..].find(&entry.value) {
            let start = offset + relative;
            spans.push((start, start + entry.value.len()));
            offset = start + text[start..].chars().next().map_or(1, char::len_utf8);
        }
    }
    spans.sort_unstable();
    spans.dedup_by(|next, prev| {
        if next.0 < prev.1 {
            prev.1 = prev.1.max(next.1);
            true
        } else {
            false
        }
    });
    spans
}

/// Split `bytes` into `(complete_prefix, incomplete_trailing_utf8_prefix)` so a multi-byte UTF-8
/// character split across chunk boundaries is held for the next chunk rather than corrupted.
fn split_incomplete_utf8_tail(bytes: &[u8]) -> (&[u8], &[u8]) {
    let len = bytes.len();
    if len == 0 {
        return (bytes, &[]);
    }
    let min_start = len.saturating_sub(3);
    for idx in (min_start..len).rev() {
        let b = bytes[idx];
        if (b & 0b1100_0000) == 0b1000_0000 {
            continue;
        }
        let expected_len = if b < 0x80 {
            1
        } else if (b & 0b1110_0000) == 0b1100_0000 {
            2
        } else if (b & 0b1111_0000) == 0b1110_0000 {
            3
        } else if (b & 0b1111_1000) == 0b1111_0000 {
            4
        } else {
            return (bytes, &[]);
        };
        if len - idx < expected_len {
            return (&bytes[..idx], &bytes[idx..]);
        }
        return (bytes, &[]);
    }
    (bytes, &[])
}

/// Prefix-hold streaming scrubber for registered exact secret values.
#[derive(Debug, Clone)]
pub struct ExactValueStreamScrubber {
    entries: Vec<SecretEntry>,
    max_len: usize,
    placeholder: String,
    carry: String,
    // Initial bytes already covered by an emitted placeholder, kept for further overlaps.
    masked_prefix: usize,
    utf8_carry: Vec<u8>,
}

impl Default for ExactValueStreamScrubber {
    fn default() -> Self {
        Self::new(std::iter::empty::<String>())
    }
}

impl ExactValueStreamScrubber {
    /// Construct a scrubber for `secrets`. Empty strings are ignored; duplicates are removed;
    /// values are ordered longest-first so a shorter prefix never shadows a longer secret.
    pub fn new<I, S>(secrets: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut seen = HashSet::new();
        let mut values: Vec<String> = secrets
            .into_iter()
            .map(Into::into)
            .filter(|s| !s.is_empty() && seen.insert(s.clone()))
            .collect();
        values.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        let max_len = values.first().map_or(0, String::len);
        let entries = values.into_iter().map(SecretEntry::new).collect();
        Self {
            entries,
            max_len,
            placeholder: DEFAULT_EXACT_PLACEHOLDER.to_owned(),
            carry: String::new(),
            masked_prefix: 0,
            utf8_carry: Vec::new(),
        }
    }

    /// Override the replacement placeholder (default: `<redacted>`).
    #[must_use]
    pub fn with_placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Returns `true` when no exact secret values are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Byte length of the longest registered secret (0 when empty).
    #[must_use]
    pub fn max_secret_len(&self) -> usize {
        self.max_len
    }

    /// Returns the currently held partial secret prefix without releasing it.
    #[must_use]
    pub fn held_back(&self) -> &str {
        &self.carry
    }

    /// Feed a UTF-8 string chunk and return the safely scrubbed prefix that cannot be completed
    /// or extended into any registered secret by subsequent chunks.
    pub fn feed(&mut self, chunk: &str) -> String {
        if self.entries.is_empty() {
            return chunk.to_owned();
        }
        if chunk.is_empty() && self.carry.is_empty() {
            return String::new();
        }
        let mut raw = std::mem::take(&mut self.carry);
        raw.push_str(chunk);

        let raw_bytes = raw.as_bytes();
        let mut seen_bytes = [false; 256];
        for &b in raw_bytes {
            seen_bytes[usize::from(b)] = true;
        }
        let present: Vec<&SecretEntry> = self
            .entries
            .iter()
            .filter(|e| seen_bytes[usize::from(e.sig_a)] && seen_bytes[usize::from(e.sig_b)])
            .collect();

        let tail_start = raw_bytes.len().saturating_sub(self.max_len);
        let mut tail_bytes = [false; 256];
        for &b in &raw_bytes[tail_start..] {
            tail_bytes[usize::from(b)] = true;
        }
        let mut held = 0usize;
        for entry in &self.entries {
            if tail_bytes[usize::from(entry.first_byte)] {
                held = held.max(partial_prefix_len(raw_bytes, entry, held));
            }
        }

        let spans = merged_spans(&raw, &present, self.masked_prefix);
        self.release(raw, spans, held)
    }

    fn release(&mut self, raw: String, spans: Vec<(usize, usize)>, held: usize) -> String {
        let mut cut = raw.len() - held;
        while cut > 0 && !raw.is_char_boundary(cut) {
            cut -= 1;
        }
        if spans.is_empty() && held == 0 {
            return raw;
        }

        let already_masked = std::mem::take(&mut self.masked_prefix);
        let mut out = String::with_capacity(cut);
        let mut copied = 0;
        for (start, end) in spans {
            if start >= cut {
                self.masked_prefix = already_masked.saturating_sub(cut);
                break;
            }
            if end > cut {
                // Keep a whole match when possible. For long overlap chains, emit one
                // placeholder now and remember which bytes of the bounded carry it covers.
                if raw.len() - start <= self.max_len {
                    cut = start;
                    self.masked_prefix = already_masked.saturating_sub(cut);
                    break;
                }
                self.masked_prefix = end - cut;
            }
            out.push_str(&raw[copied..start]);
            if start >= already_masked {
                out.push_str(&self.placeholder);
            }
            copied = end.min(cut);
            if end >= cut {
                break;
            }
        }
        out.push_str(&raw[copied..cut]);
        self.carry = raw[cut..].to_owned();
        out
    }

    /// Feed an arbitrary byte slice, holding any incomplete trailing multi-byte UTF-8 sequence
    /// (up to 3 bytes) across chunk boundaries so UTF-8 secrets split mid-codepoint are matched
    /// whole and never emitted raw or corrupted.
    pub fn feed_bytes(&mut self, chunk: &[u8]) -> String {
        if chunk.is_empty() {
            return String::new();
        }
        let combined = if self.utf8_carry.is_empty() {
            chunk
        } else {
            self.utf8_carry.extend_from_slice(chunk);
            &self.utf8_carry
        };
        let (complete, trailing) = split_incomplete_utf8_tail(combined);
        let decoded = String::from_utf8_lossy(complete).into_owned();
        let next_carry = trailing.to_vec();
        self.utf8_carry = next_carry;
        if decoded.is_empty() {
            return String::new();
        }
        self.feed(&decoded)
    }

    /// Discard pending input when a bounded log omits a line. Preserve registered secrets.
    pub fn discard_pending(&mut self) {
        self.carry.clear();
        self.utf8_carry.clear();
        self.masked_prefix = 0;
    }

    /// Flush all remaining held bytes/characters at end-of-stream, scrubbing any complete secret
    /// values and clearing internal buffers.
    pub fn finish(&mut self) -> String {
        let mut out = String::new();
        if !self.utf8_carry.is_empty() {
            let leftover = std::mem::take(&mut self.utf8_carry);
            let decoded = String::from_utf8_lossy(&leftover);
            out.push_str(&self.feed(&decoded));
        }
        let carry = std::mem::take(&mut self.carry);
        if !carry.is_empty() {
            let all: Vec<&SecretEntry> = self.entries.iter().collect();
            let spans = merged_spans(&carry, &all, self.masked_prefix);
            out.push_str(&self.release(carry, spans, 0));
        }
        out
    }
}

/// One-shot exact-value scrubber for a complete string in hand.
pub fn redact_exact_values(text: &str, secrets: &[&str]) -> String {
    if text.is_empty() || secrets.is_empty() {
        return text.to_owned();
    }
    let mut scrubber = ExactValueStreamScrubber::new(secrets.iter().copied());
    let mut out = scrubber.feed(text);
    out.push_str(&scrubber.finish());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secret_across_every_two_chunk_and_single_char_boundary() {
        let secret = "opaque-vault-secret-9f8e7d6c";
        let full = format!("prefix {secret} suffix");

        for split in 0..=full.len() {
            let mut s = ExactValueStreamScrubber::new([secret]);
            let a = s.feed(&full[..split]);
            assert!(
                !a.contains(secret),
                "split={split} leaked in chunk 1: {a:?}"
            );
            let b = s.feed(&full[split..]);
            let c = s.finish();
            let combined = format!("{a}{b}{c}");
            assert_eq!(combined, "prefix <redacted> suffix", "split={split}");
            assert!(!combined.contains("opaque-vault"), "split={split}");
        }

        // Single-char streaming.
        let mut s = ExactValueStreamScrubber::new([secret]);
        let mut combined = String::new();
        for ch in full.chars() {
            let part = s.feed(&ch.to_string());
            assert!(!part.contains(secret));
            combined.push_str(&part);
        }
        combined.push_str(&s.finish());
        assert_eq!(combined, "prefix <redacted> suffix");
    }

    #[test]
    fn redacts_multibyte_utf8_secret_split_one_byte_at_a_time() {
        let secret = "密钥-s3cr3t-🔑";
        let full = format!("前缀:{secret}:后缀🦀");
        let bytes = full.as_bytes();

        let mut scrubber = ExactValueStreamScrubber::new([secret]);
        let mut emitted = String::new();
        for b in bytes {
            let part = scrubber.feed_bytes(&[*b]);
            assert!(!part.contains("s3cr3t"));
            assert!(!part.contains("密钥"));
            emitted.push_str(&part);
        }
        emitted.push_str(&scrubber.finish());
        assert_eq!(emitted, "前缀:<redacted>:后缀🦀");
    }

    #[test]
    fn holds_prefix_of_longer_secret_until_disambiguated() {
        let short = "tok-alpha";
        let long = "tok-alpha-extended";
        let mut s = ExactValueStreamScrubber::new([short, long]);

        // Feeding `short` alone must hold it back because `long` can still arrive.
        let out1 = s.feed("hdr tok-alpha");
        assert_eq!(out1, "hdr ");
        assert_eq!(s.held_back(), "tok-alpha");

        // Completing `long` masks the whole longer secret as a single placeholder.
        let out2 = s.feed("-extended done");
        let out3 = s.finish();
        assert_eq!(format!("{out1}{out2}{out3}"), "hdr <redacted> done");

        // If a non-matching suffix arrives instead, `short` is masked and suffix survives.
        let mut s2 = ExactValueStreamScrubber::new([short, long]);
        let a = s2.feed("hdr tok-alpha");
        let b = s2.feed(" ok");
        let c = s2.finish();
        assert_eq!(format!("{a}{b}{c}"), "hdr <redacted> ok");
    }

    #[test]
    fn fused_self_overlaps_are_one_mask_at_every_split() {
        for (secret, fused) in [
            ("aSECRET123456a", "aSECRET123456aSECRET123456a"),
            ("\u{9375}abc\u{9375}", "\u{9375}abc\u{9375}abc\u{9375}"),
        ] {
            assert_eq!(redact_exact_values(fused, &[secret]), "<redacted>");
            for split in 0..=fused.len() {
                let mut s = ExactValueStreamScrubber::new([secret]);
                let mut out = s.feed_bytes(&fused.as_bytes()[..split]);
                out.push_str(&s.feed_bytes(&fused.as_bytes()[split..]));
                out.push_str(&s.finish());
                assert_eq!(out, "<redacted>", "split={split}");
            }
        }
    }

    #[test]
    fn self_overlapping_secret_streams_without_unbounded_hold() {
        let secret = "12341234";
        let mut s = ExactValueStreamScrubber::new([secret]);
        let mut out = String::new();
        for _ in 0..20 {
            out.push_str(&s.feed("1234"));
            assert!(
                s.held_back().len() <= s.max_secret_len(),
                "held_back grew unboundedly: {:?}",
                s.held_back()
            );
        }
        out.push_str(&s.finish());
        // Every four-byte shift overlaps, so the whole chain is one span.
        assert_eq!(out, "<redacted>");
    }

    #[test]
    fn partial_non_secret_prefix_flushes_cleanly_on_finish() {
        let mut s = ExactValueStreamScrubber::new(["super-secret-value"]);
        let a = s.feed("hello super-");
        assert_eq!(a, "hello ");
        assert_eq!(s.held_back(), "super-");
        assert_eq!(s.finish(), "super-");
        assert!(s.held_back().is_empty());
    }

    #[test]
    fn clean_stream_releases_immediately_and_one_shot_matches() {
        let mut s =
            ExactValueStreamScrubber::new(["secret-token-xyz"]).with_placeholder("[REDACTED]");
        let out = s.feed("ordinary log output");
        assert_eq!(out, "ordinary log output");
        assert!(s.held_back().is_empty());
        assert_eq!(s.finish(), "");

        assert_eq!(
            redact_exact_values("x secret-token-xyz y", &["secret-token-xyz"]),
            "x <redacted> y"
        );
    }

    #[test]
    fn single_byte_secrets_do_not_collide_with_placeholder() {
        assert_eq!(redact_exact_values("hello", &["e"]), "h<redacted>llo");
        assert_eq!(redact_exact_values("a<b", &["<"]), "a<redacted>b");
        assert_eq!(
            redact_exact_values("<e>", &["<", "e"]),
            "<redacted><redacted>>"
        );
        // Streaming single-byte secrets that also appear inside `<redacted>`.
        let mut s = ExactValueStreamScrubber::new(["e", "<", "r", "d"]);
        let out = format!("{}{}", s.feed("ab<ef"), s.finish());
        assert_eq!(out, "ab<redacted><redacted>f");
    }

    #[test]
    fn cut_before_multibyte_prefix_does_not_split_a_character() {
        let mut s = ExactValueStreamScrubber::new(["\u{1f511}xyz", "aa"]);
        assert_eq!(s.feed("aa\u{1f511}"), "<redacted>");
        assert_eq!(s.feed("xyz"), "<redacted>");
        assert_eq!(s.finish(), "");
    }

    #[test]
    fn overlapping_spans_straddling_a_partial_prefix_are_masked_together() {
        for (secrets, first, last) in [
            (vec!["abcdef", "defabc"], "abcdefabc", " ok"),
            (vec!["abcdef", "efgh", "ghZZ"], "abcdefgh", "xx"),
        ] {
            for split in 0..=first.len() {
                let mut s = ExactValueStreamScrubber::new(secrets.iter().copied());
                let mut out = s.feed(&first[..split]);
                out.push_str(&s.feed(&first[split..]));
                out.push_str(&s.feed(last));
                out.push_str(&s.finish());
                assert_eq!(out, format!("<redacted>{last}"), "split={split}");
            }
        }
    }

    #[test]
    fn alternating_overlap_chains_keep_bounded_carry() {
        let mut s = ExactValueStreamScrubber::new(["ab", "ba"]);
        let mut out = String::new();
        for _ in 0..100 {
            out.push_str(&s.feed("ab"));
            assert!(s.held_back().len() <= s.max_secret_len());
        }
        out.push_str(&s.finish());
        assert_eq!(out, "<redacted>");
    }

    #[test]
    fn overlapping_non_nested_secrets_merge_without_tail_leak() {
        assert_eq!(
            redact_exact_values("abcdefghi", &["abcdef", "defghi"]),
            "<redacted>"
        );
        assert_eq!(
            redact_exact_values("pre abcdefghi post", &["abcdef", "defghi"]),
            "pre <redacted> post"
        );
        // Split across chunk boundaries too.
        for split in 0..="pre abcdefghi post".len() {
            let full = "pre abcdefghi post";
            let mut s = ExactValueStreamScrubber::new(["abcdef", "defghi"]);
            let a = s.feed(&full[..split]);
            let b = s.feed(&full[split..]);
            let c = s.finish();
            let combined = format!("{a}{b}{c}");
            assert!(!combined.contains("abcdef"), "split={split}: {combined:?}");
            assert!(!combined.contains("defghi"), "split={split}: {combined:?}");
            assert!(!combined.contains("ghi"), "split={split}: {combined:?}");
            assert_eq!(combined, "pre <redacted> post", "split={split}");
        }
    }
}
