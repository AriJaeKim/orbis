// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
// See NOTICE for the upstream license terms.

//! Helpers for displaying selected diff rows and interpreting Git file metadata.
#![forbid(unsafe_code)]

use regex::RegexSet;
use std::borrow::Cow;
use std::fmt::Write;
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffChange {
    Context,
    Add,
    Delete,
}

impl DiffChange {
    pub fn marker(self) -> char {
        match self {
            Self::Context => ' ',
            Self::Add => '+',
            Self::Delete => '-',
        }
    }

    fn consumed(self) -> (usize, usize) {
        (
            usize::from(self != Self::Add),
            usize::from(self != Self::Delete),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffExcerptLine<'a> {
    pub change: DiffChange,
    /// One-based cursors before this row, including the side the row does not consume.
    pub old_position: usize,
    pub new_position: usize,
    /// A single row without the diff marker or a line feed.
    pub content: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffExcerpt {
    pub text: String,
    /// Number of selected rows included. Hunk headers also consume the output line budget.
    pub rows: usize,
    pub truncated: bool,
}

const EMPTY_HUNK_HEADER: &str = "@@ -, +, @@";
const LINE_FEED_BYTES: usize = '\n'.len_utf8();
const CHANGE_MARKER_BYTES: usize = '+'.len_utf8();
const HUNK_HEADER_LINES: usize = 1;

fn decimal_len(n: usize) -> usize {
    n.checked_ilog10().unwrap_or(0) as usize + 1
}

fn hunk_start(position: usize, count: usize) -> usize {
    position.saturating_sub(usize::from(count == 0))
}

/// Format a prefix of the selected rows as unified diff hunks. Gaps begin new hunks.
/// Both budgets include headers and separators. Rows are emitted whole, and the last header
/// describes exactly the rows that fit. A row containing a line feed ends the excerpt.
pub fn format_diff_excerpt(
    lines: &[DiffExcerptLine<'_>],
    max_lines: usize,
    max_bytes: usize,
) -> DiffExcerpt {
    let mut text = String::new();
    let mut rows = 0;
    let mut headers = 0;
    while let Some(first) = lines.get(rows) {
        let separator = usize::from(headers != 0) * LINE_FEED_BYTES;
        let mut end = rows;
        let mut old_count = 0;
        let mut new_count = 0;
        let mut body_bytes = 0usize;
        let mut limited = false;
        for line in &lines[rows..] {
            if first.old_position.checked_add(old_count) != Some(line.old_position)
                || first.new_position.checked_add(new_count) != Some(line.new_position)
            {
                break;
            }
            let (old, new) = line.change.consumed();
            let next_old = old_count + old;
            let next_new = new_count + new;
            let next_body = body_bytes
                .saturating_add(LINE_FEED_BYTES + CHANGE_MARKER_BYTES)
                .saturating_add(line.content.len());
            let header_bytes = EMPTY_HUNK_HEADER.len()
                + decimal_len(hunk_start(first.old_position, next_old))
                + decimal_len(next_old)
                + decimal_len(hunk_start(first.new_position, next_new))
                + decimal_len(next_new);
            let next_lines = end.saturating_add(headers + HUNK_HEADER_LINES + 1);
            if next_lines > max_lines
                || text
                    .len()
                    .saturating_add(separator + header_bytes)
                    .saturating_add(next_body)
                    > max_bytes
                || line.content.contains('\n')
            {
                limited = true;
                break;
            }
            old_count = next_old;
            new_count = next_new;
            body_bytes = next_body;
            end += 1;
        }
        if end == rows {
            break;
        }
        if headers != 0 {
            text.push('\n');
        }
        let old_start = hunk_start(first.old_position, old_count);
        let new_start = hunk_start(first.new_position, new_count);
        write!(
            text,
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@"
        )
        .expect("writing to a String is infallible");
        for line in &lines[rows..end] {
            text.push('\n');
            text.push(line.change.marker());
            text.push_str(line.content);
        }
        rows = end;
        headers += 1;
        if limited {
            break;
        }
    }
    DiffExcerpt {
        text,
        rows,
        truncated: rows < lines.len(),
    }
}

const CONTROL_ESCAPES: &[(u8, u8)] = &[
    (b'"', b'"'),
    (b'\\', b'\\'),
    (b'\x07', b'a'),
    (b'\x08', b'b'),
    (b'\t', b't'),
    (b'\n', b'n'),
    (b'\x0b', b'v'),
    (b'\x0c', b'f'),
    (b'\r', b'r'),
];
const OCTAL_DIGITS: usize = 3;
const OCTAL_RADIX: u8 = 8;
const FIRST_PRINTABLE: u8 = b' ';
const DELETE_BYTE: u8 = b'\x7f';
const NULL_PATH: &str = "/dev/null";

/// Quote a path token (including any a/ or b/ prefix), leaving printable UTF-8 and spaces intact.
pub fn quote_git_patch_path(path: &str) -> Cow<'_, str> {
    if !path
        .bytes()
        .any(|byte| byte < FIRST_PRINTABLE || matches!(byte, DELETE_BYTE | b'"' | b'\\'))
    {
        return Cow::Borrowed(path);
    }

    let mut quoted = String::from("\"");
    for character in path.chars() {
        if let Some(&(_, escape)) = CONTROL_ESCAPES
            .iter()
            .find(|&&(byte, _)| char::from(byte) == character)
        {
            quoted.push('\\');
            quoted.push(char::from(escape));
        } else if character.is_ascii_control() {
            write!(quoted, "\\{:0OCTAL_DIGITS$o}", u32::from(character))
                .expect("writing to a String is infallible");
        } else {
            quoted.push(character);
        }
    }
    quoted.push('"');
    Cow::Owned(quoted)
}

/// Decode C escapes with or without outer quotes. Non-UTF-8 bytes use replacement characters,
/// as in the upstream display helper. These display paths are unsuitable as filesystem identities.
pub fn unquote_git_patch_path(token: &str) -> Cow<'_, str> {
    let body = token
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(token);
    if !body.contains('\\') {
        return Cow::Borrowed(body);
    }

    let mut bytes = Vec::with_capacity(body.len());
    let mut input = body.bytes();
    while let Some(byte) = input.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        let Some(escape) = input.next() else {
            bytes.push(b'\\');
            break;
        };
        if let Some(&(decoded, _)) = CONTROL_ESCAPES.iter().find(|&&(_, code)| code == escape) {
            bytes.push(decoded);
        } else if let Some(decoded) = decode_octal(escape, input.clone()) {
            bytes.push(decoded);
            for _ in 1..OCTAL_DIGITS {
                input.next();
            }
        } else {
            bytes.push(escape);
        }
    }
    Cow::Owned(String::from_utf8_lossy(&bytes).into_owned())
}

fn decode_octal(first: u8, rest: impl Iterator<Item = u8>) -> Option<u8> {
    let mut digits = std::iter::once(first).chain(rest);
    let mut value = 0u8;
    for _ in 0..OCTAL_DIGITS {
        let digit = digits.next()?.checked_sub(b'0')?;
        if digit >= OCTAL_RADIX {
            return None;
        }
        value = value.checked_mul(OCTAL_RADIX)?.checked_add(digit)?;
    }
    Some(value)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchPathKind {
    Old,
    New,
    RenameFrom,
    RenameTo,
    CopyFrom,
    CopyTo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchPath<'a> {
    pub kind: PatchPathKind,
    /// Git uses an absent side for file creations and deletions.
    pub path: Option<Cow<'a, str>>,
}

/// Parse one path-bearing header from a Git patch, before the hunk body.
/// Old/new headers use Git's default a/ and b/ prefixes. Rename and copy headers are repo-relative.
pub fn parse_git_patch_path(line: &str) -> Option<PatchPath<'_>> {
    use PatchPathKind::{CopyFrom, CopyTo, New, Old, RenameFrom, RenameTo};
    const HEADERS: &[(&str, PatchPathKind, &str)] = &[
        ("--- ", Old, "a/"),
        ("+++ ", New, "b/"),
        ("rename from ", RenameFrom, ""),
        ("rename to ", RenameTo, ""),
        ("copy from ", CopyFrom, ""),
        ("copy to ", CopyTo, ""),
    ];
    let line = line.strip_suffix('\r').unwrap_or(line);
    let (token, kind, prefix) = HEADERS.iter().find_map(|&(header, kind, prefix)| {
        line.strip_prefix(header).map(|token| (token, kind, prefix))
    })?;

    // Git separates optional timestamps and terminates paths with spaces using a literal tab.
    let token = if matches!(kind, Old | New) {
        token.split_once('\t').map_or(token, |(path, _)| path)
    } else {
        token
    };
    // Only an unprefixed side marker can denote an absent path.
    if matches!(kind, Old | New) && token == NULL_PATH {
        return Some(PatchPath { kind, path: None });
    }

    Some(PatchPath {
        kind,
        path: Some(decode_patch_path(token, prefix)?),
    })
}

fn quoted_token_end(token: &str) -> Option<usize> {
    let mut bytes = token.strip_prefix('"')?.bytes().enumerate();
    while let Some((index, byte)) = bytes.next() {
        if byte == b'\\' {
            bytes.next()?;
        } else if byte == b'"' {
            return Some(index + "\"\"".len());
        }
    }
    None
}

fn decode_patch_path<'a>(token: &'a str, prefix: &str) -> Option<Cow<'a, str>> {
    let path = if token.starts_with('"') {
        if quoted_token_end(token)? != token.len() {
            return None;
        }
        unquote_git_patch_path(token)
    } else {
        Cow::Borrowed(token)
    };
    let path = match path {
        Cow::Borrowed(value) => Cow::Borrowed(value.strip_prefix(prefix)?),
        Cow::Owned(mut value) => {
            value.strip_prefix(prefix)?;
            value.drain(..prefix.len());
            Cow::Owned(value)
        }
    };
    (!path.is_empty() && !path.contains('\0')).then_some(path)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitDiffPaths<'a> {
    pub old: Cow<'a, str>,
    pub new: Cow<'a, str>,
}

