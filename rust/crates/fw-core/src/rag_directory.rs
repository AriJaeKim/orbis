//! RAG directory tree contract and strict path sanitizer.
//!
//! A [`RagDirectorySnapshot`] is the display-safe shape of "what the local RAG index covers": a
//! bounded list of relative folders, each with a bounded list of files and chunk counts. Every
//! count is an `Option<u64>`: `None` means *unknown* and is never coerced to `0`, and an aggregate
//! over any unknown (or overflowing) member is itself `None`.
//!
//! The sanitizer is deliberately strict and fail-closed. It never "repairs" a dangerous path:
//! absolute paths, drive letters, UNC shares, `~`, `..`, dotfiles (`.git`, `.env`), encoded
//! separators, control characters and embedded credential shapes are all rejected, and errors carry
//! only the input index and a reason code, never the offending text.
use crate::secrets::looks_like_raw_secret;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Maximum folders (directories that contain at least one file) in one snapshot.
pub const MAX_FOLDERS: usize = 25;
/// Maximum files listed in one folder.
pub const MAX_FILES_PER_FOLDER: usize = 15;
/// Maximum bytes in one sanitized relative path.
pub const MAX_PATH_BYTES: usize = 256;
/// Maximum bytes in one path component.
pub const MAX_COMPONENT_BYTES: usize = 128;
/// Maximum components in one relative path (including the file name).
pub const MAX_DEPTH: usize = 8;
/// Folder path used for files that sit directly at the index root.
pub const ROOT_FOLDER: &str = ".";

/// Why a path was rejected. Never carries the path itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RagPathError {
    Empty,
    TooLong,
    TooDeep,
    ControlChar,
    Absolute,
    Traversal,
    Hidden,
    EncodedSeparator,
    InvalidComponent,
    Secret,
}

impl fmt::Display for RagPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "empty path",
            Self::TooLong => "path too long",
            Self::TooDeep => "path too deep",
            Self::ControlChar => "control character in path",
            Self::Absolute => "absolute path",
            Self::Traversal => "parent traversal",
            Self::Hidden => "hidden (dot) path component",
            Self::EncodedSeparator => "encoded path separator or dot",
            Self::InvalidComponent => "invalid path component",
            Self::Secret => "credential-like text in path",
        })
    }
}

/// Why a directory snapshot could not be built or validated. Never carries input text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RagDirectoryError {
    InvalidPath { index: usize, reason: RagPathError },
    DuplicatePath { index: usize },
    TooManyFolders { limit: usize },
    TooManyFiles { limit: usize },
}

impl fmt::Display for RagDirectoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath { index, reason } => write!(f, "entry {index}: {reason}"),
            Self::DuplicatePath { index } => write!(f, "entry {index}: duplicate path"),
            Self::TooManyFolders { limit } => write!(f, "more than {limit} folders"),
            Self::TooManyFiles { limit } => write!(f, "more than {limit} files in a folder"),
        }
    }
}

impl std::error::Error for RagDirectoryError {}

/// One file in a folder. `chunks: None` means the chunk count is unknown, not zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RagFileEntry {
    pub name: String,
    pub chunks: Option<u64>,
}

/// One folder with its listed files. `file_count` and `chunk_count` are aggregates over `files`
/// and are `None` when any member count is unknown (or the sum overflows).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RagFolderEntry {
    pub path: String,
    pub files: Vec<RagFileEntry>,
    pub file_count: Option<u64>,
    pub chunk_count: Option<u64>,
}

/// Bounded, sanitized, deterministically ordered directory tree. [`Default`] is the *unknown*
/// snapshot (no folders, `None` totals), never a zero-count one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RagDirectorySnapshot {
    pub folders: Vec<RagFolderEntry>,
    pub total_files: Option<u64>,
    pub total_chunks: Option<u64>,
}

/// One raw indexed file as reported by a source, before sanitization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RagFileInput<'a> {
    pub path: &'a str,
    pub chunks: Option<u64>,
}

/// Sum that is `None` when any term is unknown or the total overflows.
fn sum_known(mut values: impl Iterator<Item = Option<u64>>) -> Option<u64> {
    values.try_fold(0u64, |acc, v| acc.checked_add(v?))
}

