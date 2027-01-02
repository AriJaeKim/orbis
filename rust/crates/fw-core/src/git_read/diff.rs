//! Pure-Rust worktree status, diffstat, and unified patch computation backed by `gix`.
//! Unsupported repository configurations, attributes, layouts, or oversized blobs return
//! `None` so callers fail over to the bounded, filter-neutralized `git` subprocess runner.

use super::{
    Repository,
    diff_format::{
        StatRow, format_git_diffstat, serialize_status_z, truncate_at_limit, write_binary_patch,
        write_text_patch,
    },
};
use crate::storage::VerifiedDir;
use gix::{
    bstr::{BStr, BString, ByteSlice},
    diff::{
        blob::{Algorithm, InternedInput},
        index::{Action, ChangeRef},
    },
    index::entry::{Flags, Mode, Stage},
    objs::Kind,
    status::{
        index_worktree::{Item, iter::Summary},
        plumbing::index_as_worktree::{Change, EntryStatus},
        tree_index::TrackRenames,
    },
    worktree::stack::state::{attributes::Source as AttrSource, ignore::Source as IgnoreSource},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

pub(super) type TrackedStatusMap = BTreeMap<BString, (u8, u8, Option<BString>)>;
pub(super) type UnstagedDiffMap = BTreeMap<BString, (usize, Summary)>;

/// Upper bound on a single blob loaded into daemon memory for in-process diffing (16 MiB).
const MAX_IN_PROCESS_DIFF_BLOB_BYTES: u64 = 16 * 1024 * 1024;
/// Git's `FIRST_FEW_BYTES` NUL-byte sniffing window for binary classification.
const BINARY_SNIFF_BYTES: usize = 8_000;
/// Minimum automatic object ID abbreviation length.
const MIN_AUTO_ABBREV_LEN: usize = 7;
/// Minimum explicit `core.abbrev` length supported by Git.
const MIN_EXPLICIT_ABBREV_LEN: usize = 4;
/// Default unified diff context lines.
const DEFAULT_CONTEXT_LINES: u32 = 3;

/// Raw, unredacted bytes matching `git status --porcelain=v1 -z` and `git diff --patch-with-stat`.
pub struct RawWorktreeDiff {
    pub status_z: Vec<u8>,
    pub status_truncated: bool,
    pub stat: Vec<u8>,
    pub stat_truncated: bool,
    pub patch: Vec<u8>,
    pub patch_truncated: bool,
}

impl Repository {
    /// Compute `status --porcelain=v1 -z`, `diff --stat`, and `diff --patch` in pure Rust.
    ///
    /// Returns `None` on timeout or any config, attribute, index, symlink, reparse, path,
    /// or blob-size edge case that must fail over to the isolated `git` subprocess path.
    pub fn worktree_status_and_diff(
        &self,
        max_status: usize,
        max_stat: usize,
        max_patch: usize,
        deadline: Instant,
    ) -> Option<RawWorktreeDiff> {
        if Instant::now() >= deadline || !can_diff_in_process(&self.0, self.has_includes()) {
            return None;
        }
        let workdir = self.0.workdir()?;
        let index = self.0.index_or_empty().ok()?;
        if index.is_sparse()
            || index.entries().iter().any(|e| {
                e.mode.is_submodule()
                    || e.mode == Mode::DIR
                    || e.flags.stage() != Stage::Unconflicted
                    || e.flags.contains(Flags::INTENT_TO_ADD)
            })
        {
            return None;
        }

        let mut tracked = self.collect_head_to_index(&index, deadline)?;
        let (untracked, unstaged_diffs) =
            self.collect_index_to_worktree(&index, &mut tracked, deadline)?;

        let (status_z, status_truncated) = serialize_status_z(&tracked, &untracked, max_status);
        if unstaged_diffs.is_empty() {
            return (Instant::now() < deadline).then_some(RawWorktreeDiff {
                status_z,
                status_truncated,
                stat: Vec::new(),
                stat_truncated: false,
                patch: Vec::new(),
                patch_truncated: false,
            });
        }

        self.check_modified_attributes(&index, unstaged_diffs.keys())?;
        let root_vdir = VerifiedDir::strict(workdir).ok()?;
        let abbrev_len = resolve_abbrev_len(&self.0)?;

        let mut stat_rows = Vec::with_capacity(unstaged_diffs.len());
        let mut patch = Vec::new();
        let mut patch_truncated = false;

        for (rela_path, (entry_index, summary)) in unstaged_diffs {
            if Instant::now() >= deadline {
                return None;
            }
            let path_str = safe_unquoted_utf8_path(rela_path.as_bstr())?;
            let entry = &index.entries()[entry_index];
            let old_bytes = self.read_index_blob(entry.id)?;
            let (new_bytes, new_oid) = match summary {
                Summary::Removed => (None, gix::ObjectId::null(self.0.object_hash())),
                Summary::Modified => {
                    let bytes = read_worktree_blob(&root_vdir, path_str)?;
                    if bytes == old_bytes {
                        continue;
                    }
                    let oid = gix::objs::compute_hash(self.0.object_hash(), Kind::Blob, &bytes)
                        .ok()?;
                    (Some(bytes), oid)
                }
                _ => return None,
            };

            let old_short = shorten_oid_against_odb(&self.0, entry.id, abbrev_len)?;
            let new_short = shorten_oid_against_odb(&self.0, new_oid, abbrev_len)?;
            let mode_str = if entry.mode == Mode::FILE_EXECUTABLE {
                "100755"
            } else {
                "100644"
            };
            let is_binary =
                is_git_binary(&old_bytes) || new_bytes.as_deref().is_some_and(is_git_binary);

            if is_binary {
                let new_len = new_bytes.as_ref().map_or(0, |b| b.len() as u64);
                stat_rows.push(StatRow::Binary {
                    path: path_str.to_owned(),
                    old_len: old_bytes.len() as u64,
                    new_len,
                });
                if !patch_truncated {
                    write_binary_patch(
                        &mut patch,
                        path_str,
                        mode_str,
                        &old_short,
                        &new_short,
                        new_bytes.is_none(),
                    );
                    if patch.len() > max_patch {
                        patch_truncated = true;
                    }
                }
                continue;
            }

            let new_slice = new_bytes.as_deref().unwrap_or(&[]);
            let input = InternedInput::new(old_bytes.as_slice(), new_slice);
            let diff = gix::diff::blob::diff_with_slider_heuristics(Algorithm::Myers, &input);
            let ins = diff.count_additions();
            let del = diff.count_removals();
            stat_rows.push(StatRow::Text {
                path: path_str.to_owned(),
                ins,
                del,
            });
            if !patch_truncated {
                write_text_patch(
                    &mut patch,
                    path_str,
                    mode_str,
                    &old_short,
                    &new_short,
                    new_bytes.is_none(),
                    &old_bytes,
                    &diff,
                    &input,
                    ins > 0 || del > 0,
                    max_patch,
                );
                if patch.len() > max_patch {
                    patch_truncated = true;
                }
            }
        }

        if Instant::now() >= deadline {
            return None;
        }
        let (stat, stat_truncated) = format_git_diffstat(&stat_rows, max_stat);
        if patch.len() > max_patch {
            patch_truncated = true;
            truncate_at_limit(&mut patch, max_patch);
        }

        Some(RawWorktreeDiff {
            status_z,
            status_truncated,
            stat,
            stat_truncated,
            patch,
            patch_truncated,
        })
    }

    pub(super) fn collect_head_to_index(
        &self,
        index: &gix::worktree::Index,
        deadline: Instant,
    ) -> Option<TrackedStatusMap> {
        let head_tree_id = self.0.head_tree_id_or_empty().ok()?.detach();
        let mut tracked = TrackedStatusMap::new();
        let mut timed_out = false;
        self.0
            .tree_index_status(
                &head_tree_id,
                index,
                None,
                TrackRenames::AsConfigured,
                |change, _, _| {
                    if Instant::now() >= deadline {
                        timed_out = true;
                        return Ok(Action::Break(()));
                    }
                    match change {
                        ChangeRef::Addition { location, .. } => {
                            tracked.insert(location.into_owned(), (b'A', b' ', None));
                        }
                        ChangeRef::Deletion { location, .. } => {
                            tracked.insert(location.into_owned(), (b'D', b' ', None));
                        }
                        ChangeRef::Modification {
                            location,
                            previous_entry_mode,
                            entry_mode,
                            ..
                        } => {
                            let is_blob = |m: Mode| matches!(m, Mode::FILE | Mode::FILE_EXECUTABLE);
                            let code = if is_blob(previous_entry_mode) != is_blob(entry_mode)
                                || (previous_entry_mode == Mode::SYMLINK)
                                    != (entry_mode == Mode::SYMLINK)
                            {
                                b'T'
                            } else {
                                b'M'
                            };
                            tracked.insert(location.into_owned(), (code, b' ', None));
                        }
                        ChangeRef::Rewrite {
                            source_location,
                            location,
                            copy,
                            ..
                        } => {
                            let code = if copy { b'C' } else { b'R' };
                            tracked.insert(
                                location.into_owned(),
                                (code, b' ', Some(source_location.into_owned())),
                            );
                        }
                    }
                    Ok(Action::Continue(()))
                },
            )
            .ok()?;
        (!timed_out && Instant::now() < deadline).then_some(tracked)
    }

    pub(super) fn collect_index_to_worktree(
        &self,
        index: &gix::worktree::Index,
        tracked: &mut TrackedStatusMap,
        deadline: Instant,
    ) -> Option<(BTreeSet<BString>, UnstagedDiffMap)> {
        let interrupt = Arc::new(AtomicBool::new(false));
        let iter = self
            .0
            .status(gix::progress::Discard)
            .ok()?
            .index(index.clone().into())
            .index_worktree_rewrites(None)
            .index_worktree_submodules(None)
            .should_interrupt_owned(Arc::clone(&interrupt))
            .into_index_worktree_iter(Vec::<BString>::new())
            .ok()?;

        let mut untracked = BTreeSet::new();
        let mut unstaged_diffs = BTreeMap::new();
        for item in iter {
            if Instant::now() >= deadline {
                interrupt.store(true, std::sync::atomic::Ordering::Relaxed);
                return None;
            }
            let item = item.ok()?;
            match item {
                Item::Modification {
                    entry,
                    entry_index,
                    rela_path,
                    status,
                } => {
                    let Some(summary) = item_summary(&status) else {
                        continue;
                    };
                    if matches!(
                        status,
                        EntryStatus::Change(Change::Modification {
                            executable_bit_changed: true,
                            ..
                        })
                    ) || !matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE)
                    {
                        return None;
                    }
                    let y = match summary {
                        Summary::Modified => b'M',
                        Summary::Removed => b'D',
                        Summary::Conflict | Summary::IntentToAdd | Summary::TypeChange => {
                            return None;
                        }
                        _ => return None,
                    };
                    tracked.entry(rela_path.clone()).or_insert((b' ', b' ', None)).1 = y;
                    unstaged_diffs.insert(rela_path, (entry_index, summary));
                }
                Item::DirectoryContents { entry, .. }
                    if matches!(entry.status, gix::dir::entry::Status::Untracked) =>
                {
                    let mut path = entry.rela_path;
                    if entry.disk_kind.is_some_and(|k| k.is_dir()) && !path.ends_with(b"/") {
                        path.push(b'/');
                    }
                    untracked.insert(path);
                }
                Item::DirectoryContents { .. } => {}
                Item::Rewrite { .. } => return None,
            }
        }
        (Instant::now() < deadline).then_some((untracked, unstaged_diffs))
    }

    pub(super) fn check_modified_attributes<'a>(
        &self,
        index: &gix::worktree::Index,
        paths: impl Iterator<Item = &'a BString>,
    ) -> Option<()> {
        let mut attrs = self
            .0
            .attributes(
                index,
                AttrSource::WorktreeThenIdMapping,
                IgnoreSource::WorktreeThenIdMappingIfNotSkipped,
                None,
            )
            .ok()?;
        let mut matches = attrs.selected_attribute_matches([
            "filter",
            "diff",
            "text",
            "eol",
            "crlf",
            "working-tree-encoding",
            "ident",
        ]);
        for path in paths {
            let platform = attrs.at_entry(path.as_bstr(), None).ok()?;
            if !platform.matching_attributes(&mut matches) {
                continue;
            }
            for item in matches.iter_selected() {
                let name = item.assignment.name.as_str();
                let state = item.assignment.state;
                if name == "text" {
                    // `* -text` (Unset) is pure identity (used by Orbis itself).
                    if matches!(state, gix::attrs::StateRef::Set | gix::attrs::StateRef::Value(_)) {
                        return None;
                    }
                } else if !matches!(state, gix::attrs::StateRef::Unspecified) {
                    return None;
                }
            }
        }
        Some(())
    }

    pub(super) fn read_index_blob(&self, oid: gix::ObjectId) -> Option<Vec<u8>> {
        let header = self.0.find_header(oid).ok()?;
        if header.kind() != Kind::Blob || header.size() > MAX_IN_PROCESS_DIFF_BLOB_BYTES {
            return None;
        }
        let obj = self.0.find_object(oid).ok()?;
        (obj.kind == Kind::Blob).then(|| obj.detach().data)
    }
}

