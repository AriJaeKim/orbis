//! HTML render safety and magic-byte MIME sniffing.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//!
//! Ported from t3code's `htmlRender/HtmlRender.ts` and `workspace/fileHeaderMimeType.ts`. The
//! module is pure: it never touches the filesystem, it only judges bytes.
//!
//! Guarantees:
//! * A file is only treated as an HTML page when its *bytes* start like one, so a renamed `.env`,
//!   JSON, PEM key or binary payload is refused instead of rendered ([`is_html_document`]).
//! * Tags, comments, `<script>` and `<style>` blocks are located by a single left-to-right scan
//!   that never backtracks, so hostile input (unclosed tags, quotes, comments) costs linear time
//!   ([`scan_html_sources`]).
//! * Page size and viewport-height units (which make an auto-sizing frame grow forever) are
//!   validated by [`validate_html_document`].
//! * MIME types come from magic bytes, never from file extensions ([`file_header_mime_type`]).
#![forbid(unsafe_code)]

use std::fmt;

const BYTES_PER_MIB: u64 = 1024 * 1024;
/// Largest HTML page (in bytes) accepted for rendering.
pub const MAX_PAGE_BYTES: u64 = 25 * BYTES_PER_MIB;
/// How many leading bytes of a file are inspected when looking for an SVG root element.
pub const SVG_SNIFF_BYTES: usize = 4096;
const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

const PNG_SIGNATURE: &[u8] = &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
const PNG_PREFIX: &[u8] = &[0x89, b'P', b'N', b'G'];
const JPEG_SIGNATURE: &[u8] = &[0xFF, 0xD8, 0xFF];
const GIF87A_SIGNATURE: &[u8] = b"GIF87a";
const GIF89A_SIGNATURE: &[u8] = b"GIF89a";
const GIF_PREFIX: &[u8] = b"GIF8";
const RIFF_SIGNATURE: &[u8] = b"RIFF";
const WEBP_SIGNATURE: &[u8] = b"WEBP";
const RIFF_FORM_OFFSET: usize = 8;
const ICO_SIGNATURE: &[u8] = &[0, 0, 1, 0];
const BMP_SIGNATURE: &[u8] = b"BM";
const BMP_RESERVED_OFFSET: usize = 6;
const BMP_RESERVED: &[u8] = &[0, 0, 0, 0];
const FTYP_OFFSET: usize = 4;
const FTYP_BRANDS: [&[u8]; 3] = [b"ftypavif", b"ftypavis", b"ftypmif1"];
const ZIP_LOCAL_HEADER: &[u8] = &[b'P', b'K', 0x03, 0x04];
const ZIP_EMPTY_ARCHIVE: &[u8] = &[b'P', b'K', 0x05, 0x06];
const PDF_SIGNATURE: &[u8] = b"%PDF-";
const SQLITE_SIGNATURE: &[u8] = b"SQLite format 3\0";
const SHEBANG: &[u8] = b"#!";
const SCRIPT_TAG_LEN: usize = b"<script".len();
const STYLE_TAG_LEN: usize = b"<style".len();
const COMMENT_OPEN: &[u8] = b"<!--";
const CRLF: &[u8] = b"\r\n";

/// MIME types produced by [`file_header_mime_type`] and [`image_mime_from_bytes`].
pub const MIME_PNG: &str = "image/png";
pub const MIME_JPEG: &str = "image/jpeg";
pub const MIME_GIF: &str = "image/gif";
pub const MIME_WEBP: &str = "image/webp";
pub const MIME_SVG: &str = "image/svg+xml";
pub const MIME_ZIP: &str = "application/zip";
pub const MIME_PDF: &str = "application/pdf";
pub const MIME_SQLITE: &str = "application/vnd.sqlite3";
pub const MIME_PYTHON: &str = "text/x-python";
pub const MIME_JAVASCRIPT: &str = "text/javascript";
pub const MIME_RUBY: &str = "text/x-ruby";
pub const MIME_SHELL: &str = "text/x-shellscript";

/// Why a page was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HtmlRenderRefusal {
    /// The bytes do not start with `<!doctype html>` or `<html>`.
    NotHtmlDocument,
    /// The page exceeds [`MAX_PAGE_BYTES`].
    TooLarge { size_bytes: u64 },
    /// The page sizes something with a viewport-height unit such as `100vh`.
    ViewportHeight { found: String },
}

impl fmt::Display for HtmlRenderRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotHtmlDocument => write!(
                f,
                "not an HTML document: it must start with <!doctype html> or <html>"
            ),
            Self::TooLarge { size_bytes } => write!(
                f,
                "page is {size_bytes} bytes; the limit is {MAX_PAGE_BYTES} bytes"
            ),
            Self::ViewportHeight { found } => write!(
                f,
                "page uses a viewport height unit ({found}); let content set the height or use fixed pixel heights"
            ),
        }
    }
}

impl std::error::Error for HtmlRenderRefusal {}

// ---------------------------------------------------------------------------------------------
// Byte helpers
// ---------------------------------------------------------------------------------------------

/// ASCII whitespace as the HTML/JS `\s` class sees it (space, tab, LF, VT, FF, CR).
fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0B | 0x0C | b'\r')
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn is_quote(byte: u8) -> bool {
    byte == b'"' || byte == b'\''
}

fn skip_spaces(bytes: &[u8], mut at: usize) -> usize {
    while at < bytes.len() && is_space(bytes[at]) {
        at += 1;
    }
    at
}

fn starts_with_ci(bytes: &[u8], at: usize, token: &[u8]) -> bool {
    bytes.len() >= at + token.len() && bytes[at..at + token.len()].eq_ignore_ascii_case(token)
}

fn starts_with_at(bytes: &[u8], at: usize, token: &[u8]) -> bool {
    bytes.len() >= at + token.len() && &bytes[at..at + token.len()] == token
}

