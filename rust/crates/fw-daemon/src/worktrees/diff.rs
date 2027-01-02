//! Bounded status and patch output, review metadata and diff caching.

use super::git::{
    collect_filter_drivers, git_command, git_command_with_dirs, git_timed_out,
    neutralize_filter_drivers, run_git_bounded_with_timeout,
};
use super::redaction::{redact_multiline, redact_output_bytes, sanitized_stderr_bounded};
use super::validation::validate_existing_safe_dir;
#[cfg(test)]
use super::{BEFORE_DIFF_PHASE_HOOK, STAT_BYTES_OVERRIDE};
use super::{
    DEFAULT_DIFF_MAX_BYTES, DEFAULT_GIT_TIMEOUT, DIFF_CACHE_MAX_ENTRIES, DIFF_CACHE_TTL,
    MAX_DIFF_MAX_BYTES, MAX_STAT_BYTES, MAX_STATUS_BYTES, MAX_STDERR_BYTES,
    REDACTION_READ_MARGIN_BYTES, WorktreeDiff, WorktreeError,
};
use crate::{storage::is_reparse_or_symlink, subprocess_runner::truncate_utf8_str};
use fw_core::diff_helpers::quote_git_patch_path;
use std::{
    collections::{BTreeSet, HashMap},
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

fn push_octal(out: &mut String, bytes: &[u8]) {
    for byte in bytes {
        write!(out, "\\{byte:03o}").expect("writing to a String cannot fail");
    }
}

/// Only escape paths in diffstat and file headers, after redaction. In a hunk
/// literal backslashes are content, so octal escapes could hide a real edit.
pub(super) fn escape_diff_bytes(bytes: &[u8], redacted: String) -> String {
    if !redacted.contains(char::REPLACEMENT_CHARACTER) {
        return redacted;
    }
    let mut text = String::with_capacity(redacted.len());
    let raw = bytes.split_inclusive(|&b| b == b'\n');
    let mut in_hunk = false;
    for (line, original) in redacted.split_inclusive('\n').zip(raw) {
        // Hunk lines can themselves start with --- or +++. Only a new file
        // header at column zero returns us to Git's pathname fields.
        if original.starts_with(b"@@") {
            in_hunk = true;
        } else if is_patch_header_line(original) {
            in_hunk = false;
        }
        if !in_hunk
            && line.contains(char::REPLACEMENT_CHARACTER)
            && String::from_utf8_lossy(original) == line
        {
            for chunk in original.utf8_chunks() {
                text.push_str(chunk.valid());
                push_octal(&mut text, chunk.invalid());
            }
        } else {
            text.push_str(line);
        }
    }
    text
}

fn redact_diff(bytes: &[u8], truncated: bool) -> String {
    escape_diff_bytes(bytes, redact_output_bytes(bytes, truncated))
}

fn max_stat_bytes() -> usize {
    #[cfg(test)]
    if let Some(cap) = STAT_BYTES_OVERRIDE.with(std::cell::Cell::get) {
        return cap;
    }
    MAX_STAT_BYTES
}

fn is_patch_header_line(line: &[u8]) -> bool {
    line.starts_with(b"diff --git ")
        || line.starts_with(b"diff --cc ")
        || line.starts_with(b"diff --combined ")
        || line.starts_with(b"* Unmerged path ")
}

/// Split `git diff --patch-with-stat` output into `(stat_bytes, patch_bytes, found_patch)`.
///
/// Git prints the `--stat` block first (every line prefixed with a leading space), then a blank
/// separator line (`\n`), then the patch starting at column 0 (`diff --git ...`, or combined /
/// unmerged headers). Scanning raw bytes at line boundaries is immune to multibyte UTF-8
/// filenames and binary patch payloads.
pub(super) fn split_patch_with_stat(stdout: &[u8]) -> (&[u8], &[u8], bool) {
    let mut offset = 0;
    while offset < stdout.len() {
        let rest = &stdout[offset..];
        if is_patch_header_line(rest) {
            let prefix = &stdout[..offset];
            let stat = if prefix.ends_with(b"\n\n") || prefix == b"\n" {
                &prefix[..prefix.len() - 1]
            } else {
                prefix
            };
            return (stat, rest, true);
        }
        match rest.iter().position(|&b| b == b'\n') {
            Some(nl) => offset += nl + 1,
            None => break,
        }
    }
    (stdout, b"", false)
}

pub(super) struct ProcessedDiffOutput {
    pub(super) diff_stat: String,
    pub(super) stat_truncated: bool,
    pub(super) diff: String,
    pub(super) truncated: bool,
    /// True when the combined read stream hit its byte cap AND an oversized stat consumed
    /// budget that belongs to the patch (or prevented reaching the patch header at all).
    pub(super) patch_budget_starved: bool,
}

pub(super) fn process_combined_diff_output(
    stdout: &[u8],
    stdout_truncated: bool,
    max_stat: usize,
    max_patch: usize,
) -> ProcessedDiffOutput {
    let (raw_stat, raw_patch, found_patch) = split_patch_with_stat(stdout);

    let stat_stream_truncated = !found_patch && stdout_truncated;
    let stat_read_cap = max_stat.saturating_add(REDACTION_READ_MARGIN_BYTES);
    let (stat_slice, stat_slice_truncated) = if raw_stat.len() > stat_read_cap {
        (&raw_stat[..stat_read_cap], true)
    } else {
        (raw_stat, stat_stream_truncated)
    };
    let redacted_stat = redact_diff(stat_slice, stat_slice_truncated);
    let stat_truncated = stat_slice_truncated || redacted_stat.len() > max_stat;
    let diff_stat = truncate_utf8_str(&redacted_stat, max_stat).to_owned();

    let patch_stream_truncated = stdout_truncated;
    let redacted_diff = redact_diff(raw_patch, patch_stream_truncated);
    let truncated = patch_stream_truncated || redacted_diff.len() > max_patch;
    let diff = truncate_utf8_str(&redacted_diff, max_patch).to_owned();
    let patch_budget_starved = stdout_truncated && (!found_patch || raw_stat.len() > max_stat);

    ProcessedDiffOutput {
        diff_stat,
        stat_truncated,
        diff,
        truncated,
        patch_budget_starved,
    }
}

/// Porcelain -z paths are unquoted. Escape literal backslashes separately
/// from invalid bytes so a literal `\377` cannot impersonate a raw 0xff.
fn push_status_path(status: &mut String, path: &[u8]) {
    // Escapes such as \t and \377 can erase a word boundary before a URL,
    // key or token. Check the unescaped path with the full output redactor.
    if path.iter().any(u8::is_ascii_control) || str::from_utf8(path).is_err() {
        let raw = String::from_utf8_lossy(path);
        if redact_multiline(&raw) != raw {
            status.push_str(fw_core::secrets::REDACTED);
            return;
        }
    }
    let start = status.len();
    let mut quote = false;
    for chunk in path.utf8_chunks() {
        let part = quote_git_patch_path(chunk.valid());
        if let Some(inner) = part.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            quote = true;
            status.push_str(inner);
        } else {
            // A leading or trailing arrow can borrow a space from the separator.
            quote |= part.split(' ').any(|word| word == "->");
            status.push_str(&part);
        }
        quote |= !chunk.invalid().is_empty();
        push_octal(status, chunk.invalid());
    }
    if quote {
        status.insert(start, '"');
        status.push('"');
    }
}

