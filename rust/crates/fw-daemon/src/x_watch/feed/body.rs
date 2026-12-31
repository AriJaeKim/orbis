//! Post text and media links from untrusted feed bodies. HTML is tokenized for its text
//! and image links. It is never rendered, and no media is fetched here.

use super::{clip, sanitize_inline};
use crate::dynamic_rag::truncate_utf8_bytes;
use html5gum::{DefaultEmitter, Token, Tokenizer};

pub(crate) const MAX_SUMMARY_BYTES: usize = 1024;
pub(crate) const MAX_MEDIA_URLS: usize = 4;
pub(crate) const MAX_MEDIA_URL_BYTES: usize = 1024;
/// Markup read from one element. The rest is ignored.
const MAX_RAW_BYTES: usize = 32 * 1024;

/// Which element a body came from. The first text of the lowest kind wins.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Source {
    Summary,
    Content,
    Media,
}

/// Body text and media links collected for one feed item.
#[derive(Default)]
pub(super) struct Body {
    open: Option<Source>,
    /// Elements open inside the body, as in Atom `type="xhtml"`.
    depth: usize,
    /// The depth of an open XHTML `<script>` or `<style>`. Nothing inside it is kept.
    hidden: Option<usize>,
    raw: String,
    text: Option<(Source, String)>,
    media: Vec<String>,
}

impl Body {
    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub(super) fn start(&mut self, source: Source) {
        self.open = Some(source);
        self.depth = 0;
        self.hidden = None;
        self.raw.clear();
    }

    pub(super) fn enter(&mut self, tag: &str) {
        self.depth += 1;
        self.push(" ");
        if self.hidden.is_none() && is_hidden(tag.to_ascii_lowercase().as_bytes()) {
            self.hidden = Some(self.depth);
        }
    }

    pub(super) fn push(&mut self, text: &str) {
        if self.hidden.is_some() {
            return;
        }
        let room = MAX_RAW_BYTES.saturating_sub(self.raw.len());
        self.raw.push_str(truncate_utf8_bytes(text, room));
    }

    /// Handle an end tag. The body ends with the element that started it.
    pub(super) fn leave(&mut self) {
        if self.depth > 0 {
            if self.hidden == Some(self.depth) {
                self.hidden = None;
            }
            self.depth -= 1;
            self.push(" ");
            return;
        }
        let Some(source) = self.open.take() else {
            return;
        };
        let raw = std::mem::take(&mut self.raw);
        let text = self.read_html(&raw);
        if !text.is_empty() && self.text.as_ref().is_none_or(|(kept, _)| source < *kept) {
            self.text = Some((source, text));
        }
    }

    pub(super) fn add_media(&mut self, raw: Option<String>) {
        if self.hidden.is_none()
            && self.media.len() < MAX_MEDIA_URLS
            && let Some(url) = raw.as_deref().and_then(media_url)
            && !self.media.contains(&url)
        {
            self.media.push(url);
        }
    }

    /// Text of `raw` without tags, scripts or styles. Image links go to `media`.
    fn read_html(&mut self, raw: &str) -> String {
        let mut emitter = DefaultEmitter::default();
        emitter.naively_switch_states(true);
        let mut text = Vec::new();
        let mut hidden = false;
        for token in Tokenizer::new_with_emitter(raw, emitter) {
            let Ok(token) = token;
            match token {
                Token::String(part) if !hidden => text.extend_from_slice(&part),
                Token::StartTag(tag) => {
                    if tag.name.as_slice() == b"img" {
                        self.add_media(
                            tag.attributes
                                .get(b"src".as_slice())
                                .map(|src| String::from_utf8_lossy(src).into_owned()),
                        );
                    }
                    if is_hidden(&tag.name) {
                        hidden = true;
                    } else if !is_inline(&tag.name) {
                        text.push(b' ');
                    }
                }
                Token::EndTag(tag) => {
                    if is_hidden(&tag.name) {
                        hidden = false;
                    } else if !is_inline(&tag.name) {
                        text.push(b' ');
                    }
                }
                _ => {}
            }
        }
        clip(sanitize_inline(&String::from_utf8_lossy(&text)), MAX_SUMMARY_BYTES)
    }

    pub(super) fn finish(self) -> (Option<String>, Vec<String>) {
        (self.text.map(|(_, text)| text), self.media)
    }
}

fn is_hidden(tag: &[u8]) -> bool {
    matches!(tag, b"script" | b"style")
}

/// Tags that do not separate words.
fn is_inline(tag: &[u8]) -> bool {
    matches!(
        tag,
        b"a" | b"abbr" | b"b" | b"code" | b"em" | b"font" | b"i" | b"mark" | b"s" | b"small"
            | b"span" | b"strong" | b"sub" | b"sup" | b"u" | b"wbr"
    )
}

/// A public `http(s)` link in normalized form, under the same rules as a feed URL. An
/// oversized link is rejected, not cut, because a cut link points somewhere else.
pub(super) fn public_url(raw: &str, limit: usize) -> Option<String> {
    let raw = raw.trim_matches(|c: char| c.is_ascii_whitespace());
    if raw.len() > limit {
        return None;
    }
    let url = super::super::fetch::validate_url(raw).ok()?.to_string();
    (url.len() <= limit).then_some(url)
}

fn media_url(raw: &str) -> Option<String> {
    public_url(raw, MAX_MEDIA_URL_BYTES)
}

pub(crate) fn valid_summary(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_SUMMARY_BYTES && !text.chars().any(char::is_control)
}

pub(crate) fn valid_media<'a>(urls: impl ExactSizeIterator<Item = &'a str>) -> bool {
    let mut urls = urls;
    urls.len() <= MAX_MEDIA_URLS && urls.all(|url| media_url(url).as_deref() == Some(url))
}