/// Index just past the first `token` at or after `from`, or `None`.
fn find_after(bytes: &[u8], token: &[u8], from: usize) -> Option<usize> {
    if from > bytes.len() || token.is_empty() {
        return None;
    }
    bytes[from..]
        .windows(token.len())
        .position(|window| window == token)
        .map(|offset| from + offset + token.len())
}

fn find_byte(bytes: &[u8], needle: u8, from: usize) -> Option<usize> {
    bytes
        .get(from..)?
        .iter()
        .position(|byte| *byte == needle)
        .map(|offset| from + offset)
}

fn text(bytes: &[u8], start: usize, end: usize) -> &str {
    // Every boundary this module produces sits next to an ASCII byte or the ends of a `&str`,
    // so it is a char boundary; the fallback only guards that invariant.
    std::str::from_utf8(&bytes[start..end]).unwrap_or("")
}

// ---------------------------------------------------------------------------------------------
// Document sniffing
// ---------------------------------------------------------------------------------------------

/// True when the bytes start like a page: optional BOM and whitespace, then `<!doctype html`
/// or `<html`, then whitespace or `>`. Judging bytes means a renamed `.env`, JSON file, PEM key
/// or binary payload is never rendered.
pub fn is_html_document(bytes: &[u8]) -> bool {
    let mut at = if bytes.starts_with(UTF8_BOM) {
        UTF8_BOM.len()
    } else {
        0
    };
    at = skip_spaces(bytes, at);
    if bytes.get(at) != Some(&b'<') {
        return false;
    }
    at += 1;
    if starts_with_ci(bytes, at, b"!doctype") {
        at += b"!doctype".len();
        let after_space = skip_spaces(bytes, at);
        if after_space == at || !starts_with_ci(bytes, after_space, b"html") {
            return false;
        }
        at = after_space + b"html".len();
    } else if starts_with_ci(bytes, at, b"html") {
        at += b"html".len();
    } else {
        return false;
    }
    matches!(bytes.get(at), Some(byte) if *byte == b'>' || is_space(*byte))
}

// ---------------------------------------------------------------------------------------------
// Boundary scanning
// ---------------------------------------------------------------------------------------------

/// A region of an HTML page that can carry CSS, found by [`scan_html_sources`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HtmlSource<'a> {
    /// A `<script>`: its tag attributes and its body.
    Script { attrs: &'a str, body: &'a str },
    /// A `<style>` block body.
    Style { body: &'a str },
    /// Any other start tag: the text after `<` and its first letter, up to (not including) `>`.
    Tag { attrs: &'a str },
}

/// End of an attribute run starting at `at`: stops at `>` or EOF, and treats a quote right
/// after `=` as opening a value that runs to its closing quote (or EOF). One pass, no backtracking.
fn attribute_run_end(bytes: &[u8], mut at: usize) -> usize {
    while at < bytes.len() && bytes[at] != b'>' {
        if bytes[at] == b'=' {
            at = value_end(bytes, skip_spaces(bytes, at + 1));
        } else {
            at += 1;
        }
    }
    at
}

/// End of an attribute value starting at `at`: quoted values run to the closing quote or EOF,
/// unquoted ones to whitespace or `>`.
fn value_end(bytes: &[u8], at: usize) -> usize {
    match bytes.get(at) {
        Some(&quote) if is_quote(quote) => {
            find_byte(bytes, quote, at + 1).map_or(bytes.len(), |close| close + 1)
        }
        _ => {
            let mut end = at;
            while end < bytes.len() && !is_space(bytes[end]) && bytes[end] != b'>' {
                end += 1;
            }
            end
        }
    }
}

fn is_tag_name_end(bytes: &[u8], at: usize) -> bool {
    matches!(bytes.get(at), Some(byte) if is_space(*byte) || *byte == b'/' || *byte == b'>')
}

/// End of a comment whose `<!--` starts at `start`: `<!-->` and `<!--->` are empty comments;
/// otherwise it ends at `-->` or `--!>`; an unclosed comment runs to EOF.
fn comment_end(bytes: &[u8], start: usize) -> usize {
    let open_end = start + COMMENT_OPEN.len();
    if bytes.get(open_end) == Some(&b'>') {
        return open_end + 1;
    }
    if starts_with_at(bytes, open_end, b"->") {
        return open_end + b"->".len();
    }
    let mut at = open_end;
    while let Some(dash) = find_after(bytes, b"--", at) {
        if bytes.get(dash) == Some(&b'>') {
            return dash + 1;
        }
        if starts_with_at(bytes, dash, b"!>") {
            return dash + b"!>".len();
        }
        // Re-examine from the second dash so `--->` still closes.
        at = dash - 1;
    }
    bytes.len()
}

/// Body of a raw-text element (`script`/`style`) starting at `from`: returns
/// `(body_end, resume_at)` for the first `</name\s*>`, or EOF for both when unclosed.
fn raw_text_end(bytes: &[u8], from: usize, name: &[u8]) -> (usize, usize) {
    let mut at = from;
    while let Some(lt) = find_byte(bytes, b'<', at) {
        if bytes.get(lt + 1) == Some(&b'/') && starts_with_ci(bytes, lt + 2, name) {
            let after_name = skip_spaces(bytes, lt + 2 + name.len());
            if bytes.get(after_name) == Some(&b'>') {
                return (lt, after_name + 1);
            }
        }
        at = lt + 1;
    }
    (bytes.len(), bytes.len())
}

/// Scan a page once, left to right, and report every region that can carry CSS. Comments are
/// skipped whole; unclosed comments, tags, quotes and raw-text blocks consume through EOF, which
/// keeps the scan linear in the page size.
pub fn scan_html_sources(html: &str) -> Vec<HtmlSource<'_>> {
    let bytes = html.as_bytes();
    let mut sources = Vec::new();
    let mut at = 0;
    while let Some(lt) = find_byte(bytes, b'<', at) {
        if starts_with_at(bytes, lt, COMMENT_OPEN) {
            at = comment_end(bytes, lt);
        } else if starts_with_ci(bytes, lt + 1, b"script")
            && is_tag_name_end(bytes, lt + SCRIPT_TAG_LEN)
        {
            let attrs_start = lt + SCRIPT_TAG_LEN;
            let attrs_end = attribute_run_end(bytes, attrs_start);
            let body_start = (attrs_end + 1).min(bytes.len());
            let (body_end, resume) = raw_text_end(bytes, body_start, b"script");
            sources.push(HtmlSource::Script {
                attrs: text(bytes, attrs_start, attrs_end),
                body: text(bytes, body_start, body_end),
            });
            at = resume;
        } else if starts_with_ci(bytes, lt + 1, b"style")
            && is_tag_name_end(bytes, lt + STYLE_TAG_LEN)
        {
            let body_start =
                find_byte(bytes, b'>', lt + STYLE_TAG_LEN).map_or(bytes.len(), |gt| gt + 1);
            let (body_end, resume) = raw_text_end(bytes, body_start, b"style");
            sources.push(HtmlSource::Style {
                body: text(bytes, body_start, body_end),
            });
            at = resume;
        } else if bytes.get(lt + 1).is_some_and(u8::is_ascii_alphabetic) {
            let attrs_start = lt + 2;
            let attrs_end = attribute_run_end(bytes, attrs_start);
            sources.push(HtmlSource::Tag {
                attrs: text(bytes, attrs_start, attrs_end),
            });
            at = attrs_end;
        } else {
            at = lt + 1;
        }
    }
    sources
}

