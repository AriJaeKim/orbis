//! Lightweight validation for Agent Skills files.
//!
//! Inspired by `earendil-works/pi` (MIT), `packages/coding-agent/src/core/skills.ts`.
//! Copyright (c) 2026 Earendil Inc. See NOTICE.

#![forbid(unsafe_code)]

use std::{fmt, sync::LazyLock};

use regex::Regex;

pub const MAX_SKILL_FILE_BYTES: usize = 128 * 1024;
pub const MAX_SKILL_NAME_BYTES: usize = 64;
pub const MAX_SKILL_DESCRIPTION_CHARS: usize = 1024;
const FRONTMATTER_DELIMITER: &str = "---";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillValidationSeverity {
    Error,
    Warning,
}

impl fmt::Display for SkillValidationSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Error => "error",
            Self::Warning => "warning",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillValidationIssue {
    FileTooLarge,
    InvalidUtf8,
    ControlCharacter,
    MissingFrontmatter,
    InvalidFrontmatter,
    MissingName,
    InvalidName,
    DirectoryNameMismatch,
    MissingDescription,
    InvalidDescription,
    UnsafeReference(String),
    EmptyBody,
}

impl SkillValidationIssue {
    pub fn severity(&self) -> SkillValidationSeverity {
        match self {
            Self::EmptyBody => SkillValidationSeverity::Warning,
            _ => SkillValidationSeverity::Error,
        }
    }
}

