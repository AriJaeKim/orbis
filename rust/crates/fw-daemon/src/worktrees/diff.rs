//! Bounded status and patch output, review metadata and diff caching.

use super::git::{
    collect_filter_drivers, git_command, neutralize_filter_drivers, run_git_bounded_with_timeout,
};
use super::redaction::{redact_output_bytes, sanitized_stderr_bounded};
use super::validation::validate_existing_safe_dir;
#[cfg(test)]
use super::{BEFORE_DIFF_PHASE_HOOK, STAT_BYTES_OVERRIDE};
use super::{
    DEFAULT_DIFF_MAX_BYTES, DEFAULT_GIT_TIMEOUT, DIFF_CACHE_MAX_ENTRIES, DIFF_CACHE_TTL,
    MAX_DIFF_MAX_BYTES, MAX_STAT_BYTES, MAX_STATUS_BYTES, MAX_STDERR_BYTES,
    REDACTION_READ_MARGIN_BYTES, WorktreeDiff, WorktreeError,
};
use crate::{storage::is_reparse_or_symlink, subprocess_runner::truncate_utf8_str};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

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
    let redacted_stat = redact_output_bytes(stat_slice, stat_slice_truncated);
    let stat_truncated = stat_slice_truncated || redacted_stat.len() > max_stat;
    let diff_stat = truncate_utf8_str(&redacted_stat, max_stat).to_owned();

    let patch_stream_truncated = stdout_truncated;
    let redacted_diff = redact_output_bytes(raw_patch, patch_stream_truncated);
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

pub(super) fn run_worktree_diff_commands<F>(
    make_cmd: F,
    cap: usize,
    remaining: impl Fn() -> Result<Duration, WorktreeError>,
) -> Result<WorktreeDiff, WorktreeError>
where
    F: Fn() -> Command,
{
    let run_phase =
        |cmd: Command, stdout_cap, remaining: &dyn Fn() -> Result<Duration, WorktreeError>| {
            remaining()?;
            #[cfg(test)]
            BEFORE_DIFF_PHASE_HOOK.with(|slot| {
                if let Some(hook) = slot.borrow_mut().as_mut() {
                    hook();
                }
            });
            run_git_bounded_with_timeout(cmd, stdout_cap, MAX_STDERR_BYTES, remaining()?)
        };
    let mut check_cmd = make_cmd();
    check_cmd.args(["rev-parse", "--is-inside-work-tree"]);
    let check_out = run_phase(check_cmd, 64, &remaining)?;
    if !check_out.status.success() || String::from_utf8_lossy(&check_out.stdout).trim() != "true" {
        return Err(WorktreeError::InvalidInput(
            "worktree_path is not a git worktree".into(),
        ));
    }

    // Status and diff stat-compare files and may run clean filters; disable every driver
    // visible from this worktree's context (which includes the owning repository's config).
    let mut drivers = BTreeSet::new();
    remaining()?;
    #[cfg(test)]
    BEFORE_DIFF_PHASE_HOOK.with(|slot| {
        if let Some(hook) = slot.borrow_mut().as_mut() {
            hook();
        }
    });
    let filter_timeout = remaining()?;
    collect_filter_drivers(make_cmd(), &mut drivers, filter_timeout)?;
    let filtered_cmd = || {
        let mut cmd = make_cmd();
        neutralize_filter_drivers(&mut cmd, &drivers);
        cmd
    };

    let mut status_cmd = filtered_cmd();
    status_cmd.args(["status", "--porcelain=v1", "--ignore-submodules=all", "--"]);
    let status_out = run_phase(status_cmd, MAX_STATUS_BYTES, &remaining)?;
    if !status_out.status.success() {
        return Err(WorktreeError::GitFailed {
            code: status_out.status.code(),
            message: sanitized_stderr_bounded(&status_out.stderr, status_out.stderr_truncated),
        });
    }

    let max_stat = max_stat_bytes();
    let combined_read_cap = max_stat
        .saturating_add(1)
        .saturating_add(cap)
        .saturating_add(REDACTION_READ_MARGIN_BYTES);
    let mut diff_cmd = filtered_cmd();
    diff_cmd.args([
        "-c",
        "core.quotepath=false",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--ignore-submodules=all",
        "--patch-with-stat",
        "--",
    ]);
    let diff_out = run_phase(diff_cmd, combined_read_cap, &remaining)?;
    if !diff_out.status.success() {
        return Err(WorktreeError::GitFailed {
            code: diff_out.status.code(),
            message: sanitized_stderr_bounded(&diff_out.stderr, diff_out.stderr_truncated),
        });
    }

    let status_text = redact_output_bytes(&status_out.stdout, status_out.stdout_truncated);
    let mut processed =
        process_combined_diff_output(&diff_out.stdout, diff_out.stdout_truncated, max_stat, cap);

    if processed.patch_budget_starved {
        let patch_read_cap = cap.saturating_add(REDACTION_READ_MARGIN_BYTES);
        let mut patch_cmd = filtered_cmd();
        patch_cmd.args([
            "-c",
            "core.quotepath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            "--",
        ]);
        let patch_out = run_phase(patch_cmd, patch_read_cap, &remaining)?;
        if !patch_out.status.success() {
            return Err(WorktreeError::GitFailed {
                code: patch_out.status.code(),
                message: sanitized_stderr_bounded(&patch_out.stderr, patch_out.stderr_truncated),
            });
        }
        let redacted_diff = redact_output_bytes(&patch_out.stdout, patch_out.stdout_truncated);
        processed.truncated = patch_out.stdout_truncated || redacted_diff.len() > cap;
        processed.diff = truncate_utf8_str(&redacted_diff, cap).to_owned();
    }

    Ok(WorktreeDiff {
        status: status_text,
        status_truncated: status_out.stdout_truncated,
        diff_stat: processed.diff_stat,
        stat_truncated: processed.stat_truncated,
        diff: processed.diff,
        truncated: processed.truncated,
        max_bytes: cap,
    })
}