/// Inside one tag, collect each `style=` value while skipping other attributes' quoted values
/// (a `title` that mentions `style=` is not a style).
fn style_attribute_values(attrs: &str) -> Vec<&str> {
    let bytes = attrs.as_bytes();
    let mut values = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if let Some((start, end, next)) = style_attribute_at(bytes, at) {
            values.push(text(bytes, start, end));
            at = next;
        } else if bytes[at] == b'=' {
            at = value_end(bytes, skip_spaces(bytes, at + 1));
        } else {
            at += 1;
        }
    }
    values
}

/// If whitespace at `at` starts `\sstyle\s*=\s*value`, return `(value_start, value_end, next)`.
fn style_attribute_at(bytes: &[u8], at: usize) -> Option<(usize, usize, usize)> {
    if !is_space(bytes[at]) || !starts_with_ci(bytes, at + 1, b"style") {
        return None;
    }
    let eq = skip_spaces(bytes, at + 1 + b"style".len());
    if bytes.get(eq) != Some(&b'=') {
        return None;
    }
    let start = skip_spaces(bytes, eq + 1);
    match bytes.get(start) {
        Some(&quote) if is_quote(quote) => {
            let close = find_byte(bytes, quote, start + 1);
            let end = close.unwrap_or(bytes.len());
            Some((start + 1, end, close.map_or(bytes.len(), |c| c + 1)))
        }
        _ => {
            let end = value_end(bytes, start);
            (end > start).then_some((start, end, end))
        }
    }
}

/// A script is not markup, so take any `<style>` block or `style=` attribute it spells out,
/// skipping its comments.
fn script_style_values(body: &str) -> Vec<&str> {
    let bytes = body.as_bytes();
    let mut values = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if starts_with_at(bytes, at, COMMENT_OPEN) {
            at = find_after(bytes, b"-->", at + COMMENT_OPEN.len()).unwrap_or(bytes.len());
        } else if bytes[at] == b'<'
            && starts_with_ci(bytes, at + 1, b"style")
            && is_tag_name_end(bytes, at + STYLE_TAG_LEN)
        {
            let body_start =
                find_byte(bytes, b'>', at + STYLE_TAG_LEN).map_or(bytes.len(), |gt| gt + 1);
            let (body_end, resume) = raw_text_end(bytes, body_start, b"style");
            values.push(text(bytes, body_start, body_end));
            at = resume;
        } else if let Some((start, end, next)) = style_attribute_at(bytes, at) {
            values.push(text(bytes, start, end));
            at = next;
        } else {
            at += 1;
        }
    }
    values
}

// ---------------------------------------------------------------------------------------------
// Viewport-height units
// ---------------------------------------------------------------------------------------------

fn digits_end(bytes: &[u8], from: usize) -> usize {
    let mut end = from;
    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
    }
    end
}