impl fmt::Display for SkillValidationIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.severity())?;
        match self {
            Self::FileTooLarge => write!(f, "SKILL.md exceeds {MAX_SKILL_FILE_BYTES} bytes"),
            Self::InvalidUtf8 => f.write_str("SKILL.md is not UTF-8"),
            Self::ControlCharacter => f.write_str("SKILL.md contains a control character"),
            Self::MissingFrontmatter => f.write_str("expected --- delimited frontmatter"),
            Self::InvalidFrontmatter => f.write_str("invalid or duplicate frontmatter field"),
            Self::MissingName => f.write_str("missing skill name"),
            Self::InvalidName => write!(
                f,
                "name must contain 1 to {MAX_SKILL_NAME_BYTES} lowercase ASCII letters, digits, hyphens or underscores"
            ),
            Self::DirectoryNameMismatch => f.write_str("name must match the parent directory"),
            Self::MissingDescription => f.write_str("missing skill description"),
            Self::InvalidDescription => write!(
                f,
                "description must be a nonempty string of at most {MAX_SKILL_DESCRIPTION_CHARS} characters"
            ),
            Self::UnsafeReference(reference) => write!(f, "unsafe file reference {reference:?}"),
            Self::EmptyBody => f.write_str("skill body is empty"),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SkillMetadata {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SkillValidationResult {
    /// Only populated for valid skills. Consumers need not reinterpret the YAML.
    pub metadata: Option<SkillMetadata>,
    pub issues: Vec<SkillValidationIssue>,
}

impl SkillValidationResult {
    pub fn is_valid(&self) -> bool {
        self.issues
            .iter()
            .all(|issue| issue.severity() != SkillValidationSeverity::Error)
    }
}

/// Validates the top-level name and description scalars and Markdown link
/// destinations (including images and reference definitions). Optional metadata
/// is opaque. Opening files still requires containment and symlink checks.
pub fn validate_skill(bytes: &[u8], parent_directory_name: Option<&str>) -> SkillValidationResult {
    use SkillValidationIssue as Issue;

    let invalid = |issue| SkillValidationResult {
        issues: vec![issue],
        metadata: None,
    };
    if bytes.len() > MAX_SKILL_FILE_BYTES {
        return invalid(Issue::FileTooLarge);
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return invalid(Issue::InvalidUtf8);
    };
    if text.char_indices().any(|(offset, ch)| {
        ch.is_control()
            && !matches!(ch, '\n' | '\t')
            && !(ch == '\r' && text[offset..].starts_with("\r\n"))
    }) {
        return invalid(Issue::ControlCharacter);
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some(FRONTMATTER_DELIMITER) {
        return missing_frontmatter(text);
    }
    let mut frontmatter = Vec::new();
    loop {
        match lines.next() {
            Some(line) if line.trim_end() == FRONTMATTER_DELIMITER => break,
            Some(line) => frontmatter.push(line),
            None => return missing_frontmatter(text),
        }
    }

    let mut issues = Vec::new();
    let Some([name, description]) = fields(&frontmatter) else {
        return invalid(Issue::InvalidFrontmatter);
    };
    match name.as_deref() {
        None => issues.push(Issue::MissingName),
        Some(name)
            if name.is_empty()
                || name.len() > MAX_SKILL_NAME_BYTES
                || !name.bytes().all(|ch| {
                    ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, b'-' | b'_')
                }) =>
        {
            issues.push(Issue::InvalidName)
        }
        Some(name) if parent_directory_name.is_some_and(|parent| parent != name) => {
            issues.push(Issue::DirectoryNameMismatch);
        }
        Some(_) => {}
    }
    match description.as_deref() {
        None => issues.push(Issue::MissingDescription),
        Some(description)
            if description.trim().is_empty()
                || description.chars().count() > MAX_SKILL_DESCRIPTION_CHARS
                || description
                    .chars()
                    .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t')) =>
        {
            issues.push(Issue::InvalidDescription);
        }
        Some(_) => {}
    }
    let body = lines.collect::<Vec<_>>().join("\n");
    if body.trim().is_empty() {
        issues.push(Issue::EmptyBody);
    }
    push_unsafe_references(&body, &mut issues);

    let mut result = SkillValidationResult {
        issues,
        metadata: None,
    };
    if result.is_valid() {
        result.metadata = name
            .zip(description)
            .map(|(name, description)| SkillMetadata { name, description });
    }
    result
}

/// Extract decoded frontmatter `name` and `description` scalars for threat scanning,
/// even if the Markdown body has structural issues.
pub fn extract_frontmatter_metadata(bytes: &[u8]) -> Option<SkillMetadata> {
    if bytes.len() > MAX_SKILL_FILE_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some(FRONTMATTER_DELIMITER) {
        return None;
    }
    let mut frontmatter = Vec::new();
    loop {
        match lines.next() {
            Some(line) if line.trim_end() == FRONTMATTER_DELIMITER => break,
            Some(line) => frontmatter.push(line),
            None => return None,
        }
    }
    let [name, description] = fields(&frontmatter)?;
    if name.is_none() && description.is_none() {
        return None;
    }
    Some(SkillMetadata {
        name: name.unwrap_or_default(),
        description: description.unwrap_or_default(),
    })
}

fn missing_frontmatter(text: &str) -> SkillValidationResult {
    let mut issues = vec![SkillValidationIssue::MissingFrontmatter];
    push_unsafe_references(text, &mut issues);
    SkillValidationResult {
        issues,
        metadata: None,
    }
}

fn push_unsafe_references(body: &str, issues: &mut Vec<SkillValidationIssue>) {
    let mut offset = 0;
    while let Some(start) = LINK_START.find_at(body, offset) {
        let target = body[start.end()..].trim_start();
        let destination = link_destination(target);
        // Continue beyond this token instead of rescanning nested parentheses.
        let opener_bytes = usize::from(target.starts_with('<'));
        offset = body.len() - target.len() + opener_bytes + destination.len();
        if unsafe_reference(destination) {
            issues.push(SkillValidationIssue::UnsafeReference(
                destination.to_owned(),
            ));
        }
    }
}

fn fields(lines: &[&str]) -> Option<[Option<String>; FIELD_COUNT]> {
    let mut values = [None, None];
    let mut lines = lines.iter().copied().peekable();
    while let Some(line) = lines.next() {
        if line.trim_start().starts_with('#') || line.trim().is_empty() {
            continue;
        }
        if line.starts_with(char::is_whitespace) {
            return None;
        }
        let (key, value) = line.split_once(':')?;
        let key = scalar(key.trim(), &[])?;
        if key.is_empty() || key == "<<" {
            return None;
        }
        let mut continuation = Vec::new();
        while lines
            .peek()
            .is_some_and(|next| next.trim().is_empty() || next.starts_with(char::is_whitespace))
        {
            continuation.push(lines.next()?.trim());
        }
        let index = match key.as_str() {
            "name" => NAME_FIELD_INDEX,
            "description" => DESCRIPTION_FIELD_INDEX,
            _ => continue,
        };
        if values[index].is_some() {
            return None;
        }
        values[index] = Some(scalar(value.trim(), &continuation)?);
    }
    Some(values)
}

const FIELD_COUNT: usize = 2;
const NAME_FIELD_INDEX: usize = 0;
const DESCRIPTION_FIELD_INDEX: usize = 1;

fn scalar(value: &str, continuation: &[&str]) -> Option<String> {
    let continuation = continuation.iter().copied().filter(|line| !line.is_empty());
    // Accept the common literal and folded block scalar spellings.
    match value {
        "|" | "|-" | "|+" => return Some(continuation.collect::<Vec<_>>().join("\n")),
        ">" | ">-" | ">+" => return Some(continuation.collect::<Vec<_>>().join(" ")),
        _ => {}
    }
    let value = std::iter::once(value)
        .chain(continuation.filter(|line| !line.starts_with('#')))
        .collect::<Vec<_>>()
        .join(" ");
    let value = value.trim();
    if value.starts_with('"') {
        // Parse quoted strings and escapes using the existing JSON scalar parser.
        let mut parts = serde_json::Deserializer::from_str(value).into_iter::<String>();
        let parsed = parts.next()?.ok()?;
        let tail = &value[parts.byte_offset()..];
        return trailing_comment_or_empty(tail).then_some(parsed);
    }
    if let Some(quoted) = value.strip_prefix('\'') {
        let mut chars = quoted.char_indices().peekable();
        let mut parsed = String::new();
        while let Some((offset, ch)) = chars.next() {
            if ch == '\'' && chars.next_if(|(_, next)| *next == '\'').is_none() {
                return trailing_comment_or_empty(&quoted[offset + ch.len_utf8()..])
                    .then_some(parsed);
            }
            parsed.push(ch);
        }
        return None;
    }
    let value = value
        .split_once(" #")
        .map_or(value, |(before, _)| before.trim_end());
    if value.starts_with('#') {
        return Some(String::new());
    }
    if value.starts_with(['&', '*', '!', '[', '{', '>', '|', '%', '@', '`']) || value.contains(": ")
    {
        return None;
    }
    if value.eq_ignore_ascii_case("null") || value == "~" {
        return Some(String::new());
    }
    Some(value.to_owned())
}

fn trailing_comment_or_empty(tail: &str) -> bool {
    tail.trim().is_empty()
        || tail.starts_with(char::is_whitespace) && tail.trim_start().starts_with('#')
}

static LINK_START: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)\]\(|^[ \t]*\[[^\]\r\n]+\]:").expect("valid Markdown link pattern")
});