/// Keep the line-oriented status API. Porcelain v1 -z sends the destination first
/// and a separate source for moves/copies. Never display half a record.
pub(super) fn process_status_output(stdout: &[u8], mut truncated: bool) -> (String, bool) {
    let mut records = stdout
        .split_inclusive(|&b| b == 0)
        .map(|s| s.strip_suffix(b"\0"));
    let mut status = String::with_capacity(stdout.len());
    while let Some(record) = records.next() {
        let Some([x, y, b' ', path @ ..]) = record else {
            truncated = true;
            break;
        };
        if path.is_empty() || !x.is_ascii() || !y.is_ascii() {
            truncated = true;
            break;
        }
        let source = if [*x, *y].iter().any(|b| matches!(b, b'R' | b'C')) {
            let Some(from) = records.next().flatten().filter(|p| !p.is_empty()) else {
                truncated = true;
                break;
            };
            Some(from)
        } else {
            None
        };
        status.push(char::from(*x));
        status.push(char::from(*y));
        status.push(' ');
        if let Some(from) = source {
            push_status_path(&mut status, from);
            status.push_str(" -> ");
        }
        push_status_path(&mut status, path);
        status.push('\n');
    }
    let mut status = redact_multiline(&status);
    // Escaping control characters and rendering rename arrows can expand the input.
    if status.len() > MAX_STATUS_BYTES {
        let end = status.as_bytes()[..MAX_STATUS_BYTES]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        status.truncate(end);
        truncated = true;
    }
    (status, truncated)
}