fn item_summary(
    status: &EntryStatus<(), gix::submodule::Status>,
) -> Option<Summary> {
    match status {
        EntryStatus::Conflict { .. } => Some(Summary::Conflict),
        EntryStatus::IntentToAdd => Some(Summary::IntentToAdd),
        EntryStatus::NeedsUpdate(_) => None,
        EntryStatus::Change(change) => match change {
            Change::Removed => Some(Summary::Removed),
            Change::Type { .. } => Some(Summary::TypeChange),
            Change::Modification { .. } | Change::SubmoduleModification(_) => {
                Some(Summary::Modified)
            }
        },
    }
}

pub(super) fn can_diff_in_process(repo: &gix::Repository, has_includes: bool) -> bool {
    if has_includes {
        return false;
    }
    let config = repo.config_snapshot();
    let plumbing = config.plumbing();
    if plumbing.sections_by_name("filter").is_some() {
        return false;
    }
    if let Some(sections) = plumbing.sections_by_name("diff") {
        for section in sections {
            if section.header().subsection_name().is_some()
                && section.body().value_names().any(|k| {
                    ["command", "textconv", "xfuncname", "binary"]
                        .iter()
                        .any(|b| k.eq_ignore_ascii_case(b))
                })
            {
                return false;
            }
        }
    }
    if let Some(alg) = config.string("diff.algorithm") {
        let alg: &[u8] = alg.as_ref();
        if !alg.eq_ignore_ascii_case(b"myers") && !alg.eq_ignore_ascii_case(b"default") {
            return false;
        }
    }
    for key in [
        "diff.noprefix",
        "diff.mnemonicPrefix",
        "diff.relative",
        "diff.suppressBlankEmpty",
    ] {
        if config.boolean(key) == Some(true) {
            return false;
        }
    }
    if let Some(ctx) = config.integer("diff.context")
        && ctx != i64::from(DEFAULT_CONTEXT_LINES)
    {
        return false;
    }
    if let Some(inter) = config.integer("diff.interHunkContext")
        && inter != 0
    {
        return false;
    }
    for key in [
        "diff.orderFile",
        "diff.srcPrefix",
        "diff.dstPrefix",
        "diff.statGraphWidth",
        "diff.statNameWidth",
    ] {
        if config.string(key).is_some() {
            return false;
        }
    }
    if let Some(autocrlf) = config.string("core.autocrlf")
        && (autocrlf.eq_ignore_ascii_case(b"true") || autocrlf.eq_ignore_ascii_case(b"input"))
    {
        return false;
    }
    if let Some(safecrlf) = config.string("core.safecrlf")
        && (safecrlf.eq_ignore_ascii_case(b"true") || safecrlf.eq_ignore_ascii_case(b"warn"))
    {
        return false;
    }
    config.string("core.eol").is_none()
        && config.string("core.text").is_none()
        && config.string("core.worktree").is_none()
}