/// Higher chunk counts first; unknown counts last.
fn chunk_order(a: Option<u64>, b: Option<u64>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => y.cmp(&x),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// `(prefix, minimum token characters after it, accepts only [0-9A-Z] after it)`.
const SECRET_PREFIXES: [(&str, usize, bool); 8] = [
    ("AKIA", 16, true),
    ("ASIA", 16, true),
    ("sk-", 8, false),
    ("ghp_", 8, false),
    ("gho_", 8, false),
    ("ghu_", 8, false),
    ("ghs_", 8, false),
    ("github_pat_", 8, false),
];

/// Minimum token characters after a mid-word `sk-` that are rejected on length alone.
const SK_MIDWORD_LONG_TAIL: usize = 12;

/// True when `s` holds a credential-shaped token anywhere. There is deliberately no word-boundary
/// requirement, so `fooAKIA...` or `xghp_...` cannot hide a credential behind a leading
/// alphanumeric. Ordinary words such as `disk-usage` or `task-list` stay safe because every
/// prefix also needs a real token-length run after it.
///
/// `sk-` is the one prefix that is also the end of common English words (`ri`+`sk-register`), so it
/// is judged by where it sits:
/// - at a boundary (start of string or after a non-alphanumeric): any 8+ token characters reject;
/// - mid-word (after an ASCII alphanumeric): reject 12+ token characters, or 8+ token characters
///   that include a digit, an uppercase letter, `_` or `-`.
fn has_secret_token(s: &str) -> bool {
    s.char_indices().any(|(i, _)| {
        let rest = &s[i..];
        let after_alnum = s[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric());
        SECRET_PREFIXES
            .iter()
            .any(|&(prefix, min_tail, upper_digit)| {
                rest.strip_prefix(prefix).is_some_and(|tail| {
                    let run: Vec<char> = tail
                        .chars()
                        .take_while(|t| {
                            if upper_digit {
                                t.is_ascii_uppercase() || t.is_ascii_digit()
                            } else {
                                t.is_ascii_alphanumeric() || *t == '-' || *t == '_'
                            }
                        })
                        .collect();
                    if prefix == "sk-" && after_alnum {
                        run.len() >= SK_MIDWORD_LONG_TAIL
                            || (run.len() >= min_tail
                                && run.iter().any(|t| {
                                    t.is_ascii_digit()
                                        || t.is_ascii_uppercase()
                                        || *t == '_'
                                        || *t == '-'
                                }))
                    } else {
                        run.len() >= min_tail
                    }
                })
            })
    })
}

fn looks_like_drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn check_component(comp: &str) -> Result<(), RagPathError> {
    if comp.len() > MAX_COMPONENT_BYTES {
        return Err(RagPathError::TooLong);
    }
    let lower = comp.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") {
        return Err(RagPathError::EncodedSeparator);
    }
    if comp.starts_with('.') {
        return Err(RagPathError::Hidden);
    }
    if comp.starts_with(' ')
        || comp.ends_with(' ')
        || comp.ends_with('.')
        || comp.contains([':', '<', '>', '"', '|', '?', '*'])
    {
        return Err(RagPathError::InvalidComponent);
    }
    Ok(())
}

/// Validate and normalize a relative path from an untrusted source.
///
/// Backslashes become `/`, and `.` and empty components (`a//./b`) collapse. Everything else
/// suspicious is rejected rather than rewritten: see [`RagPathError`].
pub fn sanitize_relative_path(raw: &str) -> Result<String, RagPathError> {
    if raw.trim().is_empty() {
        return Err(RagPathError::Empty);
    }
    if raw.len() > MAX_PATH_BYTES {
        return Err(RagPathError::TooLong);
    }
    if raw.chars().any(char::is_control) {
        return Err(RagPathError::ControlChar);
    }
    let norm = raw.replace('\\', "/");
    // The tilde check looks at the first real component, after leading `.`/empty segments
    // collapse, so `./~/x` is rejected on the first pass exactly like `~/x`.
    let first_component = norm.split('/').find(|c| !c.is_empty() && *c != ".");
    if norm.starts_with('/')
        || first_component.is_some_and(|c| c.starts_with('~'))
        || looks_like_drive(&norm)
    {
        return Err(RagPathError::Absolute);
    }
    let mut parts: Vec<&str> = Vec::new();
    for comp in norm.split('/') {
        match comp {
            "" | "." => {}
            ".." => return Err(RagPathError::Traversal),
            _ => {
                check_component(comp)?;
                parts.push(comp);
            }
        }
    }
    if parts.is_empty() {
        return Err(RagPathError::Empty);
    }
    if parts.len() > MAX_DEPTH {
        return Err(RagPathError::TooDeep);
    }
    let clean = parts.join("/");
    if has_secret_token(&clean) || looks_like_raw_secret(&clean, false) {
        return Err(RagPathError::Secret);
    }
    Ok(clean)
}

fn finish_folder(path: String, mut files: Vec<RagFileEntry>) -> RagFolderEntry {
    files.sort_by(|a, b| chunk_order(a.chunks, b.chunks).then_with(|| a.name.cmp(&b.name)));
    RagFolderEntry {
        file_count: u64::try_from(files.len()).ok(),
        chunk_count: sum_known(files.iter().map(|f| f.chunks)),
        path,
        files,
    }
}