pub(super) fn run_worktree_diff_commands<F>(
    make_cmd: F,
    cap: usize,
    remaining: impl Fn() -> Result<Duration, WorktreeError>,
) -> Result<WorktreeDiff, WorktreeError>
where
    F: Fn() -> Command,
{
    let phase_timeout = || {
        remaining()?;
        #[cfg(test)]
        BEFORE_DIFF_PHASE_HOOK.with(|slot| {
            if let Some(hook) = slot.borrow_mut().as_mut() {
                hook();
            }
        });
        remaining()
    };

    // Status and diff stat-compare files and may run clean filters; disable every driver
    // visible from this worktree's context (which includes the owning repository's config).
    let mut drivers = BTreeSet::new();
    let filter_timeout = phase_timeout()?;
    collect_filter_drivers(make_cmd(), &mut drivers, filter_timeout)?;
    let run_phase = |args: &[&str], cap| {
        let timeout = phase_timeout()?;
        let mut cmd = make_cmd();
        neutralize_filter_drivers(&mut cmd, &drivers);
        cmd.args(args);
        let out = run_git_bounded_with_timeout(cmd, cap, MAX_STDERR_BYTES, timeout)?;
        if !out.status.success() {
            return Err(WorktreeError::GitFailed {
                code: out.status.code(),
                message: sanitized_stderr_bounded(&out.stderr, out.stderr_truncated),
            });
        }
        Ok(out)
    };
    let status_out = run_phase(
        &[
            "-c",
            "core.quotepath=false",
            "status",
            "--porcelain=v1",
            "-z",
            "--ignore-submodules=all",
            "--",
        ],
        MAX_STATUS_BYTES,
    )?;

    let max_stat = max_stat_bytes();
    let combined_read_cap = max_stat
        .saturating_add(1)
        .saturating_add(cap)
        .saturating_add(REDACTION_READ_MARGIN_BYTES);
    let diff_out = run_phase(&[
        "-c",
        "core.quotepath=false",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--ignore-submodules=all",
        "--patch-with-stat",
        "--",
    ], combined_read_cap)?;

    let (status, status_truncated) =
        process_status_output(&status_out.stdout, status_out.stdout_truncated);
    let mut processed =
        process_combined_diff_output(&diff_out.stdout, diff_out.stdout_truncated, max_stat, cap);

    if processed.patch_budget_starved {
        let patch_read_cap = cap.saturating_add(REDACTION_READ_MARGIN_BYTES);
        let patch_out = run_phase(&[
            "-c",
            "core.quotepath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            "--",
        ], patch_read_cap)?;
        let redacted_diff = redact_diff(&patch_out.stdout, patch_out.stdout_truncated);
        processed.truncated = patch_out.stdout_truncated || redacted_diff.len() > cap;
        processed.diff = truncate_utf8_str(&redacted_diff, cap).to_owned();
    }

    Ok(WorktreeDiff {
        status,
        status_truncated,
        diff_stat: processed.diff_stat,
        stat_truncated: processed.stat_truncated,
        diff: processed.diff,
        truncated: processed.truncated,
        max_bytes: cap,
    })
}

/// Compute status, diffstat, and bounded patch via pure-Rust `gix`, falling back to
/// the isolated, filter-neutralized `git` subprocess path on unsupported edge cases.
pub(super) fn worktree_diff_verified(
    git_dir: Option<&Path>,
    worktree_path: &Path,
    cap: usize,
    remaining: impl Fn() -> Result<Duration, WorktreeError>,
) -> Result<WorktreeDiff, WorktreeError> {
    let repo = match git_dir {
        Some(dir) => fw_core::git_read::Repository::from_git_dir_with_worktree(dir, worktree_path),
        None => fw_core::git_read::Repository::open_porcelain(worktree_path),
    };
    worktree_diff_with_repo(repo, git_dir, worktree_path, cap, remaining)
}