/// Read the default a/ and b/ paths on a "diff --git" line (including binary and mode-only changes).
/// For unquoted paths, prefer an equal pair. If distinct paths have multiple possible
/// separators, use the rename/copy or old/new headers instead.
pub fn parse_git_diff_paths(line: &str) -> Option<GitDiffPaths<'_>> {
    const OLD_PREFIX: &str = "a/";
    const NEW_PREFIX: &str = "b/";
    let line = line.strip_suffix('\r').unwrap_or(line);
    let paths = line.strip_prefix("diff --git ")?;
    let (old, new) = if paths.starts_with('"') {
        let (old, right) = paths.split_at(quoted_token_end(paths)?);
        (old, right.strip_prefix(' ')?)
    } else if let Some(separator) = paths.find(" \"b/") {
        let (old, right) = paths.split_at(separator);
        (old, right.strip_prefix(' ')?)
    } else {
        let same_path_separator = paths.len() / 2;
        let equal = paths
            .split_at_checked(same_path_separator)
            .and_then(|(old, right)| {
                let new = right.strip_prefix(' ')?;
                (old.strip_prefix(OLD_PREFIX)? == new.strip_prefix(NEW_PREFIX)?)
                    .then_some((old, new))
            });
        if let Some(pair) = equal {
            pair
        } else {
            let mut separators = paths.match_indices(" b/");
            let (separator, _) = separators.next()?;
            if separators.next().is_some() {
                return None;
            }
            let (old, right) = paths.split_at(separator);
            (old, right.strip_prefix(' ')?)
        }
    };
    Some(GitDiffPaths {
        old: decode_patch_path(old, OLD_PREFIX)?,
        new: decode_patch_path(new, NEW_PREFIX)?,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangedFileKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    Untracked,
    Binary,
}

/// Classify one Git name-status or porcelain XY record. Pass binary evidence from the patch
/// or numstat separately. Additions, removals, moves and copies retain their structural status.
pub fn classify_changed_file(status: &str, binary: bool) -> Option<ChangedFileKind> {
    use ChangedFileKind::{Added, Binary, Copied, Deleted, Modified, Renamed, Untracked};
    if status == "??" {
        return Some(Untracked);
    }
    if matches!(status, "AA" | "DD") {
        return None;
    }
    let bytes = status.as_bytes();
    let status = match bytes {
        [first, second]
            if matches!(first, b' ' | b'M' | b'T' | b'A' | b'D' | b'R' | b'C')
                && matches!(second, b' ' | b'M' | b'T' | b'A' | b'D' | b'R' | b'C') =>
        {
            if *second == b'D' || *first == b' ' {
                *second
            } else {
                *first
            }
        }
        [letter] => *letter,
        [letter @ (b'R' | b'C' | b'M'), rest @ ..] if rest.iter().all(u8::is_ascii_digit) => {
            let score = status.get(1..)?.parse::<u8>().ok()?;
            const MAX_SIMILARITY_PERCENT: u8 = 100;
            if score > MAX_SIMILARITY_PERCENT {
                return None;
            }
            *letter
        }
        _ => return None,
    };
    match status {
        b'A' => Some(Added),
        b'D' => Some(Deleted),
        b'R' => Some(Renamed),
        b'C' => Some(Copied),
        b'M' | b'T' if binary => Some(Binary),
        b'M' | b'T' => Some(Modified),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangedFileCategory {
    Code,
    Tests,
    Mocks,
    Generated,
    Docs,
}

// The pattern order encodes the upstream category precedence.
static FILE_CATEGORIES: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        r"(?i)(?:^|/)(?:__generated__|_generated|generated)/",
        r"(?i)(?:^|/)(?:bun\.lockb?|cargo\.lock|composer\.lock|deno\.lock|flake\.lock|gemfile\.lock|go\.sum|gradle\.lockfile|mix\.lock|npm-shrinkwrap\.json|package-lock\.json|packages\.lock\.json|pipfile\.lock|pnpm-lock\.yaml|podfile\.lock|poetry\.lock|pubspec\.lock|uv\.lock|yarn\.lock)$",
        r"(?i)[^/]*(?:\.generated\.|\.gen\.)[^/]*$|(?i)\.(?:g\.dart|pb\.go|pb\.(?:cc|h)|min\.(?:js|css)|(?:[cm]?js|jsx|d\.[cm]?ts|css)\.map)$|(?i)_pb2(?:_grpc)?\.py$",
        r"(?i)(?:^|/)(?:__fixtures__|__mocks__|__snapshots__|fakes|fixture|fixtures|mock|mocks|stubs|testdata)/",
        r"(?:^|/)(?:[Mm]ocks?|[Ff]ixtures?|[Ss]tubs?|[Ff]akes?)(?:[-_.A-Z][^/]*|)$|(?i:\.snap$|\.(?:mocks?|fixtures?|stubs?|fakes?)\.[^./]+$)",
        r"(?i)(?:^|/)(?:__tests__|__test__|cypress|e2e|evals|spec|specs|test|tests)/",
        r"(?i)(?:\.(?:test|spec|e2e|eval|stories)|_(?:tests?|spec))\.[^./]+$|(?i)\.(?:(?:test|spec)-d|cy)\.[cm]?[jt]sx?$|(?i)(?:^|/)(?:test_[^/\n\r\u{2028}\u{2029}]+\.py|conftest\.py|(?:vitest|jest)\.setup\.[^./]+)$",
        r"(?:Tests?|Spec)\.(?:java|kt|kts|scala|groovy|cs|php|swift|m)$",
        r"(?i)(?:^|/)(?:requirements[^/\n\r\u{2028}\u{2029}]*|constraints[^/\n\r\u{2028}\u{2029}]*|CMakeLists|robots|llms)\.txt$",
        r"(?i)\.(?:md|mdx|markdown|rst|adoc|txt)$",
    ])
    .expect("valid changed-file category patterns")
});