/// Sanitize raw indexed files and group them into a bounded, deterministically sorted tree.
///
/// Folders are the sanitized parent directories (files at the index root go under
/// [`ROOT_FOLDER`]). Folders and files are ordered by chunk count descending (unknown last), then
/// by path/name bytewise, so the result does not depend on input order. Any invalid path,
/// duplicate (after normalization), or bound violation fails the whole build: nothing is silently
/// dropped or truncated.
pub fn build_directory_snapshot(
    files: &[RagFileInput<'_>],
) -> Result<RagDirectorySnapshot, RagDirectoryError> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut groups: BTreeMap<String, Vec<RagFileEntry>> = BTreeMap::new();
    for (index, input) in files.iter().enumerate() {
        let clean = sanitize_relative_path(input.path)
            .map_err(|reason| RagDirectoryError::InvalidPath { index, reason })?;
        if !seen.insert(clean.clone()) {
            return Err(RagDirectoryError::DuplicatePath { index });
        }
        let (dir, name) = clean
            .rsplit_once('/')
            .unwrap_or((ROOT_FOLDER, clean.as_str()));
        groups
            .entry(dir.to_owned())
            .or_default()
            .push(RagFileEntry {
                name: name.to_owned(),
                chunks: input.chunks,
            });
    }
    if groups.len() > MAX_FOLDERS {
        return Err(RagDirectoryError::TooManyFolders { limit: MAX_FOLDERS });
    }
    if groups.values().any(|f| f.len() > MAX_FILES_PER_FOLDER) {
        return Err(RagDirectoryError::TooManyFiles {
            limit: MAX_FILES_PER_FOLDER,
        });
    }
    let mut folders: Vec<RagFolderEntry> = groups
        .into_iter()
        .map(|(path, files)| finish_folder(path, files))
        .collect();
    folders.sort_by(|a, b| {
        chunk_order(a.chunk_count, b.chunk_count).then_with(|| a.path.cmp(&b.path))
    });
    Ok(RagDirectorySnapshot {
        total_files: sum_known(folders.iter().map(|f| f.file_count)),
        total_chunks: sum_known(folders.iter().map(|f| f.chunk_count)),
        folders,
    })
}

impl RagDirectorySnapshot {
    /// The "directory not available" snapshot: no folders and unknown (not zero) totals.
    pub fn unknown() -> Self {
        Self::default()
    }