/// Match `[+-]?number[e±n][sld]?v(h|b|max)` at `at` (case-insensitive), not preceded by an
/// identifier character and not followed by one. Returns the end of the match.
fn viewport_unit_at(bytes: &[u8], at: usize) -> Option<usize> {
    if at > 0
        && (is_word(bytes[at - 1]) || matches!(bytes[at - 1], b'.' | b'+' | b'/' | b'\\' | b'-'))
    {
        return None;
    }
    let mut i = at;
    if matches!(bytes.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    let int_end = digits_end(bytes, i);
    let has_int = int_end > i;
    i = int_end;
    if bytes.get(i) == Some(&b'.') && digits_end(bytes, i + 1) > i + 1 {
        i = digits_end(bytes, i + 1);
    } else if !has_int {
        return None;
    }
    if bytes.get(i).is_some_and(|b| b.eq_ignore_ascii_case(&b'e')) {
        let mut exp = i + 1;
        if matches!(bytes.get(exp), Some(b'+' | b'-')) {
            exp += 1;
        }
        if digits_end(bytes, exp) > exp {
            i = digits_end(bytes, exp);
        }
    }
    if bytes
        .get(i)
        .is_some_and(|b| matches!(b.to_ascii_lowercase(), b's' | b'l' | b'd'))
    {
        i += 1;
    }
    if !bytes.get(i).is_some_and(|b| b.eq_ignore_ascii_case(&b'v')) {
        return None;
    }
    i += 1;
    i += if starts_with_ci(bytes, i, b"max") {
        b"max".len()
    } else if starts_with_ci(bytes, i, b"h") || starts_with_ci(bytes, i, b"b") {
        1
    } else {
        return None;
    };
    match bytes.get(i) {
        Some(b) if is_word(*b) || *b == b'-' => None,
        _ => Some(i),
    }
}

/// First viewport-height length in raw text (attribute values and scripts).
fn find_viewport_unit(raw: &str) -> Option<&str> {
    let bytes = raw.as_bytes();
    (0..bytes.len()).find_map(|at| viewport_unit_at(bytes, at).map(|end| text(bytes, at, end)))
}

/// End of a CSS string starting at `at` (an opening quote): escapes are honoured and an
/// unclosed string ends before a newline, as CSS ends it there.
fn css_string_end(bytes: &[u8], at: usize) -> usize {
    let quote = bytes[at];
    let mut i = at + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += if starts_with_at(bytes, i + 1, CRLF) {
                    1 + CRLF.len()
                } else {
                    2
                };
            }
            b'\r' | b'\n' | 0x0C => return i,
            byte if byte == quote => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

/// First viewport-height length in CSS, skipping comments, strings and unquoted `url()` bodies so
/// generated text such as `content:"100vh"` passes.
fn find_viewport_unit_in_css(css: &str) -> Option<&str> {
    let bytes = css.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b'\\' {
            at += 2;
        } else if starts_with_ci(bytes, at, b"url(")
            && !bytes
                .get(skip_spaces(bytes, at + b"url(".len()))
                .is_some_and(|b| is_quote(*b))
        {
            at = find_byte(bytes, b')', at).map_or(bytes.len(), |close| close + 1);
        } else if starts_with_at(bytes, at, b"/*") {
            at = find_after(bytes, b"*/", at + 2).unwrap_or(bytes.len());
        } else if is_quote(byte) {
            at = css_string_end(bytes, at);
        } else if let Some(end) = viewport_unit_at(bytes, at) {
            return Some(text(bytes, at, end));
        } else {
            at += 1;
        }
    }
    None
}

/// First viewport-height length (`100vh`, `50dvh`, `-1.5svb`, `2e1lvmax`...) that would make an
/// auto-sizing frame grow again and again. `vmin` is allowed: the frame width caps it.
pub fn find_viewport_height_unit(html: &str) -> Option<String> {
    for source in scan_html_sources(html) {
        let found = match source {
            HtmlSource::Script { attrs, body } => style_attribute_values(attrs)
                .into_iter()
                .find_map(find_viewport_unit)
                .or_else(|| {
                    script_style_values(body)
                        .into_iter()
                        .find_map(find_viewport_unit)
                }),
            HtmlSource::Tag { attrs } => style_attribute_values(attrs)
                .into_iter()
                .find_map(find_viewport_unit),
            HtmlSource::Style { body } => find_viewport_unit_in_css(body),
        };
        if let Some(found) = found {
            return Some(found.to_owned());
        }
    }
    None
}

/// Full safety check for a page read from disk: it must start like HTML, fit
/// [`MAX_PAGE_BYTES`], be valid UTF-8, and avoid viewport-height units.
pub fn validate_html_document(bytes: &[u8]) -> Result<&str, HtmlRenderRefusal> {
    let size_bytes = bytes.len() as u64;
    if size_bytes > MAX_PAGE_BYTES {
        return Err(HtmlRenderRefusal::TooLarge { size_bytes });
    }
    if !is_html_document(bytes) {
        return Err(HtmlRenderRefusal::NotHtmlDocument);
    }
    let html = std::str::from_utf8(bytes).map_err(|_| HtmlRenderRefusal::NotHtmlDocument)?;
    match find_viewport_height_unit(html) {
        Some(found) => Err(HtmlRenderRefusal::ViewportHeight { found }),
        None => Ok(html),
    }
}

// ---------------------------------------------------------------------------------------------
// Magic-byte MIME sniffing
// ---------------------------------------------------------------------------------------------

/// PNG, JPEG, GIF and WebP by signature.
pub fn image_mime_from_bytes(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(PNG_SIGNATURE) {
        Some(MIME_PNG)
    } else if bytes.starts_with(JPEG_SIGNATURE) {
        Some(MIME_JPEG)
    } else if bytes.starts_with(GIF87A_SIGNATURE) || bytes.starts_with(GIF89A_SIGNATURE) {
        Some(MIME_GIF)
    } else if bytes.starts_with(RIFF_SIGNATURE)
        && starts_with_at(bytes, RIFF_FORM_OFFSET, WEBP_SIGNATURE)
    {
        Some(MIME_WEBP)
    } else {
        None
    }
}

/// True when the bytes are an image the renderer may inline: PNG, JPEG, GIF, ICO, BMP, WebP,
/// AVIF or an SVG document. Judges bytes, so renamed files or symlinks cannot inline secrets.
pub fn is_image_bytes(bytes: &[u8]) -> bool {
    bytes.starts_with(PNG_PREFIX)
        || bytes.starts_with(JPEG_SIGNATURE)
        || bytes.starts_with(GIF_PREFIX)
        || bytes.starts_with(ICO_SIGNATURE)
        || (bytes.starts_with(BMP_SIGNATURE)
            && starts_with_at(bytes, BMP_RESERVED_OFFSET, BMP_RESERVED))
        || (bytes.starts_with(RIFF_SIGNATURE)
            && starts_with_at(bytes, RIFF_FORM_OFFSET, WEBP_SIGNATURE))
        || FTYP_BRANDS
            .iter()
            .any(|brand| starts_with_at(bytes, FTYP_OFFSET, brand))
        || has_svg_root(&bytes[..bytes.len().min(SVG_SNIFF_BYTES)])
}