/// Inspect a Git worktree read-only (`git status --porcelain=v1` and a single bounded,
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
    run_worktree_diff_commands(
        || git_command(&canonical_wt),
        cap,
        || Ok(DEFAULT_GIT_TIMEOUT),
    )
}

pub(crate) struct ReviewDiff {
    pub(crate) repo_id: String,
    pub(crate) base_sha: String,
    pub(crate) head_sha: String,
    pub(crate) packet: String,
    pub(crate) binary_contents_unreviewed: bool,
    pub(crate) submodule_contents_unreviewed: bool,
    pub(crate) coverage_metadata_incomplete: bool,
    pub(crate) truncated: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ReviewMetadata {
    pub(super) binary_contents_unreviewed: bool,
    pub(super) submodule_contents_unreviewed: bool,
    pub(super) incomplete: bool,
}

/// Validate Git's per-path raw and numstat records emitted together by `diff --raw --numstat -z`.
/// With `--no-renames`, each raw header/path pair is followed by its numstat/path pair.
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
    let records: Vec<&[u8]> = bytes[..bytes.len() - 1].split(|b| *b == 0).collect();
    let mut i = 0;
    let mut raw_entries = Vec::new();
    while i < records.len() && records[i].starts_with(b":") {
        let header = records[i];
        i += 1;
        let Some(raw_path) = records.get(i).copied().filter(|path| !path.is_empty()) else {
            return incomplete();
        };
        i += 1;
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
            || fields[4].len() != 1
            || !matches!(fields[4][0], b'A' | b'M' | b'D' | b'T' | b'U' | b'X' | b'B')
        {
            return incomplete();
        }
        raw_entries.push((raw_path, fields[0][1..].to_vec(), fields[1].to_vec()));
    }
    if i == 0 {
        return incomplete();
    }
    let mut binary = false;
    let mut submodule = false;
    for (raw_path, old_mode, new_mode) in raw_entries {
        let Some(stat) = records.get(i).copied() else {
            return incomplete();
        };
        i += 1;
        let stat_parts: Vec<&[u8]> = stat.split(|b| *b == b'\t').collect();
        if stat_parts.len() != 3 || stat_parts[0].is_empty() || stat_parts[1].is_empty() {
            return incomplete();
        }
        let stat_path = if stat_parts[2].is_empty() {
            let Some(path) = records.get(i) else {
                return incomplete();
            };
            i += 1;
            *path
        } else {
            stat_parts[2]
        };
        if stat_path != raw_path
            || !stat_parts[0]
                .iter()
                .all(|b| b.is_ascii_digit() || *b == b'-')
            || !stat_parts[1]
                .iter()
                .all(|b| b.is_ascii_digit() || *b == b'-')
            || (stat_parts[0] == b"-") != (stat_parts[1] == b"-")
        {
            return incomplete();
        }
        binary |= stat_parts[0] == b"-";
        submodule |= old_mode == b"160000" || new_mode == b"160000";
    }
    if i != records.len() {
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