fn worktree_diff_with_repo(
    repo: Option<fw_core::git_read::Repository>,
    git_dir: Option<&Path>,
    worktree_path: &Path,
    cap: usize,
    remaining: impl Fn() -> Result<Duration, WorktreeError>,
) -> Result<WorktreeDiff, WorktreeError> {
    remaining()?;
    #[cfg(test)]
    BEFORE_DIFF_PHASE_HOOK.with(|slot| {
        if let Some(hook) = slot.borrow_mut().as_mut() {
            hook();
        }
    });
    let budget = remaining()?;
    let deadline = Instant::now() + budget;
    let max_stat = max_stat_bytes();
    let stat_read_cap = max_stat.saturating_add(REDACTION_READ_MARGIN_BYTES);
    let patch_read_cap = cap.saturating_add(REDACTION_READ_MARGIN_BYTES);

    if let Some(raw) = repo.and_then(|r| {
        r.worktree_status_and_diff(MAX_STATUS_BYTES, stat_read_cap, patch_read_cap, deadline)
    }) {
        remaining()?;
        let (status, status_truncated) = process_status_output(&raw.status_z, raw.status_truncated);
        let redacted_stat = redact_diff(&raw.stat, raw.stat_truncated);
        let stat_truncated = raw.stat_truncated || redacted_stat.len() > max_stat;
        let diff_stat = truncate_utf8_str(&redacted_stat, max_stat).to_owned();
        let redacted_diff = redact_diff(&raw.patch, raw.patch_truncated);
        let truncated = raw.patch_truncated || redacted_diff.len() > cap;
        let diff = truncate_utf8_str(&redacted_diff, cap).to_owned();
        return Ok(WorktreeDiff {
            status,
            status_truncated,
            diff_stat,
            stat_truncated,
            diff,
            truncated,
            max_bytes: cap,
        });
    }
    if Instant::now() >= deadline {
        return Err(git_timed_out(budget));
    }
    match git_dir {
        Some(dir) => {
            run_worktree_diff_commands(|| git_command_with_dirs(dir, worktree_path), cap, remaining)
        }
        None => run_worktree_diff_commands(|| git_command(worktree_path), cap, remaining),
    }
}

/// Inspect a Git worktree read-only (`git status --porcelain=v1 -z` and a single bounded,
/// UTF-8 char-boundary safe, secret-redacted `git diff --patch-with-stat`).
pub fn worktree_diff(
    worktree_path: &Path,
    max_bytes: Option<usize>,
) -> Result<WorktreeDiff, WorktreeError> {
    let cap = max_bytes.unwrap_or(DEFAULT_DIFF_MAX_BYTES);
    if cap == 0 || cap > MAX_DIFF_MAX_BYTES {
        return Err(WorktreeError::InvalidInput(format!(
            "max_bytes must be in 1..={MAX_DIFF_MAX_BYTES}"
        )));
    }

    let canonical_wt = validate_existing_safe_dir(worktree_path, "worktree_path")?;
    // `open_porcelain` validates repo root, non-bare layout, and canonical git/common dirs once.
    let repo = fw_core::git_read::Repository::open_porcelain(&canonical_wt);
    if repo.is_none() {
        super::git::verify_repo_root(&canonical_wt, DEFAULT_GIT_TIMEOUT)?;
    }
    worktree_diff_with_repo(repo, None, &canonical_wt, cap, || Ok(DEFAULT_GIT_TIMEOUT))
}

pub(crate) use crate::ports::review_diff::ReviewDiff;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ReviewMetadata {
    pub(super) binary_contents_unreviewed: bool,
    pub(super) submodule_contents_unreviewed: bool,
    pub(super) incomplete: bool,
}