/// Skip a doctype declaration starting after `<!doctype`: quoted strings, an internal subset in
/// brackets (with its comments and processing instructions), up to the closing `>`.
fn after_doctype(bytes: &[u8], from: usize) -> Option<usize> {
    let mut in_subset = false;
    let mut at = from;
    while at < bytes.len() {
        let byte = bytes[at];
        if is_quote(byte) {
            at = find_after(bytes, &[byte], at + 1)?;
        } else if in_subset && starts_with_at(bytes, at, COMMENT_OPEN) {
            at = find_after(bytes, b"-->", at + COMMENT_OPEN.len())?;
        } else if in_subset && starts_with_at(bytes, at, b"<?") {
            at = find_after(bytes, b"?>", at + 2)?;
        } else if byte == b'>' && !in_subset {
            return Some(at + 1);
        } else {
            if byte == b'[' {
                in_subset = true;
            } else if byte == b']' {
                in_subset = false;
            }
            at += 1;
        }
    }
    None
}

/// True when, after any XML declaration, comments and doctype, the first element is `<svg`.
/// XML names are case-sensitive, and only whitespace, `/` or `>` can end the name here.
fn has_svg_root(bytes: &[u8]) -> bool {
    let mut at = Some(0);
    while let Some(position) = at {
        let position = skip_spaces(bytes, position);
        if starts_with_at(bytes, position, b"<?") {
            at = find_after(bytes, b"?>", position + 2);
        } else if starts_with_at(bytes, position, COMMENT_OPEN) {
            at = find_after(bytes, b"-->", position + COMMENT_OPEN.len());
        } else if starts_with_ci(bytes, position, b"<!doctype") {
            at = after_doctype(bytes, position + b"<!doctype".len());
        } else {
            return starts_with_at(bytes, position, b"<svg")
                && is_tag_name_end(bytes, position + b"<svg".len());
        }
    }
    false
}

/// Whether `word` occurs in `haystack` delimited by non-word characters (regex `\bword\b`).
fn has_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    haystack.match_indices(word).any(|(start, _)| {
        let end = start + word.len();
        (start == 0 || !is_word(bytes[start - 1])) && (end == bytes.len() || !is_word(bytes[end]))
    })
}

/// `\bpython[\d.]*\b`.
fn has_python(interpreter: &str) -> bool {
    const NAME: &str = "python";
    let bytes = interpreter.as_bytes();
    interpreter.match_indices(NAME).any(|(start, _)| {
        if start > 0 && is_word(bytes[start - 1]) {
            return false;
        }
        let name_end = start + NAME.len();
        let mut max_end = name_end;
        while bytes
            .get(max_end)
            .is_some_and(|b| b.is_ascii_digit() || *b == b'.')
        {
            max_end += 1;
        }
        (name_end..=max_end).any(|end| {
            let before = is_word(bytes[end - 1]);
            let next = bytes.get(end).is_some_and(|b| is_word(*b));
            before != next
        })
    })
}

/// Split `env` arguments into words at unquoted whitespace, then drop the quote characters.
fn shell_words(args: &str) -> Vec<String> {
    let bytes = args.as_bytes();
    let mut words = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if is_space(bytes[at]) {
            at += 1;
            continue;
        }
        let start = at;
        loop {
            match bytes.get(at) {
                Some(&quote) if is_quote(quote) => match find_byte(bytes, quote, at + 1) {
                    Some(close) => at = close + 1,
                    None => break,
                },
                Some(byte) if !is_space(*byte) => at += 1,
                _ => break,
            }
        }
        if at == start {
            at += 1; // an unclosed quote matches nothing; step over it
        } else {
            words.push(text(bytes, start, at).replace(['"', '\''], ""));
        }
    }
    words
}

/// Whether an `env` option consumes the next word as its value (`-u NAME`, `--chdir DIR`, ...).
fn env_option_takes_value(word: &str) -> bool {
    match word {
        "--argv0" | "--unset" | "--chdir" => true,
        _ => word.strip_prefix('-').is_some_and(|flags| {
            flags
                .strip_suffix(['u', 'a', 'C', 'P'])
                .is_some_and(|rest| rest.bytes().all(|b| matches!(b, b'i' | b'v' | b'0')))
        }),
    }
}

/// The interpreter a `#!` line runs. `env` runs its first operand; options (some with a separate
/// value) and `NAME=value` come before it, and `-S`/`--split-string=` values hold more words.
fn shebang_interpreter(command: &str, args: &str) -> String {
    let executable = command.rsplit('/').next().unwrap_or(command);
    if executable != "env" {
        return executable.to_owned();
    }
    let mut words = shell_words(args);
    let mut index = 0;
    while index < words.len() {
        let word = words[index].clone();
        let split = word
            .strip_prefix("-S")
            .or_else(|| word.strip_prefix("--split-string="))
            .filter(|rest| !rest.is_empty());
        if let Some(split) = split {
            words[index] = split.to_owned();
        } else if word.starts_with('-') || word.contains('=') {
            index += if env_option_takes_value(&word) { 2 } else { 1 };
        } else {
            break;
        }
    }
    words.get(index).cloned().unwrap_or_default()
}

fn mime_from_shebang(bytes: &[u8]) -> Option<&'static str> {
    if !bytes.starts_with(SHEBANG) {
        return None;
    }
    let line_end = find_byte(bytes, b'\n', 0).unwrap_or(bytes.len());
    let line = String::from_utf8_lossy(&bytes[SHEBANG.len()..line_end]);
    let line = line.trim_start_matches([' ', '\t']);
    let command_end = line.find([' ', '\t']).unwrap_or(line.len());
    let (command, args) = line.split_at(command_end);
    if command.is_empty() {
        return None;
    }
    let interpreter = shebang_interpreter(command, args);
    if has_python(&interpreter) {
        Some(MIME_PYTHON)
    } else if has_word(&interpreter, "node") || has_word(&interpreter, "nodejs") {
        Some(MIME_JAVASCRIPT)
    } else if has_word(&interpreter, "ruby") {
        Some(MIME_RUBY)
    } else if ["sh", "bash", "zsh", "fish"]
        .iter()
        .any(|shell| has_word(&interpreter, shell))
    {
        Some(MIME_SHELL)
    } else {
        None
    }
}