fn link_destination(target: &str) -> &str {
    let angle = target.starts_with('<');
    let destination = target.strip_prefix('<').unwrap_or(target);
    let mut nested_parentheses = 0usize;
    let mut chars = destination.char_indices().peekable();
    while let Some((offset, ch)) = chars.next() {
        match ch {
            '\\' if chars
                .next_if(|(_, next)| next.is_ascii_punctuation())
                .is_some() => {}
            '>' | '\n' if angle => return &destination[..offset],
            _ if angle => {}
            '(' => nested_parentheses += 1,
            ')' if nested_parentheses != 0 => nested_parentheses -= 1,
            ')' => return &destination[..offset],
            ch if ch.is_whitespace() => return &destination[..offset],
            _ => {}
        }
    }
    destination
}

fn unsafe_reference(destination: &str) -> bool {
    let destination = destination.trim();
    // External web and email links are not resolved as project files.
    if destination.split_once(':').is_some_and(|(scheme, _)| {
        ["http", "https", "mailto"]
            .iter()
            .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
    }) {
        return false;
    }
    // Reject ambiguous entity and percent encodings before testing components.
    // Markdown consumers disagree about which escaped spellings to normalize.
    if destination.contains("&#") || HTML_ENTITY.is_match(destination) {
        return true;
    }
    if unsafe_local_path(destination) {
        return true;
    }
    if !destination.contains('\\') {
        return false;
    }
    // Check Markdown punctuation escapes as well as literal Windows separators.
    let mut chars = destination.chars().peekable();
    let mut unescaped = String::with_capacity(destination.len());
    while let Some(ch) = chars.next() {
        let ch = if ch == '\\' {
            chars.next_if(char::is_ascii_punctuation).unwrap_or(ch)
        } else {
            ch
        };
        unescaped.push(ch);
    }
    unsafe_local_path(&unescaped)
}