const CATEGORY_BY_PATTERN: &[ChangedFileCategory] = &[
    ChangedFileCategory::Generated,
    ChangedFileCategory::Generated,
    ChangedFileCategory::Generated,
    ChangedFileCategory::Mocks,
    ChangedFileCategory::Mocks,
    ChangedFileCategory::Tests,
    ChangedFileCategory::Tests,
    ChangedFileCategory::Tests,
    ChangedFileCategory::Code,
    ChangedFileCategory::Docs,
];

/// Classify the purpose of a changed path using t3code's naming conventions.
pub fn categorize_changed_file(path: &str) -> ChangedFileCategory {
    FILE_CATEGORIES
        .matches(path)
        .iter()
        .next()
        .map_or(ChangedFileCategory::Code, |index| {
            CATEGORY_BY_PATTERN[index]
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
    Pdf,
    Zip,
    Gzip,
    Sqlite,
    Wasm,
    Elf,
    Wav,
}

type BinaryFormatRule = (
    BinaryFormat,
    &'static [&'static [u8]],
    &'static [&'static str],
);
const BINARY_FORMATS: &[BinaryFormatRule] = &[
    (BinaryFormat::Png, &[b"\x89PNG\r\n\x1a\n"], &["png"]),
    (BinaryFormat::Jpeg, &[b"\xff\xd8\xff"], &["jpg", "jpeg"]),
    (BinaryFormat::Gif, &[b"GIF87a", b"GIF89a"], &["gif"]),
    (BinaryFormat::Webp, &[], &["webp"]),
    (BinaryFormat::Pdf, &[b"%PDF-"], &["pdf"]),
    (
        BinaryFormat::Zip,
        &[b"PK\x03\x04", b"PK\x05\x06"],
        &["zip", "jar", "docx", "xlsx", "pptx"],
    ),
    (BinaryFormat::Gzip, &[b"\x1f\x8b"], &["gz", "tgz"]),
    (
        BinaryFormat::Sqlite,
        &[b"SQLite format 3\0"],
        &["sqlite", "sqlite3"],
    ),
    (BinaryFormat::Wasm, &[b"\0asm"], &["wasm"]),
    (BinaryFormat::Elf, &[b"\x7fELF"], &[]),
    (BinaryFormat::Wav, &[], &["wav"]),
];
const RIFF_FORM_OFFSET: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryFormatSource {
    Header,
    Extension,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BinaryFormatSummary {
    pub format: BinaryFormat,
    pub source: BinaryFormatSource,
}

/// Identify a known format for display. A recognized signature takes precedence over
/// the extension. Extension results are hints, and signatures do not validate a file.
pub fn summarize_binary_format(path: &str, header: &[u8]) -> Option<BinaryFormatSummary> {
    let riff_format = match header {
        [b'R', b'I', b'F', b'F', ..] => match header.get(RIFF_FORM_OFFSET..) {
            Some(form) if form.starts_with(b"WEBP") => Some(BinaryFormat::Webp),
            Some(form) if form.starts_with(b"WAVE") => Some(BinaryFormat::Wav),
            _ => None,
        },
        _ => None,
    };
    let signature = riff_format.or_else(|| {
        BINARY_FORMATS.iter().find_map(|&(format, signatures, _)| {
            signatures
                .iter()
                .any(|magic| header.starts_with(magic))
                .then_some(format)
        })
    });
    if let Some(format) = signature {
        return Some(BinaryFormatSummary {
            format,
            source: BinaryFormatSource::Header,
        });
    }

    let name = path.rsplit('/').next()?;
    let (stem, extension) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    BINARY_FORMATS.iter().find_map(|&(format, _, extensions)| {
        extensions
            .iter()
            .any(|ext| extension.eq_ignore_ascii_case(ext))
            .then_some(BinaryFormatSummary {
                format,
                source: BinaryFormatSource::Extension,
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(change: DiffChange, old: usize, new: usize, content: &str) -> DiffExcerptLine<'_> {
        DiffExcerptLine {
            change,
            old_position: old,
            new_position: new,
            content,
        }
    }

    #[test]
    fn excerpt_reconstructs_hunk_ranges_across_gaps() {
        use DiffChange::{Add, Context, Delete};
        let lines = [
            row(Context, 5, 7, "keep"),
            row(Delete, 6, 8, "before"),
            row(Add, 7, 8, "after"),
            row(Add, 7, 9, "new"),
            row(Context, 20, 28, "later"),
            row(Delete, 21, 29, "last"),
        ];
        assert_eq!(
            format_diff_excerpt(&lines, 8, usize::MAX),
            DiffExcerpt {
                text: "@@ -5,2 +7,3 @@\n keep\n-before\n+after\n+new\n@@ -20,2 +28,1 @@\n later\n-last".into(),
                rows: lines.len(),
                truncated: false,
            }
        );
        let excerpt = format_diff_excerpt(&lines, 5, usize::MAX);
        assert_eq!(
            excerpt.text,
            "@@ -5,2 +7,3 @@\n keep\n-before\n+after\n+new"
        );
        assert_eq!(excerpt.rows, 4);
        assert!(excerpt.truncated);
    }

    #[test]
    fn excerpt_counts_empty_sides_from_the_previous_line() {
        use DiffChange::{Add, Delete};
        let lines = [row(Add, 1, 1, "first"), row(Delete, 9, 12, "gone")];
        assert_eq!(
            format_diff_excerpt(&lines, usize::MAX, usize::MAX).text,
            "@@ -0,0 +1,1 @@\n+first\n@@ -9,1 +11,0 @@\n-gone"
        );
    }

    #[test]
    fn excerpt_includes_only_whole_rows_with_exact_byte_and_line_budgets() {
        use DiffChange::{Add, Delete};
        let lines = [row(Delete, 9, 10, "café"), row(Add, 10, 10, "🚀")];
        let first = "@@ -9,1 +9,0 @@\n-café";
        let both = "@@ -9,1 +10,1 @@\n-café\n+🚀";
        for budget in 0..=both.len() + 1 {
            let excerpt = format_diff_excerpt(&lines, 3, budget);
            let expected = if budget >= both.len() {
                both
            } else if budget >= first.len() {
                first
            } else {
                ""
            };
            assert_eq!(excerpt.text, expected, "byte budget {budget}");
            assert_eq!(excerpt.truncated, expected != both);
        }
        assert_eq!(format_diff_excerpt(&lines, 2, both.len()).text, first);
        assert!(format_diff_excerpt(&lines, 1, both.len()).text.is_empty());
        assert!(format_diff_excerpt(&lines, 0, both.len()).truncated);
    }

    #[test]
    fn excerpt_counts_separators_and_multi_digit_hunk_lengths() {
        let lines: Vec<_> = (1..=10)
            .map(|n| row(DiffChange::Context, n, n, ""))
            .chain([row(DiffChange::Add, 100, 123, "")])
            .collect();
        let full = format_diff_excerpt(&lines, usize::MAX, usize::MAX);
        assert!(full.text.starts_with("@@ -1,10 +1,10 @@\n"));
        assert!(full.text.ends_with("\n@@ -99,0 +123,1 @@\n+"));
        assert_eq!(full.rows, 11);
        let omitted = format_diff_excerpt(&lines, usize::MAX, full.text.len() - 1);
        assert_eq!(omitted.rows, 10);
        assert!(omitted.truncated);
    }

    #[test]
    fn excerpt_handles_empty_input_invalid_rows_and_cursor_overflow() {
        let empty = format_diff_excerpt(&[], 0, 0);
        assert_eq!(empty.rows, 0);
        assert!(!empty.truncated);
        let lines = [
            row(DiffChange::Context, usize::MAX, usize::MAX, "last"),
            row(DiffChange::Context, 1, 1, "bad\nrow"),
            row(DiffChange::Context, 2, 2, "next"),
        ];
        let excerpt = format_diff_excerpt(&lines, usize::MAX, usize::MAX);
        assert_eq!(excerpt.rows, 1);
        assert!(excerpt.truncated);
    }

    #[test]
    fn git_path_quoting_round_trips_spaces_unicode_and_escapes() {
        for plain in ["src/app.ts", "with space.txt", "café/résumé.ts", "🚀.ts"] {
            assert!(matches!(quote_git_patch_path(plain), Cow::Borrowed(_)));
            assert_eq!(quote_git_patch_path(plain), plain);
        }
        for path in [
            "with space.txt",
            "café/résumé.ts",
            "quo\"te.txt",
            "a/new\nline\twith\\backslash",
            "\u{07}\u{08}\u{0b}\u{0c}\r\u{1f}\u{7f}",
        ] {
            let quoted = quote_git_patch_path(path);
            assert_eq!(unquote_git_patch_path(&quoted), path);
            assert_eq!(unquote_git_patch_path(quoted.trim_matches('"')), path);
        }
        assert_eq!(quote_git_patch_path("a/\u{1f}\u{7f}"), r#""a/\037\177""#);
    }

    #[test]
    fn git_path_unescaping_rejoins_octal_utf8_and_preserves_bom() {
        for (token, decoded) in [
            (r#""caf\303\251/r\303\251sum\303\251.ts""#, "café/résumé.ts"),
            (r#""\360\237\232\200.ts""#, "🚀.ts"),
            (r"tab\tfile.txt", "tab\tfile.txt"),
            (r"caf\303\251.ts", "café.ts"),
            (r"\357\273\277literal", "\u{feff}literal"),
            (r"\377name", "�name"),
            (r"trailing\", "trailing\\"),
            (r"incomplete\12", "incomplete12"),
            (r"out-of-range\400", "out-of-range400"),
        ] {
            assert_eq!(unquote_git_patch_path(token), decoded);
        }
    }

    #[test]
    fn patch_headers_preserve_spaces_and_distinguish_absent_sides() {
        use PatchPathKind::{CopyFrom, CopyTo, New, Old, RenameFrom, RenameTo};
        for (header, kind, path) in [
            ("--- /dev/null", Old, None),
            ("+++ /dev/null", New, None),
            ("+++ b/name with spaces \t", New, Some("name with spaces ")),
            ("--- a/dev/null\t2026-12-11\r", Old, Some("dev/null")),
            (r#"+++ "b/tab\tcaf\303\251""#, New, Some("tab\tcafé")),
            (r"--- a/literal\name", Old, Some(r"literal\name")),
            (
                r#"rename from "a/old\040name""#,
                RenameFrom,
                Some("a/old name"),
            ),
            ("rename to b/new name", RenameTo, Some("b/new name")),
            ("copy from orig", CopyFrom, Some("orig")),
            (r#"copy to "quo\"te.txt""#, CopyTo, Some("quo\"te.txt")),
        ] {
            let parsed = parse_git_patch_path(header).expect("path header");
            assert_eq!(
                (parsed.kind, parsed.path.as_deref()),
                (kind, path),
                "{header}"
            );
        }
    }

    #[test]
    fn patch_headers_reject_missing_paths_or_malformed_quotes() {
        for line in [
            "@@ -1 +1 @@",
            "rename from ",
            "--- b/wrong-side",
            "+++ b/",
            r#"+++ "b/unterminated"#,
            r#"+++ "b/escaped-end\""#,
            r#"+++ "b/extra"quote""#,
            r#"+++ "b/nul\000""#,
        ] {
            assert_eq!(parse_git_patch_path(line), None, "{line}");
        }
    }

    #[test]
    fn diff_headers_parse_modes_binary_paths_and_quoted_renames() {
        for (header, old, new) in [
            (
                "diff --git a/image.png b/image.png",
                "image.png",
                "image.png",
            ),
            ("diff --git a/dir b/n b/dir b/n", "dir b/n", "dir b/n"),
            ("diff --git a/🚀 b/🚀", "🚀", "🚀"),
            (
                r#"diff --git "a/caf\303\251" "b/new\tname""#,
                "café",
                "new\tname",
            ),
            (
                r#"diff --git a/old name "b/new\tname""#,
                "old name",
                "new\tname",
            ),
            (
                r#"diff --git "a/old\tname" b/new name"#,
                "old\tname",
                "new name",
            ),
            ("diff --git a/old name b/new name", "old name", "new name"),
        ] {
            let parsed = parse_git_diff_paths(header).expect("valid diff header");
            assert_eq!(
                (parsed.old.as_ref(), parsed.new.as_ref()),
                (old, new),
                "{header}"
            );
        }
        for header in [
            "diff --git a/old b/part b/new",
            "diff --git a/old a/new",
            "diff --git a/ b/",
            r#"diff --git "a/unterminated b/name"#,
        ] {
            assert_eq!(parse_git_diff_paths(header), None, "{header}");
        }
    }

    #[test]
    fn git_status_handles_name_status_porcelain_and_binary() {
        use ChangedFileKind::{Added, Binary, Copied, Deleted, Modified, Renamed, Untracked};
        for (status, binary, expected) in [
            ("A", false, Some(Added)),
            ("AM", true, Some(Added)),
            ("M", false, Some(Modified)),
            ("M100", false, Some(Modified)),
            (" M", false, Some(Modified)),
            ("T", false, Some(Modified)),
            ("MM", true, Some(Binary)),
            ("D", false, Some(Deleted)),
            ("MD", true, Some(Deleted)),
            ("R100", false, Some(Renamed)),
            ("RM", true, Some(Renamed)),
            ("C084", false, Some(Copied)),
            ("??", true, Some(Untracked)),
            ("!!", false, None),
            ("AA", false, None),
            ("DD", false, None),
            ("UU", false, None),
            ("R101", false, None),
            ("R-1", false, None),
            ("", true, None),
        ] {
            assert_eq!(classify_changed_file(status, binary), expected, "{status}");
        }
    }

    #[test]
    fn file_categories_keep_upstream_precedence_and_filename_rules() {
        use ChangedFileCategory::{Code, Docs, Generated, Mocks, Tests};
        for (path, expected) in [
            ("src/contest.py", Code),
            ("test/fixtures/pr.json", Mocks),
            ("src/MockTransport.ts", Mocks),
            ("pnpm-lock.yaml", Generated),
            ("convex/_generated/api.d.ts", Generated),
            ("src/agent.eval.ts", Tests),
            ("__mocks__/Button.stories.tsx", Mocks),
            ("README.md", Docs),
            ("src/FooTest.java", Tests),
            ("src/Latest.java", Code),
            ("src/Mockup.ts", Code),
            ("MockTransport/src/app.ts", Code),
            ("testdata/foo.pb.go", Generated),
            ("Mocks/Cargo.lock", Generated),
            ("src/output.min.js", Generated),
            ("src/file.d.mts.map", Generated),
            ("src/components.test-d.mts", Tests),
            ("src/thing.cy.jsx", Tests),
            ("src/test_feature.py", Tests),
            ("src/conftest.py", Tests),
            ("src/Fakes.extra.ts", Mocks),
            ("src/test_some.txt", Docs),
            ("src/requirements-dev.txt", Code),
            ("src/CMakeLists.txt", Code),
            (r"tests\feature.py", Code),
            ("test/README.md", Tests),
        ] {
            assert_eq!(categorize_changed_file(path), expected, "{path}");
        }
    }

    #[test]
    fn binary_headers_override_extensions_and_identify_containers() {
        use BinaryFormat::*;
        for (bytes, format) in [
            (b"\x89PNG\r\n\x1a\n".as_slice(), Png),
            (b"\xff\xd8\xff", Jpeg),
            (b"GIF87a", Gif),
            (b"GIF89a", Gif),
            (b"RIFF\0\0\0\0WEBP", Webp),
            (b"RIFF\0\0\0\0WAVE", Wav),
            (b"%PDF-", Pdf),
            (b"PK\x03\x04", Zip),
            (b"PK\x05\x06", Zip),
            (b"\x1f\x8b", Gzip),
            (b"SQLite format 3\0", Sqlite),
            (b"\0asm", Wasm),
            (b"\x7fELF", Elf),
        ] {
            assert_eq!(
                summarize_binary_format("mismatch.jpg", bytes),
                Some(BinaryFormatSummary {
                    format,
                    source: BinaryFormatSource::Header
                }),
                "{bytes:?}"
            );
        }
    }

    #[test]
    fn binary_extensions_are_only_hints_when_the_signature_is_unknown() {
        for (path, bytes, format) in [
            ("img.PNG", b"".as_slice(), BinaryFormat::Png),
            ("doc/report.DOCX", b"unrecognized", BinaryFormat::Zip),
            ("sound.WAV", b"RIFF", BinaryFormat::Wav),
        ] {
            assert_eq!(
                summarize_binary_format(path, bytes),
                Some(BinaryFormatSummary {
                    format,
                    source: BinaryFormatSource::Extension
                })
            );
        }
        for (path, bytes) in [
            ("README.txt", b"ordinary".as_slice()),
            ("path.png/README", b""),
            (".png", b""),
            ("unknown", b"\x89PNG"),
            ("unknown", b"RIFF\0\0\0\0AVI "),
            ("unknown", b"WEBP"),
        ] {
            assert_eq!(summarize_binary_format(path, bytes), None);
        }
    }
}