/// MIME type from a file's leading bytes: PNG, JPEG, GIF, WebP, ZIP, PDF, SQLite, SVG and script
/// shebangs. Never trusts the file name; unknown content returns `None`.
pub fn file_header_mime_type(bytes: &[u8]) -> Option<&'static str> {
    if let Some(image) = image_mime_from_bytes(bytes) {
        return Some(image);
    }
    if bytes.starts_with(ZIP_LOCAL_HEADER) || bytes.starts_with(ZIP_EMPTY_ARCHIVE) {
        return Some(MIME_ZIP);
    }
    if bytes.starts_with(PDF_SIGNATURE) {
        return Some(MIME_PDF);
    }
    if bytes.starts_with(SQLITE_SIGNATURE) {
        return Some(MIME_SQLITE);
    }
    if has_svg_root(&bytes[..bytes.len().min(SVG_SNIFF_BYTES)]) {
        return Some(MIME_SVG);
    }
    mime_from_shebang(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const REPEAT: usize = 200_000;
    const LINEAR_BUDGET: Duration = Duration::from_secs(10);

    fn viewport(html: &str) -> Option<String> {
        find_viewport_height_unit(html)
    }

    // ---- document sniffing ----

    #[test]
    fn accepts_real_documents() {
        for ok in [
            "<!doctype html><html></html>",
            "<!DOCTYPE HTML>\n<html>",
            "  \n\t<html lang=\"en\">",
            "<HTML>",
            "<!doctype   html >",
        ] {
            assert!(is_html_document(ok.as_bytes()), "{ok}");
        }
        let mut with_bom = UTF8_BOM.to_vec();
        with_bom.extend_from_slice(b"<html>");
        assert!(is_html_document(&with_bom));
    }

    #[test]
    fn refuses_renamed_secret_and_config_files() {
        for bad in [
            "API_KEY=sk-live-123\nDB_URL=postgres://x",
            "{\"token\":\"abc\"}",
            "-----BEGIN PRIVATE KEY-----\nMIIE",
            "# <html> in a comment",
            "<!doctypehtml>",
            "<htmlx>",
            "<html",
            "<!doctype svg>",
            "",
            "<?xml version=\"1.0\"?><html>",
        ] {
            assert!(!is_html_document(bad.as_bytes()), "{bad:?}");
        }
    }

    #[test]
    fn refuses_binary_payloads() {
        assert!(!is_html_document(&[0x89, b'P', b'N', b'G', 0, 1, 2]));
        assert!(!is_html_document(&[0xFF, 0xFE, b'<', 0, b'h', 0]));
        assert!(!is_html_document(b"PK\x03\x04<html>"));
        assert!(!is_html_document(&[0u8; 64]));
    }

    #[test]
    fn validation_reports_each_refusal() {
        assert_eq!(
            validate_html_document(b"SECRET=1"),
            Err(HtmlRenderRefusal::NotHtmlDocument)
        );
        assert_eq!(
            validate_html_document(b"<html><body style=\"height:100vh\">"),
            Err(HtmlRenderRefusal::ViewportHeight {
                found: "100vh".into()
            })
        );
        assert_eq!(
            validate_html_document(b"<html>\xFF\xFE</html>"),
            Err(HtmlRenderRefusal::NotHtmlDocument)
        );
        assert!(validate_html_document(b"<!doctype html><html><p>hi</p></html>").is_ok());
        let huge = vec![b' '; MAX_PAGE_BYTES as usize + 1];
        assert_eq!(
            validate_html_document(&huge),
            Err(HtmlRenderRefusal::TooLarge {
                size_bytes: MAX_PAGE_BYTES + 1
            })
        );
        assert!(HtmlRenderRefusal::NotHtmlDocument
            .to_string()
            .contains("doctype"));
    }

    // ---- boundary scanning ----

    #[test]
    fn scans_tags_scripts_and_styles() {
        let html = "<div class=a><style>p{}</style><script src=x>var a=1;</script><!-- <style>x</style> --><b>";
        assert_eq!(
            scan_html_sources(html),
            vec![
                HtmlSource::Tag {
                    attrs: "iv class=a"
                },
                HtmlSource::Style { body: "p{}" },
                HtmlSource::Script {
                    attrs: " src=x",
                    body: "var a=1;"
                },
                HtmlSource::Tag { attrs: "" },
            ]
        );
    }

    #[test]
    fn script_end_tag_must_close_and_is_case_insensitive() {
        let sources = scan_html_sources("<SCRIPT>a</scriptx></script  >b<style>c</STYLE>");
        assert_eq!(
            sources[0],
            HtmlSource::Script {
                attrs: "",
                body: "a</scriptx>"
            }
        );
        assert_eq!(sources[1], HtmlSource::Style { body: "c" });
    }

    #[test]
    fn quoted_gt_does_not_end_a_tag() {
        assert_eq!(
            scan_html_sources("<a title=\"x>y\" href=z>"),
            vec![HtmlSource::Tag {
                attrs: " title=\"x>y\" href=z"
            }]
        );
    }

    #[test]
    fn comment_forms_are_skipped() {
        for html in [
            "<!----><style>a{height:1vh}</style>",
            "<!---><style>a{height:1vh}</style>",
            "<!-- x --!><style>a{height:1vh}</style>",
            "<!-- x ---><style>a{height:1vh}</style>",
        ] {
            assert_eq!(viewport(html).as_deref(), Some("1vh"), "{html}");
        }
        assert_eq!(viewport("<!-- <style>a{height:1vh}</style> -->"), None);
        assert_eq!(
            viewport("<!-- never closed <style>a{height:1vh}</style>"),
            None
        );
    }

    #[test]
    fn unclosed_constructs_consume_to_eof() {
        assert_eq!(scan_html_sources("<script>var x").len(), 1);
        assert_eq!(scan_html_sources("<style>a{").len(), 1);
        assert_eq!(scan_html_sources("<a href=\"never").len(), 1);
        assert!(scan_html_sources("<").is_empty());
        assert!(scan_html_sources("< 3 <3 <!x").is_empty());
    }

    #[test]
    fn scanning_is_linear_on_hostile_input() {
        let inputs = [
            "<a ".repeat(REPEAT),
            "<a b=\"".repeat(REPEAT),
            "<!--".repeat(REPEAT),
            "<script ".repeat(REPEAT),
            "<style>".repeat(REPEAT),
            format!("<script>{}", "</script ".repeat(REPEAT)),
            format!("<style>{}", "</style x".repeat(REPEAT)),
            "<a b='".repeat(REPEAT),
            format!("<a style=\"{}", "1vh ".repeat(REPEAT)),
            "=\"".repeat(REPEAT),
            format!("<style>{}", "\"a".repeat(REPEAT)),
            format!("<style>{}", "/*".repeat(REPEAT)),
            format!("<style>{}", "url(".repeat(REPEAT)),
            format!("<script>{}", "<!--".repeat(REPEAT)),
        ];
        for input in &inputs {
            let started = Instant::now();
            let _ = find_viewport_height_unit(input);
            assert!(started.elapsed() < LINEAR_BUDGET, "slow on {:.12}", input);
        }
    }

    // ---- viewport height ----

    #[test]
    fn finds_viewport_height_in_stylesheets_and_attributes() {
        assert_eq!(
            viewport("<style>.a{height:100vh}</style>").as_deref(),
            Some("100vh")
        );
        assert_eq!(
            viewport("<div style=\"min-height: 50dvh\">").as_deref(),
            Some("50dvh")
        );
        assert_eq!(
            viewport("<div style='height:-1.5svb'>").as_deref(),
            Some("-1.5svb")
        );
        assert_eq!(
            viewport("<div style=height:2lvmax>").as_deref(),
            Some("2lvmax")
        );
        assert_eq!(
            viewport("<style>a{height:1e2VH}</style>").as_deref(),
            Some("1e2VH")
        );
        assert_eq!(
            viewport("<style>a{height:.5vb}</style>").as_deref(),
            Some(".5vb")
        );
    }

    #[test]
    fn allows_vmin_vw_and_identifiers() {
        for html in [
            "<style>a{height:100vmin;width:100vw}</style>",
            "<style>.h-100vmax{color:red}</style>",
            "<style>.h\\+100vh{color:red}</style>",
            "<style>a{height:10vhx}</style>",
            "<style>a{height:10vh-x}</style>",
            "<style>a{background:url(data:image/png;base64,AAA1vh)}</style>",
            "<div style=\"background:url(AAA1vh)\">",
            "<style>a{x:vh;y:.vh;z:e5vh}</style>",
        ] {
            assert_eq!(viewport(html), None, "{html}");
        }
        // A digit run is one number, so a stray prefix does not hide the unit.
        assert_eq!(
            viewport("<style>a{x:5100vh}</style>").as_deref(),
            Some("5100vh")
        );
    }

    #[test]
    fn css_strings_comments_and_urls_are_skipped() {
        assert_eq!(viewport("<style>a:after{content:\"100vh\"}</style>"), None);
        assert_eq!(viewport("<style>a:after{content:'100vh'}</style>"), None);
        assert_eq!(viewport("<style>/* 100vh */a{}</style>"), None);
        assert_eq!(
            viewport("<style>a{background:url(100vh.png)}</style>"),
            None
        );
        assert_eq!(viewport("<style>a{content:\"\\\"100vh\"}</style>"), None);
        // An unclosed string ends at the newline, so the next line counts again.
        assert_eq!(
            viewport("<style>a{content:\"x\nheight:100vh}</style>").as_deref(),
            Some("100vh")
        );
        assert_eq!(
            viewport("<style>a{background:url( \"x\" );height:3vh}</style>").as_deref(),
            Some("3vh")
        );
    }

    #[test]
    fn style_attribute_not_confused_by_other_values() {
        assert_eq!(viewport("<a title=\"style=100vh\">"), None);
        assert_eq!(
            viewport("<a title=\"x\" style=\"height:9vh\">").as_deref(),
            Some("9vh")
        );
        assert_eq!(
            viewport("<a data-x=it's style=\"height:9vh\">").as_deref(),
            Some("9vh")
        );
        assert_eq!(viewport("<a STYLE = 'height:7vb'>").as_deref(), Some("7vb"));
    }

    #[test]
    fn scripts_are_checked_for_written_styles() {
        assert_eq!(
            viewport("<script>d.innerHTML='<style>a{height:100vh}</style>'</script>").as_deref(),
            Some("100vh")
        );
        assert_eq!(
            viewport("<script>d.innerHTML='<div style=\"height:5vh\">'</script>").as_deref(),
            Some("5vh")
        );
        assert_eq!(
            viewport("<script style=\"height:4vh\">x</script>").as_deref(),
            Some("4vh")
        );
        assert_eq!(
            viewport("<script><!-- <style>a{height:1vh}</style> -->x</script>"),
            None
        );
        assert_eq!(viewport("<script>var h = 'tall';</script>"), None);
    }

    #[test]
    fn stylesheet_after_unrelated_tags_is_found() {
        assert_eq!(
            viewport("<html><head><title>t</title><style>h{height:8vh}</style></head>").as_deref(),
            Some("8vh")
        );
    }

    // ---- MIME sniffing ----

    #[test]
    fn detects_images_by_magic_bytes() {
        assert_eq!(file_header_mime_type(PNG_SIGNATURE), Some(MIME_PNG));
        assert_eq!(
            file_header_mime_type(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some(MIME_JPEG)
        );
        assert_eq!(file_header_mime_type(b"GIF87a...."), Some(MIME_GIF));
        assert_eq!(file_header_mime_type(b"GIF89a...."), Some(MIME_GIF));
        assert_eq!(
            file_header_mime_type(b"RIFF\x01\x02\x03\x04WEBPVP8 "),
            Some(MIME_WEBP)
        );
        assert_eq!(file_header_mime_type(b"RIFF\x01\x02\x03\x04WAVEfmt "), None);
        assert_eq!(file_header_mime_type(b"\x89PNG\r\n"), None);
    }

    #[test]
    fn detects_documents_and_archives() {
        assert_eq!(file_header_mime_type(b"PK\x03\x04rest"), Some(MIME_ZIP));
        assert_eq!(file_header_mime_type(b"PK\x05\x06"), Some(MIME_ZIP));
        assert_eq!(file_header_mime_type(b"PK\x01\x02"), None);
        assert_eq!(file_header_mime_type(b"%PDF-1.7\n"), Some(MIME_PDF));
        assert_eq!(
            file_header_mime_type(b"SQLite format 3\0\x10\0"),
            Some(MIME_SQLITE)
        );
        assert_eq!(file_header_mime_type(b"SQLite format 3"), None);
        assert_eq!(file_header_mime_type(b""), None);
        assert_eq!(file_header_mime_type(b"API_KEY=1"), None);
    }

    #[test]
    fn detects_svg_roots() {
        for svg in [
            "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
            "<?xml version=\"1.0\"?>\n<!-- c -->\n<svg>",
            "<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"x.dtd\"><svg\n>",
            "<!DOCTYPE svg [ <!-- > --> <!ENTITY a \">\"> ]><svg/>",
            "  \n<svg/>",
        ] {
            assert_eq!(
                file_header_mime_type(svg.as_bytes()),
                Some(MIME_SVG),
                "{svg}"
            );
            assert!(is_image_bytes(svg.as_bytes()), "{svg}");
        }
        for not_svg in [
            "<SVG>",
            "<svgx>",
            "<html><svg>",
            "<svg",
            "<!doctype svg",
            "<?xml",
        ] {
            assert_eq!(file_header_mime_type(not_svg.as_bytes()), None, "{not_svg}");
        }
    }

    #[test]
    fn detects_shebang_interpreters() {
        let cases: [(&str, Option<&str>); 18] = [
            ("#!/usr/bin/python3\nx", Some(MIME_PYTHON)),
            ("#! /usr/bin/python3.11 -u\n", Some(MIME_PYTHON)),
            ("#!/usr/bin/env python\n", Some(MIME_PYTHON)),
            ("#!/usr/bin/env -S python3 -u\n", Some(MIME_PYTHON)),
            ("#!/usr/bin/env -S\"python3 -u\"\n", Some(MIME_PYTHON)),
            ("#!/usr/bin/env FOO=bar node\n", Some(MIME_JAVASCRIPT)),
            ("#!/usr/bin/env -u HOME ruby\n", Some(MIME_RUBY)),
            ("#!/usr/bin/env -i -C /tmp bash\n", Some(MIME_SHELL)),
            ("#!/usr/bin/env --split-string=zsh -f\n", Some(MIME_SHELL)),
            ("#!/usr/bin/nodejs\n", Some(MIME_JAVASCRIPT)),
            ("#!/bin/sh\n", Some(MIME_SHELL)),
            ("#!/usr/bin/fish", Some(MIME_SHELL)),
            ("#!/usr/bin/perl\n", None),
            ("#!/usr/bin/env\n", None),
            ("#!\n", None),
            ("#!/usr/bin/env 'unclosed\n", None),
            ("# !/bin/sh\n", None),
            ("#!/usr/bin/pythonista\n", None),
        ];
        for (input, expected) in cases {
            assert_eq!(
                file_header_mime_type(input.as_bytes()),
                expected,
                "{input:?}"
            );
        }
    }

    #[test]
    fn image_byte_checks_cover_inlineable_formats() {
        assert!(is_image_bytes(b"\x89PNG\r\n\x1a\n"));
        assert!(is_image_bytes(&[0xFF, 0xD8, 0xFF]));
        assert!(is_image_bytes(b"GIF89a"));
        assert!(is_image_bytes(&[0, 0, 1, 0, 1, 0]));
        assert!(is_image_bytes(b"BM\0\0\0\0\0\0\0\0"));
        assert!(!is_image_bytes(b"BM\0\0\0\0\x01\0\0\0"));
        assert!(is_image_bytes(b"RIFF\0\0\0\0WEBP"));
        assert!(is_image_bytes(b"\0\0\0\x1cftypavif"));
        assert!(is_image_bytes(b"\0\0\0\x1cftypmif1"));
        assert!(!is_image_bytes(b"\0\0\0\x1cftypisom"));
        assert!(!is_image_bytes(b"API_KEY=1"));
        assert!(!is_image_bytes(b"-----BEGIN RSA PRIVATE KEY-----"));
        assert!(!is_image_bytes(b""));
    }

    #[test]
    fn mime_sniffing_is_linear_on_hostile_input() {
        let inputs = [
            format!("<!DOCTYPE svg [{}", "<!--".repeat(REPEAT)),
            format!("<!DOCTYPE {}", "\"".repeat(REPEAT)),
            format!("#!/usr/bin/env {}", "-S".repeat(REPEAT)),
            format!("#!/usr/bin/env {}", "'a ".repeat(REPEAT)),
            format!("#!/bin/{}", "python1".repeat(REPEAT)),
        ];
        for input in &inputs {
            let started = Instant::now();
            let _ = file_header_mime_type(input.as_bytes());
            assert!(started.elapsed() < LINEAR_BUDGET, "slow on {:.12}", input);
        }
    }
}