fn has_unsafe_path_parts(decoded: &str) -> bool {
    decoded.starts_with(['/', '\\'])
        || decoded.contains([':', '%'])
        || decoded.chars().any(char::is_control)
        || decoded.split(['/', '\\']).any(|part| {
            part == ".." || (part.trim_end_matches([' ', '.']).is_empty() && part.starts_with(".."))
        })
}

fn unsafe_local_path(destination: &str) -> bool {
    let Some(full_decoded) = decode_percent_escapes(destination) else {
        return true;
    };
    if has_unsafe_path_parts(&full_decoded) {
        return true;
    }
    let path = destination.split(['#', '?']).next().unwrap_or_default();
    let Some(decoded) = decode_percent_escapes(path) else {
        return true;
    };
    has_unsafe_path_parts(&decoded)
}

static HTML_ENTITY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"&[a-zA-Z][a-zA-Z0-9]*;").expect("valid entity pattern"));

fn decode_percent_escapes(path: &str) -> Option<String> {
    const PERCENT_ESCAPE_HEX_DIGITS: usize = 2;
    const HEX_RADIX: u32 = 16;
    let mut decoded = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let mut value = 0;
            for _ in 0..PERCENT_ESCAPE_HEX_DIGITS {
                value = value * HEX_RADIX + char::from(bytes.next()?).to_digit(HEX_RADIX)?;
            }
            decoded.push(value as u8);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use SkillValidationIssue as Issue;

    const INDENTED_FIELD: &str = "---\nname: docs_2\n description: invalid indentation\n---\n";
    const FRONTMATTER: &str = "---\nname: docs_2\ndescription: Writes docs.\n---\n";

    fn validate(body: &str) -> SkillValidationResult {
        validate_skill(format!("{FRONTMATTER}{body}").as_bytes(), Some("docs_2"))
    }

    #[test]
    fn validates_frontmatter_and_safe_links() {
        let result = validate(
            "Read [guide](references/a%20b.md), [web](https://example.org/a) and [here](#heading).\n[ref]: <assets/file name.txt>",
        );
        assert!(result.is_valid());
        assert!(result.issues.is_empty());
    }

    #[test]
    fn supports_crlf_quoted_fields_and_block_descriptions() {
        let text = "---\r\n\"name\": 'docs_2' # comment\r\ndescription: >-\r\n  Write docs.\r\n  Review drafts.\r\nmetadata:\r\n  author: team\r\n---\r\n# Docs\r\n";
        let result = validate_skill(text.as_bytes(), Some("docs_2"));
        assert!(result.issues.is_empty());
        let metadata = result.metadata.unwrap();
        assert_eq!(metadata.name, "docs_2");
        assert_eq!(metadata.description, "Write docs. Review drafts.");
    }

    #[test]
    fn requires_both_frontmatter_delimiters() {
        for text in ["# No frontmatter", "---\nname: docs_2"] {
            assert_eq!(
                validate_skill(text.as_bytes(), None).issues,
                [Issue::MissingFrontmatter]
            );
        }
        assert_eq!(
            validate_skill(b"# Legacy\n[escape](../other)", None).issues,
            [
                Issue::MissingFrontmatter,
                Issue::UnsafeReference("../other".to_owned()),
            ]
        );
    }

    #[test]
    fn reports_missing_and_mismatched_fields() {
        let missing = validate_skill(b"---\nmetadata: {}\n---\nBody", None);
        assert_eq!(
            missing.issues,
            [Issue::MissingName, Issue::MissingDescription]
        );
        let wrong = validate_skill(FRONTMATTER.as_bytes(), Some("other"));
        assert!(wrong.issues.contains(&Issue::DirectoryNameMismatch));
        assert!(!wrong.is_valid());
    }

    #[test]
    fn validates_required_field_limits_and_characters() {
        let long_name = "a".repeat(MAX_SKILL_NAME_BYTES + 1);
        for name in ["Bad", "slash/name", "café", &long_name] {
            let text = format!("---\nname: {name}\ndescription: Docs\n---\nBody");
            assert_eq!(
                validate_skill(text.as_bytes(), None).issues,
                [Issue::InvalidName]
            );
        }
        let long_description = "é".repeat(MAX_SKILL_DESCRIPTION_CHARS + 1);
        for description in ["''", "null", &long_description] {
            let text = format!("---\nname: docs\ndescription: {description}\n---\nBody");
            assert_eq!(
                validate_skill(text.as_bytes(), None).issues,
                [Issue::InvalidDescription]
            );
        }
    }

    #[test]
    fn rejects_ambiguous_frontmatter() {
        for text in [
            INDENTED_FIELD,
            "---\nname: docs\n\"name\": other\ndescription: Docs\n---\nBody",
            "---\nname: docs\ndescription: [one, two]\n---\nBody",
        ] {
            assert_eq!(
                validate_skill(text.as_bytes(), None).issues,
                [Issue::InvalidFrontmatter]
            );
        }
    }

    #[test]
    fn checks_byte_limit_encoding_and_control_characters() {
        let oversized = vec![b'a'; MAX_SKILL_FILE_BYTES + 1];
        assert_eq!(
            validate_skill(&oversized, None).issues,
            [Issue::FileTooLarge]
        );
        assert_eq!(validate_skill(b"\xff", None).issues, [Issue::InvalidUtf8]);
        for ch in ['\0', '\u{1b}', '\u{85}', '\r'] {
            assert_eq!(
                validate(&format!("Body{ch}here")).issues,
                [Issue::ControlCharacter]
            );
        }
        let escaped = b"---\nname: docs\ndescription: \"Bad\\u0000\"\n---\nBody";
        assert_eq!(
            validate_skill(escaped, None).issues,
            [Issue::InvalidDescription]
        );
    }

    #[test]
    fn rejects_relative_traversal_and_absolute_paths_on_both_platforms() {
        for destination in [
            "../secrets",
            "assets(a)/../../secret",
            r"assets/a\)/../../secret",
            r"assets/\.\./secret",
            r"assets\..\secret",
            "/etc/passwd",
            r"C:\private\foo",
            r"C:private",
            "//share/private",
            r"\root\private",
            "file:///tmp/key",
            "%2e%2e%2fsecret",
            "%252e%252e/secret",
            "&#46;&#46;/key",
            "<assets/.. /secret>",
            "x#/../../secret",
            "a?/../../../etc/passwd",
        ] {
            let result = validate(&format!("[file]({destination})"));
            assert!(
                matches!(result.issues.as_slice(), [Issue::UnsafeReference(_)]),
                "{destination}"
            );
        }
        assert!(matches!(
            validate("[file]: ../secret").issues.as_slice(),
            [Issue::UnsafeReference(_)]
        ));
        assert!(matches!(
            validate("![file](\n<../secret file>)").issues.as_slice(),
            [Issue::UnsafeReference(_)]
        ));
    }

    #[test]
    fn empty_body_is_a_warning() {
        let result = validate("");
        assert!(result.is_valid());
        assert_eq!(result.issues, [Issue::EmptyBody]);
        assert_eq!(result.issues[0].to_string(), "warning: skill body is empty");
    }
}