pub(super) fn resolve_abbrev_len(repo: &gix::Repository) -> Option<usize> {
    let config = repo.config_snapshot();
    if let Some(raw) = config.string("core.abbrev") {
        if raw.eq_ignore_ascii_case(b"no") {
            return Some(repo.object_hash().len_in_hex());
        }
        if !raw.eq_ignore_ascii_case(b"auto") {
            let n = config.integer("core.abbrev")?;
            let max_len = repo.object_hash().len_in_hex();
            return Some(usize::try_from(n).ok()?.clamp(MIN_EXPLICIT_ABBREV_LEN, max_len));
        }
    }
    let count = repo.objects.packed_object_count().unwrap_or(0);
    let bits = 64 - count.leading_zeros();
    let auto = (bits.div_ceil(2) as usize).clamp(MIN_AUTO_ABBREV_LEN, repo.object_hash().len_in_hex());
    Some(auto)
}

pub(super) fn shorten_oid_against_odb(
    repo: &gix::Repository,
    oid: gix::ObjectId,
    min_len: usize,
) -> Option<String> {
    if oid.is_null() {
        return Some("0".repeat(min_len));
    }
    let max_len = oid.kind().len_in_hex();
    for len in min_len..=max_len {
        let prefix = gix::hash::Prefix::new(&oid, len).ok()?;
        match repo.objects.lookup_prefix(prefix, None).ok()? {
            None => return Some(prefix.to_string()),
            Some(Ok(found)) if found == oid => return Some(prefix.to_string()),
            Some(Ok(_)) | Some(Err(())) => continue,
        }
    }
    Some(oid.to_string())
}