/// Validate Git's per-path raw and numstat records emitted together by `diff --raw --numstat -z`.
/// Git emits all raw records first, then numstat records in the same order.
pub(super) fn parse_review_metadata(bytes: &[u8], truncated: bool) -> ReviewMetadata {
    let incomplete = || ReviewMetadata {
        binary_contents_unreviewed: false,
        submodule_contents_unreviewed: false,
        incomplete: true,
    };
    if truncated {
        return incomplete();
    }
    if bytes.is_empty() {
        return ReviewMetadata {
            binary_contents_unreviewed: false,
            submodule_contents_unreviewed: false,
            incomplete: false,
        };
    }
    if bytes.last() != Some(&0) {
        return incomplete();
    }
    let mut records = bytes[..bytes.len() - 1].split(|b| *b == 0).peekable();
    let mut raw_entries = Vec::new();
    let mut submodule = false;
    while let Some(header) = records.next_if(|record| record.starts_with(b":")) {
        let Some(raw_path) = records.next().filter(|path| !path.is_empty()) else {
            return incomplete();
        };
        let fields: Vec<&[u8]> = header.split(|b| *b == b' ').collect();
        if fields.len() != 5
            || fields[0].len() != 7
            || fields[0][0] != b':'
            || !fields[0][1..].iter().all(|b| (b'0'..=b'7').contains(b))
            || fields[1].len() != 6
            || !fields[1].iter().all(|b| (b'0'..=b'7').contains(b))
            || fields[2].len() != fields[3].len()
            || !matches!(fields[2].len(), 40 | 64)
            || !fields[2]
                .iter()
                .chain(fields[3])
                .all(|b| b.is_ascii_hexdigit())
        {
            return incomplete();
        }
        let destination = match fields[4] {
            b"A" | b"M" | b"D" | b"T" | b"U" | b"X" | b"B" => None,
            [b'R' | b'C', b'0', b'0'..=b'9', b'0'..=b'9'] | b"R100" | b"C100" => {
                let Some(path) = records.next().filter(|path| !path.is_empty()) else {
                    return incomplete();
                };
                Some(path)
            }
            _ => return incomplete(),
        };
        submodule |= &fields[0][1..] == b"160000" || fields[1] == b"160000";
        raw_entries.push((raw_path, destination));
    }
    let mut binary = false;
    for (raw_path, destination) in raw_entries {
        let Some(stat) = records.next() else {
            return incomplete();
        };
        let mut parts = stat.splitn(3, |b| *b == b'\t');
        let (Some(added), Some(deleted), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            return incomplete();
        };
        if added == b"-" && deleted == b"-" {
            binary = true;
        } else if added.is_empty()
            || deleted.is_empty()
            || !added.iter().chain(deleted).all(u8::is_ascii_digit)
        {
            return incomplete();
        }
        // A rename/copy has an empty third field, then two NUL-terminated paths.
        if let Some(dest) = destination {
            if !path.is_empty() || records.next() != Some(raw_path) || records.next() != Some(dest)
            {
                return incomplete();
            }
        } else if path != raw_path {
            return incomplete();
        }
    }
    if records.next().is_some() {
        return incomplete();
    }
    ReviewMetadata {
        binary_contents_unreviewed: binary,
        submodule_contents_unreviewed: submodule,
        incomplete: false,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct DiffMetadata {
    head: (SystemTime, u64),
    index: (SystemTime, u64),
}

impl DiffMetadata {
    pub(super) fn read(git_dir: &Path) -> Option<Self> {
        let stat = |name| {
            let metadata = fs::symlink_metadata(git_dir.join(name)).ok()?;
            if !metadata.is_file() || is_reparse_or_symlink(&metadata) {
                return None;
            }
            Some((metadata.modified().ok()?, metadata.len()))
        };
        Some(Self {
            head: stat("HEAD")?,
            index: stat("index")?,
        })
    }
}

#[derive(Debug)]
pub(super) struct CachedDiff {
    pub(super) git_dir: PathBuf,
    pub(super) resolved_head: String,
    pub(super) metadata: DiffMetadata,
    pub(super) started: Instant,
    pub(super) snapshot: WorktreeDiff,
}

#[derive(Debug, Default)]
pub(super) struct DiffCache {
    pub(super) entries: HashMap<PathBuf, CachedDiff>,
    revision: u64,
    mutations: usize,
}

impl DiffCache {
    pub(super) fn revision(&self) -> Option<u64> {
        (self.mutations == 0).then_some(self.revision)
    }

    pub(super) fn insert(&mut self, path: PathBuf, entry: CachedDiff) {
        if self
            .entries
            .get(&path)
            .is_some_and(|cached| cached.started > entry.started)
        {
            return;
        }
        self.entries
            .retain(|_, cached| cached.started.elapsed() < DIFF_CACHE_TTL);
        if self.entries.len() >= DIFF_CACHE_MAX_ENTRIES
            && !self.entries.contains_key(&path)
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, cached)| cached.started)
                .map(|(path, _)| path.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(path, entry);
    }
}

pub(super) struct DiffCacheMutation<'a>(&'a Mutex<DiffCache>);

impl<'a> DiffCacheMutation<'a> {
    pub(super) fn begin(cache: &'a Mutex<DiffCache>) -> Self {
        let mut state = cache.lock().expect("diff cache poisoned");
        state.entries.clear();
        state.revision = state.revision.wrapping_add(1);
        state.mutations += 1;
        Self(cache)
    }
}

impl Drop for DiffCacheMutation<'_> {
    fn drop(&mut self) {
        self.0.lock().expect("diff cache poisoned").mutations -= 1;
    }
}