    /// Re-validate a snapshot from an untrusted source (for example one deserialized from JSON)
    /// by flattening it back to raw files and rebuilding it. Declared aggregates are discarded
    /// and recomputed, ordering is restored, and every path is sanitized again. A file name
    /// that is empty, `.`, `..` or contains a separator is rejected as an invalid path before it
    /// is joined to its folder. The folder bound is enforced on the declared folder list before any
    /// empty folder is discarded, and a snapshot with no folders and unknown totals stays unknown.
    pub fn sanitized(&self) -> Result<Self, RagDirectoryError> {
        if self.folders.len() > MAX_FOLDERS {
            return Err(RagDirectoryError::TooManyFolders { limit: MAX_FOLDERS });
        }
        if self.folders.is_empty() && self.total_files.is_none() && self.total_chunks.is_none() {
            return Ok(Self::unknown());
        }
        let mut paths: Vec<(String, Option<u64>)> = Vec::new();
        for (index, folder) in self.folders.iter().enumerate() {
            let bad = |reason| RagDirectoryError::InvalidPath { index, reason };
            if folder.path != ROOT_FOLDER {
                sanitize_relative_path(&folder.path).map_err(bad)?;
            }
            if folder.files.len() > MAX_FILES_PER_FOLDER {
                return Err(RagDirectoryError::TooManyFiles {
                    limit: MAX_FILES_PER_FOLDER,
                });
            }
            for file in &folder.files {
                if file.name.is_empty()
                    || file.name == "."
                    || file.name == ".."
                    || file.name.contains(['/', '\\'])
                {
                    return Err(bad(RagPathError::InvalidComponent));
                }
                let full = if folder.path == ROOT_FOLDER {
                    file.name.clone()
                } else {
                    format!("{}/{}", folder.path, file.name)
                };
                paths.push((full, file.chunks));
            }
        }
        let inputs: Vec<RagFileInput<'_>> = paths
            .iter()
            .map(|(path, chunks)| RagFileInput {
                path,
                chunks: *chunks,
            })
            .collect();
        build_directory_snapshot(&inputs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file(path: &str, chunks: Option<u64>) -> RagFileInput<'_> {
        RagFileInput { path, chunks }
    }

    fn reason(path: &str) -> RagPathError {
        sanitize_relative_path(path).expect_err(path)
    }

    // ---- path sanitizer: accepted shapes ----

    #[test]
    fn accepts_and_normalizes_plain_relative_paths() {
        assert_eq!(
            sanitize_relative_path("docs/guide.md").unwrap(),
            "docs/guide.md"
        );
        assert_eq!(sanitize_relative_path("a\\b\\c.txt").unwrap(), "a/b/c.txt");
        assert_eq!(sanitize_relative_path("./a//./b.md").unwrap(), "a/b.md");
        assert_eq!(sanitize_relative_path("readme.md").unwrap(), "readme.md");
        assert_eq!(
            sanitize_relative_path("docs/Straße ü.md").unwrap(),
            "docs/Straße ü.md"
        );
        assert_eq!(
            sanitize_relative_path("docs/a b.md").unwrap(),
            "docs/a b.md"
        );
    }

    #[test]
    fn ordinary_words_that_contain_secret_prefixes_are_not_secrets() {
        for ok in [
            "docs/disk-usage.md",
            "docs/task-list.md",
            "docs/risk-register.md",
            "docs/sk-notes.md",
            "docs/ASIAN-markets.md",
            "docs/AKIA.md",
            "docs/ghp_x.md",
            "docs/github_pat_x.md",
        ] {
            assert!(sanitize_relative_path(ok).is_ok(), "{ok}");
        }
    }

    // ---- path sanitizer: rejections ----

    #[test]
    fn rejects_absolute_paths() {
        for p in [
            "/etc/passwd",
            concat!("/Us", "ers/alice/notes.md"),
            "\\Users\\alice\\notes.md",
            concat!("C:\\Us", "ers\\alice\\notes.md"),
            concat!("c:/Us", "ers/alice/notes.md"),
            "C:notes.md",
            "\\\\server\\share\\a.md",
            "//server/share/a.md",
            "~/notes.md",
            "~alice/notes.md",
        ] {
            assert_eq!(reason(p), RagPathError::Absolute, "{p}");
        }
    }

    #[test]
    fn rejects_parent_traversal_anywhere() {
        for p in [
            "..",
            "../a.md",
            "a/../b.md",
            "a/b/..",
            "a\\..\\b.md",
            "docs/../../x",
        ] {
            assert_eq!(reason(p), RagPathError::Traversal, "{p}");
        }
    }

    #[test]
    fn rejects_dotfiles_and_hidden_directories() {
        for p in [
            ".git/config",
            "a/.git/HEAD",
            ".env",
            "docs/.env.local",
            ".ssh/id_rsa",
            "a/.hidden/b.md",
            "...",
        ] {
            assert_eq!(reason(p), RagPathError::Hidden, "{p}");
        }
    }

    #[test]
    fn rejects_encoded_separators_and_dots() {
        for p in [
            "%2e%2e/a.md",
            "a/%2E%2E/b.md",
            "a%2fb.md",
            "a%5Cb.md",
            "%2e/x",
        ] {
            assert_eq!(reason(p), RagPathError::EncodedSeparator, "{p}");
        }
    }

    #[test]
    fn rejects_empty_and_whitespace_only_paths() {
        for p in ["", " ", "\t", ".", "./", "./.", "//", "\u{3000}"] {
            // "//" starts with a separator, so it is absolute; the rest collapse to nothing.
            let want = if p.starts_with('/') {
                RagPathError::Absolute
            } else {
                RagPathError::Empty
            };
            assert_eq!(reason(p), want, "{p:?}");
        }
    }

    #[test]
    fn rejects_control_characters_including_nul_and_newline() {
        for p in [
            "a\0b.md",
            "a\nb.md",
            "a\rb.md",
            "a\tb.md",
            "a\u{7f}b.md",
            "a\u{1b}[0m.md",
        ] {
            assert_eq!(reason(p), RagPathError::ControlChar, "{p:?}");
        }
    }

    #[test]
    fn rejects_invalid_components() {
        for p in [
            "a/b:stream.md",
            "docs/trailing-dot.",
            "docs/trailing-space ",
            "docs/ leading.md",
            "docs/what?.md",
            "docs/a*b.md",
            "docs/a<b>.md",
            "docs/a|b.md",
            "docs/a\"b.md",
        ] {
            assert_eq!(reason(p), RagPathError::InvalidComponent, "{p:?}");
        }
    }

    #[test]
    fn rejects_embedded_secret_shapes() {
        for p in [
            concat!("docs/", "AKIA", "IOSFODNN7EXAMPLE.md"),
            concat!("AKIA", "IOSFODNN7EXAMPLE"),
            concat!("keys/", "ASIA", "IOSFODNN7EXAMPLE.txt"),
            "notes/sk-abcdefghijklmnop.md",
            "notes/sk-proj-abc123def456.md",
            "notes/sk-proj-abc123.md",
            "notes/key_sk-abcdefghijklmnop.md",
            concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789.md"),
            "a/ghp_abcdefgh/b.md",
            "gho_abcdefgh.md",
            "github_pat_abcdefgh12345.md",
            "docs/NAME=value.md",
        ] {
            assert_eq!(reason(p), RagPathError::Secret, "{p}");
        }
    }

    #[test]
    fn secret_prefixes_are_detected_without_a_leading_boundary() {
        for p in [
            "docs/fooAKIAIOSFODNN7EXAMPLE.md",
            "docs/xASIAIOSFODNN7EXAMPLE.md",
            "docs/1ghp_abcdefgh.md",
            "docs/xgho_abcdefgh.md",
            "docs/xghu_abcdefgh.md",
            "docs/xghs_abcdefgh.md",
            "docs/xgithub_pat_abcdefgh.md",
            "docs/xsk-abcdefghijkl.md",
            "docs/abc123sk-abcdefghijklmnop.md",
            "docs/abc123sk-proj-1234.md",
            "docs/prefixsk-proj-1234.md",
            "docs/foo_sk-proj-abc123.md",
        ] {
            assert_eq!(reason(p), RagPathError::Secret, "{p}");
        }
        for ok in [
            "docs/disk-usage.md",
            "docs/task-list.md",
            "docs/xsk-short.md",
            "docs/sk-abcdefg.md",
            "docs/risk-register.md",
            "docs/fooAKIAshort.md",
        ] {
            assert!(sanitize_relative_path(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn leading_tilde_after_dot_segments_is_rejected_on_first_pass() {
        for p in [
            "./~/notes.md",
            "././~alice/notes.md",
            ".//~/notes.md",
            ".\\~\\x.md",
        ] {
            assert_eq!(reason(p), RagPathError::Absolute, "{p}");
        }
        // A tilde that is not at the start of the path stays an ordinary character.
        assert_eq!(sanitize_relative_path("a/~b.md").unwrap(), "a/~b.md");
        assert_eq!(sanitize_relative_path("./a/~b.md").unwrap(), "a/~b.md");
    }

    #[test]
    fn rejects_overlong_and_overdeep_paths() {
        let long_component = "a".repeat(MAX_COMPONENT_BYTES + 1);
        assert_eq!(reason(&long_component), RagPathError::TooLong);
        let long_path = vec!["abcdefghij"; 30].join("/");
        assert!(long_path.len() > MAX_PATH_BYTES);
        assert_eq!(reason(&long_path), RagPathError::TooLong);
        assert_eq!(
            sanitize_relative_path("d/".repeat(MAX_DEPTH).trim_end_matches('/')).map(|p| p.len()),
            Ok(MAX_DEPTH * 2 - 1)
        );
        assert_eq!(reason(&"d/".repeat(MAX_DEPTH + 1)), RagPathError::TooDeep);
        let max_component = "a".repeat(MAX_COMPONENT_BYTES);
        assert!(sanitize_relative_path(&max_component).is_ok());
    }

    #[test]
    fn path_error_text_never_echoes_input() {
        let secret = concat!("AKIA", "IOSFODNN7EXAMPLE");
        let err =
            build_directory_snapshot(&[file(&format!("docs/{secret}.md"), Some(1))]).unwrap_err();
        assert!(!err.to_string().contains(secret));
        assert!(!format!("{err:?}").contains(secret));
        let err =
            build_directory_snapshot(&[file(concat!("/Us", "ers/alice/x.md"), None)]).unwrap_err();
        assert!(!err.to_string().contains("alice"));
        assert!(!format!("{err:?}").contains("alice"));
    }

    // ---- builder ----

    #[test]
    fn empty_input_is_a_known_empty_snapshot_but_default_is_unknown() {
        let snap = build_directory_snapshot(&[]).unwrap();
        assert!(snap.folders.is_empty());
        assert_eq!(snap.total_files, Some(0));
        assert_eq!(snap.total_chunks, Some(0));
        let unknown = RagDirectorySnapshot::unknown();
        assert_eq!(unknown, RagDirectorySnapshot::default());
        assert!(unknown.folders.is_empty());
        assert_eq!(unknown.total_files, None);
        assert_eq!(unknown.total_chunks, None);
    }

    #[test]
    fn groups_by_parent_directory_with_root_bucket() {
        let snap = build_directory_snapshot(&[
            file("readme.md", Some(2)),
            file("docs/a.md", Some(3)),
            file("docs/guide/b.md", Some(4)),
            file("docs\\c.md", Some(5)),
        ])
        .unwrap();
        let paths: Vec<&str> = snap.folders.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["docs", "docs/guide", ".",]);
        let docs = &snap.folders[0];
        assert_eq!(docs.chunk_count, Some(8));
        assert_eq!(docs.file_count, Some(2));
        let root = snap.folders.iter().find(|f| f.path == ROOT_FOLDER).unwrap();
        assert_eq!(root.files[0].name, "readme.md");
        assert_eq!(snap.total_files, Some(4));
        assert_eq!(snap.total_chunks, Some(14));
    }

    #[test]
    fn folders_sort_by_chunks_desc_then_path_and_files_by_chunks_then_name() {
        let snap = build_directory_snapshot(&[
            file("b/x.md", Some(5)),
            file("a/x.md", Some(5)),
            file("c/big.md", Some(50)),
            file("c/small.md", Some(1)),
            file("c/mid-b.md", Some(10)),
            file("c/mid-a.md", Some(10)),
        ])
        .unwrap();
        let folders: Vec<&str> = snap.folders.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(folders, ["c", "a", "b"]);
        let files: Vec<&str> = snap.folders[0]
            .files
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(files, ["big.md", "mid-a.md", "mid-b.md", "small.md"]);
    }

    #[test]
    fn output_is_independent_of_input_order() {
        let items = [
            ("z/a.md", Some(1)),
            ("y/b.md", Some(9)),
            ("y/a.md", None),
            ("x/c.md", Some(9)),
            ("top.md", Some(3)),
            ("z/b.md", Some(4)),
        ];
        let forward: Vec<_> = items.iter().map(|(p, c)| file(p, *c)).collect();
        let mut reversed = forward.clone();
        reversed.reverse();
        let mut rotated = forward.clone();
        rotated.rotate_left(2);
        let want = build_directory_snapshot(&forward).unwrap();
        assert_eq!(build_directory_snapshot(&reversed).unwrap(), want);
        assert_eq!(build_directory_snapshot(&rotated).unwrap(), want);
    }

    #[test]
    fn unknown_counts_stay_none_and_poison_aggregates() {
        let snap = build_directory_snapshot(&[
            file("a/known.md", Some(7)),
            file("a/unknown.md", None),
            file("b/known.md", Some(2)),
        ])
        .unwrap();
        let a = snap.folders.iter().find(|f| f.path == "a").unwrap();
        let b = snap.folders.iter().find(|f| f.path == "b").unwrap();
        assert_eq!(a.chunk_count, None);
        assert_eq!(a.file_count, Some(2));
        assert_eq!(b.chunk_count, Some(2));
        assert_eq!(snap.total_chunks, None);
        assert_eq!(snap.total_files, Some(3));
        let unknown_file = a.files.iter().find(|f| f.name == "unknown.md").unwrap();
        assert_eq!(unknown_file.chunks, None);
        // Known folders sort before unknown ones; unknown files sort last within a folder.
        assert_eq!(snap.folders[0].path, "b");
        assert_eq!(a.files.last().unwrap().name, "unknown.md");
    }

    #[test]
    fn explicit_zero_is_preserved_and_distinct_from_unknown() {
        let snap = build_directory_snapshot(&[file("a/zero.md", Some(0)), file("a/none.md", None)])
            .unwrap();
        let a = &snap.folders[0];
        assert_eq!(a.files[0].chunks, Some(0));
        assert_eq!(a.files[1].chunks, None);
        assert_eq!(a.chunk_count, None);
        let all_zero = build_directory_snapshot(&[file("a/zero.md", Some(0))]).unwrap();
        assert_eq!(all_zero.total_chunks, Some(0));
    }

    #[test]
    fn overflowing_sums_become_unknown_not_wrapped_or_saturated() {
        let snap = build_directory_snapshot(&[
            file("a/x.md", Some(u64::MAX)),
            file("a/y.md", Some(1)),
            file("b/z.md", Some(u64::MAX)),
        ])
        .unwrap();
        let a = snap.folders.iter().find(|f| f.path == "a").unwrap();
        assert_eq!(a.chunk_count, None);
        assert_eq!(snap.total_chunks, None);
        let max_only = build_directory_snapshot(&[file("a/x.md", Some(u64::MAX))]).unwrap();
        assert_eq!(max_only.total_chunks, Some(u64::MAX));
    }

    #[test]
    fn duplicate_paths_are_rejected_after_normalization() {
        let err = build_directory_snapshot(&[file("a/b.md", Some(1)), file("a//./b.md", Some(2))])
            .unwrap_err();
        assert_eq!(err, RagDirectoryError::DuplicatePath { index: 1 });
        let err = build_directory_snapshot(&[file("a/b.md", Some(1)), file("a\\b.md", Some(2))])
            .unwrap_err();
        assert_eq!(err, RagDirectoryError::DuplicatePath { index: 1 });
    }

    #[test]
    fn one_bad_path_fails_the_whole_build_with_its_index() {
        let err = build_directory_snapshot(&[
            file("ok/a.md", Some(1)),
            file("ok/b.md", Some(1)),
            file("../escape.md", Some(1)),
            file(".env", Some(1)),
        ])
        .unwrap_err();
        assert_eq!(
            err,
            RagDirectoryError::InvalidPath {
                index: 2,
                reason: RagPathError::Traversal
            }
        );
    }

    #[test]
    fn folder_bound_is_inclusive_at_25() {
        let paths: Vec<String> = (0..MAX_FOLDERS)
            .map(|i| format!("dir{i:02}/f.md"))
            .collect();
        let inputs: Vec<_> = paths.iter().map(|p| file(p, Some(1))).collect();
        let snap = build_directory_snapshot(&inputs).unwrap();
        assert_eq!(snap.folders.len(), MAX_FOLDERS);

        let paths: Vec<String> = (0..=MAX_FOLDERS)
            .map(|i| format!("dir{i:02}/f.md"))
            .collect();
        let inputs: Vec<_> = paths.iter().map(|p| file(p, Some(1))).collect();
        assert_eq!(
            build_directory_snapshot(&inputs).unwrap_err(),
            RagDirectoryError::TooManyFolders { limit: 25 }
        );
    }

    #[test]
    fn files_per_folder_bound_is_inclusive_at_15() {
        let paths: Vec<String> = (0..MAX_FILES_PER_FOLDER)
            .map(|i| format!("d/f{i:02}.md"))
            .collect();
        let inputs: Vec<_> = paths.iter().map(|p| file(p, Some(1))).collect();
        let snap = build_directory_snapshot(&inputs).unwrap();
        assert_eq!(snap.folders[0].files.len(), MAX_FILES_PER_FOLDER);
        assert_eq!(snap.folders[0].file_count, Some(15));

        let paths: Vec<String> = (0..=MAX_FILES_PER_FOLDER)
            .map(|i| format!("d/f{i:02}.md"))
            .collect();
        let inputs: Vec<_> = paths.iter().map(|p| file(p, Some(1))).collect();
        assert_eq!(
            build_directory_snapshot(&inputs).unwrap_err(),
            RagDirectoryError::TooManyFiles { limit: 15 }
        );
    }

    #[test]
    fn root_files_count_toward_the_per_folder_bound() {
        let paths: Vec<String> = (0..=MAX_FILES_PER_FOLDER)
            .map(|i| format!("f{i:02}.md"))
            .collect();
        let inputs: Vec<_> = paths.iter().map(|p| file(p, None)).collect();
        assert_eq!(
            build_directory_snapshot(&inputs).unwrap_err(),
            RagDirectoryError::TooManyFiles { limit: 15 }
        );
    }

    // ---- serde + untrusted snapshot re-validation ----

    #[test]
    fn serializes_unknown_as_null_never_zero() {
        let snap = build_directory_snapshot(&[file("a/x.md", None)]).unwrap();
        let v = serde_json::to_value(&snap).unwrap();
        assert_eq!(
            v,
            json!({
                "folders": [{
                    "path": "a",
                    "files": [{"name": "x.md", "chunks": null}],
                    "file_count": 1,
                    "chunk_count": null
                }],
                "total_files": 1,
                "total_chunks": null
            })
        );
        let unknown = serde_json::to_value(RagDirectorySnapshot::unknown()).unwrap();
        assert_eq!(
            unknown,
            json!({"folders": [], "total_files": null, "total_chunks": null})
        );
    }

    #[test]
    fn json_round_trip_and_missing_counts_deserialize_as_unknown() {
        let snap =
            build_directory_snapshot(&[file("a/x.md", Some(3)), file("b/y.md", None)]).unwrap();
        let text = serde_json::to_string(&snap).unwrap();
        let back: RagDirectorySnapshot = serde_json::from_str(&text).unwrap();
        assert_eq!(back, snap);
        let sparse: RagDirectorySnapshot = serde_json::from_value(
            json!({"folders": [{"path": "a", "files": [{"name": "x.md"}]}]}),
        )
        .unwrap();
        assert_eq!(sparse.total_files, None);
        assert_eq!(sparse.folders[0].files[0].chunks, None);
        assert_eq!(sparse.folders[0].file_count, None);
        assert_eq!(sparse.folders[0].chunk_count, None);
    }

    #[test]
    fn unknown_json_fields_are_rejected() {
        let bad =
            json!({"folders": [], "total_files": null, "total_chunks": null, "root": "C:\\x"});
        assert!(serde_json::from_value::<RagDirectorySnapshot>(bad).is_err());
        let bad = json!({"name": "x.md", "chunks": 1, "abs_path": concat!("/Us", "ers/a/x.md")});
        assert!(serde_json::from_value::<RagFileEntry>(bad).is_err());
    }

    #[test]
    fn sanitized_is_idempotent_on_built_snapshots() {
        let snap = build_directory_snapshot(&[
            file("a/x.md", Some(3)),
            file("a/y.md", None),
            file("root.md", Some(1)),
            file("b/c/z.md", Some(8)),
        ])
        .unwrap();
        assert_eq!(snap.sanitized().unwrap(), snap);
        assert_eq!(
            RagDirectorySnapshot::unknown()
                .sanitized()
                .unwrap()
                .total_files,
            None
        );
    }

    #[test]
    fn sanitized_recomputes_forged_aggregates_and_ordering() {
        let forged = RagDirectorySnapshot {
            folders: vec![
                RagFolderEntry {
                    path: "small".into(),
                    files: vec![RagFileEntry {
                        name: "a.md".into(),
                        chunks: Some(1),
                    }],
                    file_count: Some(999),
                    chunk_count: Some(0),
                },
                RagFolderEntry {
                    path: "big".into(),
                    files: vec![RagFileEntry {
                        name: "b.md".into(),
                        chunks: Some(9),
                    }],
                    file_count: None,
                    chunk_count: None,
                },
            ],
            total_files: Some(0),
            total_chunks: Some(0),
        };
        let clean = forged.sanitized().unwrap();
        assert_eq!(clean.folders[0].path, "big");
        assert_eq!(clean.folders[0].chunk_count, Some(9));
        assert_eq!(clean.folders[1].file_count, Some(1));
        assert_eq!(clean.total_files, Some(2));
        assert_eq!(clean.total_chunks, Some(10));
    }

    #[test]
    fn sanitized_rejects_hostile_folder_paths_and_names() {
        let mk = |folder: &str, name: &str| RagDirectorySnapshot {
            folders: vec![RagFolderEntry {
                path: folder.into(),
                files: vec![RagFileEntry {
                    name: name.into(),
                    chunks: Some(1),
                }],
                file_count: None,
                chunk_count: None,
            }],
            total_files: None,
            total_chunks: None,
        };
        let cases = [
            (concat!("C:\\Us", "ers\\a"), "x.md", RagPathError::Absolute),
            (concat!("/Us", "ers/a"), "x.md", RagPathError::Absolute),
            ("..", "x.md", RagPathError::Traversal),
            (".git", "config", RagPathError::Hidden),
            ("docs", ".env", RagPathError::Hidden),
            (
                "docs",
                concat!("AKIA", "IOSFODNN7EXAMPLE"),
                RagPathError::Secret,
            ),
            ("docs", "sub/x.md", RagPathError::InvalidComponent),
            ("docs", "sub\\x.md", RagPathError::InvalidComponent),
            ("docs", "../x.md", RagPathError::InvalidComponent),
        ];
        for (folder, name, want) in cases {
            match mk(folder, name).sanitized().unwrap_err() {
                RagDirectoryError::InvalidPath { reason, .. } => {
                    assert_eq!(reason, want, "{folder}/{name}")
                }
                other => panic!("{folder}/{name}: {other:?}"),
            }
        }
        // The root marker is accepted only as exactly ".".
        assert!(mk(".", "x.md").sanitized().is_ok());
        assert!(mk("./", "x.md").sanitized().is_err());
        assert_eq!(
            sanitize_relative_path("a/.//.").as_deref(),
            Ok("a"),
            "dot components collapse"
        );
    }

    #[test]
    fn sanitized_enforces_bounds_on_forged_snapshots() {
        let files: Vec<RagFileEntry> = (0..=MAX_FILES_PER_FOLDER)
            .map(|i| RagFileEntry {
                name: format!("f{i}.md"),
                chunks: None,
            })
            .collect();
        let too_many_files = RagDirectorySnapshot {
            folders: vec![RagFolderEntry {
                path: "d".into(),
                files,
                file_count: None,
                chunk_count: None,
            }],
            ..Default::default()
        };
        assert_eq!(
            too_many_files.sanitized().unwrap_err(),
            RagDirectoryError::TooManyFiles { limit: 15 }
        );
        let folders: Vec<RagFolderEntry> = (0..=MAX_FOLDERS)
            .map(|i| RagFolderEntry {
                path: format!("d{i}"),
                files: vec![RagFileEntry {
                    name: "f.md".into(),
                    chunks: None,
                }],
                file_count: None,
                chunk_count: None,
            })
            .collect();
        let too_many_folders = RagDirectorySnapshot {
            folders,
            ..Default::default()
        };
        assert_eq!(
            too_many_folders.sanitized().unwrap_err(),
            RagDirectoryError::TooManyFolders { limit: 25 }
        );
    }

    #[test]
    fn sanitized_preserves_unknown_for_empty_folders_with_unknown_totals() {
        let unknown = RagDirectorySnapshot::unknown().sanitized().unwrap();
        assert_eq!(unknown, RagDirectorySnapshot::unknown());
        assert_eq!(unknown.total_files, None);
        assert_eq!(unknown.total_chunks, None);
        // A known-empty snapshot (explicit zero totals) is rebuilt as known-empty.
        let known = RagDirectorySnapshot {
            folders: Vec::new(),
            total_files: Some(0),
            total_chunks: Some(0),
        };
        let clean = known.sanitized().unwrap();
        assert_eq!(clean.total_files, Some(0));
        assert_eq!(clean.total_chunks, Some(0));
    }

    #[test]
    fn sanitized_rejects_empty_dot_and_dotdot_file_names() {
        for name in ["", ".", ".."] {
            for folder in [".", "docs"] {
                let snap = RagDirectorySnapshot {
                    folders: vec![RagFolderEntry {
                        path: folder.into(),
                        files: vec![RagFileEntry {
                            name: name.into(),
                            chunks: Some(1),
                        }],
                        file_count: None,
                        chunk_count: None,
                    }],
                    ..Default::default()
                };
                assert_eq!(
                    snap.sanitized().unwrap_err(),
                    RagDirectoryError::InvalidPath {
                        index: 0,
                        reason: RagPathError::InvalidComponent
                    },
                    "{folder}/{name:?}"
                );
            }
        }
    }

    #[test]
    fn sanitized_enforces_folder_limit_before_discarding_empty_folders() {
        let folders: Vec<RagFolderEntry> = (0..=MAX_FOLDERS)
            .map(|i| RagFolderEntry {
                path: format!("d{i}"),
                files: if i == 0 {
                    vec![RagFileEntry {
                        name: "f.md".into(),
                        chunks: Some(1),
                    }]
                } else {
                    Vec::new()
                },
                file_count: None,
                chunk_count: None,
            })
            .collect();
        let snap = RagDirectorySnapshot {
            folders,
            ..Default::default()
        };
        assert_eq!(
            snap.sanitized().unwrap_err(),
            RagDirectoryError::TooManyFolders { limit: 25 }
        );
    }

    #[test]
    fn sanitize_relative_path_is_idempotent_on_accepted_output() {
        for p in ["./a//./b.md", "a\\b.md", "./docs/x y.md", "readme.md"] {
            let once = sanitize_relative_path(p).unwrap();
            assert_eq!(sanitize_relative_path(&once).as_deref(), Ok(once.as_str()));
        }
    }

    #[test]
    fn sanitized_rejects_duplicate_folder_entries() {
        let dup = RagFolderEntry {
            path: "d".into(),
            files: vec![RagFileEntry {
                name: "f.md".into(),
                chunks: Some(1),
            }],
            file_count: None,
            chunk_count: None,
        };
        let snap = RagDirectorySnapshot {
            folders: vec![dup.clone(), dup],
            ..Default::default()
        };
        assert!(matches!(
            snap.sanitized().unwrap_err(),
            RagDirectoryError::DuplicatePath { .. }
        ));
    }

    #[test]
    fn errors_implement_display_and_error() {
        let e: Box<dyn std::error::Error> = Box::new(RagDirectoryError::InvalidPath {
            index: 3,
            reason: RagPathError::Hidden,
        });
        assert_eq!(e.to_string(), "entry 3: hidden (dot) path component");
        assert_eq!(
            RagDirectoryError::TooManyFolders { limit: 25 }.to_string(),
            "more than 25 folders"
        );
        assert_eq!(
            RagPathError::Secret.to_string(),
            "credential-like text in path"
        );
    }
}