pub(super) fn safe_unquoted_utf8_path(path: &BStr) -> Option<&str> {
    let s = path.to_str().ok()?;
    if s.is_empty()
        || s.bytes()
            .any(|b| b < 0x20 || b == 0x7f || b == b'\\' || b == b'"')
    {
        return None;
    }
    Some(s)
}

/// Read a regular worktree file relative to a strictly verified worktree root handle.
/// Rejects symlinks, reparse points, `..`, and files exceeding `MAX_IN_PROCESS_DIFF_BLOB_BYTES`.
pub(super) fn read_worktree_blob(root_vdir: &VerifiedDir, rela_path: &str) -> Option<Vec<u8>> {
    let mut parts = rela_path.split('/');
    let leaf = parts.next_back()?;
    let mut current = None;
    for dir_name in parts {
        let parent = current.as_ref().unwrap_or(root_vdir);
        current = Some(parent.open_subdir(dir_name).ok()?);
    }
    let dir = current.as_ref().unwrap_or(root_vdir);
    dir.bounded_read(leaf, MAX_IN_PROCESS_DIFF_BLOB_BYTES as usize)
        .ok()
}

fn is_git_binary(buf: &[u8]) -> bool {
    buf[..buf.len().min(BINARY_SNIFF_BYTES)].contains(&0)
}
