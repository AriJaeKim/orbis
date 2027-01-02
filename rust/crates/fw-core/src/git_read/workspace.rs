//! Pure-Rust read-only helpers for worktree safety checks, upstream reachability,
//! and `/v1/workspace/git` status + recent commit history.
//! Any unsupported config, extension, ref layout, symlink/reparse, or budget edge case
//! returns `None` so callers fall back to the hardened `git` subprocess path.

use super::{
    Repository,
    diff::{
        UnstagedDiffMap, can_diff_in_process, read_worktree_blob, resolve_abbrev_len,
        safe_unquoted_utf8_path, shorten_oid_against_odb,
    },
    diff_format::serialize_status_z,
    hot::check_loose,
};
use crate::storage::VerifiedDir;
use gix::{
    ObjectId,
    bstr::{BString, ByteSlice},
    index::entry::{Flags, Mode, Stage},
    object::tree::diff::Change,
    revision::walk::{CommitTimeOrder, Sorting},
    status::index_worktree::iter::Summary,
};
use std::{ops::ControlFlow, path::Path, time::Instant};

/// Upper bound on commits traversed when counting ahead/behind divergence.
const MAX_AHEAD_BEHIND_WALK: usize = 10_000;
/// Upper bound on remote-tracking references inspected for `--contains HEAD`.
const MAX_REMOTE_REFS: usize = 4_096;

/// Bounded status and log payload matching `/v1/workspace/git`.
pub struct WorkspaceGitSnapshot {
    pub branch: String,
    pub ahead: u32,
    pub behind: u32,
    pub status_z: Vec<u8>,
    pub status_truncated: bool,
    pub log_z: Vec<u8>,
    pub log_truncated: bool,
}

impl Repository {
    /// Returns `true` only when repository config has no includes, no `[filter]` sections
    /// (including empty or non-UTF-8 subsections), no `config.worktree` overrides, no
    /// `extensions.worktreeConfig` / `extensions.refStorage`, and only SHA-1 object format.
    pub fn has_clean_filter_config(&self) -> bool {
        if self.has_includes() {
            return false;
        }
        match self.0.git_dir().join("config.worktree").try_exists() {
            Ok(false) => {}
            _ => return false,
        }
        let config = self.0.config_snapshot();
        if config.boolean("core.bare") == Some(true) {
            return false;
        }
        let plumbing = config.plumbing();
        if plumbing.sections_by_name("filter").is_some() {
            return false;
        }
        if let Some(sections) = plumbing.sections_by_name("extensions") {
            for section in sections {
                let body = section.body();
                if body.value_names().any(|name| {
                    name.eq_ignore_ascii_case("worktreeconfig")
                        || name.eq_ignore_ascii_case("refstorage")
                }) {
                    return false;
                }
                if let Some(fmt) = body.value("objectformat")
                    && !fmt.eq_ignore_ascii_case(b"sha1")
                {
                    return false;
                }
            }
        }
        true
    }

    /// Pure-Rust equivalent of `git ls-files -v --stage -z` safety checks before worktree
    /// removal. Returns `Some(true)` if every entry is a plain unconflicted non-submodule
    /// non-`.gitmodules` file, `Some(false)` if an unsafe entry is found, or `None` when
    /// the caller must fall back to the hardened `git` probe.
    pub fn is_safe_removal_index(&self) -> Option<bool> {
        if !self.has_clean_filter_config() || !self.0.git_dir().join("index").is_file() {
            return None;
        }
        let index = self.0.index().ok()?;
        if index.is_sparse() {
            return None;
        }
        for entry in index.entries() {
            if entry.flags.contains(Flags::INTENT_TO_ADD) {
                return None;
            }
            if entry.mode.is_submodule()
                || entry.flags.stage() != Stage::Unconflicted
                || entry.flags.contains(Flags::ASSUME_VALID)
                || entry.flags.contains(Flags::SKIP_WORKTREE)
                || entry.path(&index) == b".gitmodules"
            {
                return Some(false);
            }
        }
        Some(true)
    }

    /// Pure-Rust equivalent of `git status --porcelain --untracked-files=all --ignore-submodules=none`
    /// cleanliness check. Open with [`Self::from_git_dir_with_worktree_all_untracked`] so
    /// `status.showUntrackedFiles=all` is enforced. Returns `None` on unsupported states or timeout.
    pub fn is_worktree_clean(&self, deadline: Instant) -> Option<bool> {
        if Instant::now() >= deadline
            || !self.has_clean_filter_config()
            || !can_diff_in_process(&self.0, self.has_includes())
        {
            return None;
        }
        let workdir = self.0.workdir()?;
        let index = self.0.index_or_empty().ok()?;
        if has_unsupported_index_entries(&index) {
            return None;
        }
        let mut tracked = self.collect_head_to_index(&index, deadline)?;
        let (untracked, unstaged_diffs) =
            self.collect_index_to_worktree(&index, &mut tracked, deadline)?;
        if !tracked.is_empty() && tracked.iter().any(|(_, &(x, _, _))| x != b' ') {
            return (Instant::now() < deadline).then_some(false);
        }
        if !untracked.is_empty() {
            return (Instant::now() < deadline).then_some(false);
        }
        if unstaged_diffs.is_empty() {
            return (Instant::now() < deadline).then_some(tracked.is_empty());
        }
        // Any removal guarantees dirty without reading blobs.
        if unstaged_diffs
            .values()
            .any(|&(_, summary)| summary != Summary::Modified)
        {
            return (Instant::now() < deadline).then_some(false);
        }
        self.check_modified_attributes(&index, unstaged_diffs.keys())?;
        let root_vdir = VerifiedDir::strict(workdir).ok()?;
        for (rela_path, (entry_index, _)) in unstaged_diffs {
            if Instant::now() >= deadline {
                return None;
            }
            let path_str = safe_unquoted_utf8_path(rela_path.as_bstr())?;
            let old_bytes = self.read_index_blob(index.entries()[entry_index].id)?;
            let new_bytes = read_worktree_blob(&root_vdir, path_str)?;
            if new_bytes != old_bytes {
                return (Instant::now() < deadline).then_some(false);
            }
        }
        (Instant::now() < deadline).then_some(true)
    }

    /// Pure-Rust equivalent of the cleanup upstream / remote reachability probe:
    /// if the checked-out branch tracks a `refs/remotes/*` upstream, `@{u}` must contain `HEAD`;
    /// otherwise any `refs/remotes/*` ref must contain `HEAD`.
    pub fn is_head_pushed(&self, deadline: Instant) -> Option<bool> {
        if Instant::now() >= deadline
            || !self.has_clean_filter_config()
            || self.0.is_shallow().ok()?
        {
            return None;
        }
        let head_oid = self.0.head().ok()?.id()?.detach();
        let common = self.common_dir().canonicalize().ok()?;
        if let Some(branch) = self.branch()
            && let Some(tracking_ref) = self.upstream_tracking_ref(&branch).ok()?
        {
            let upstream_oid = self.direct_remote_oid(&common, &tracking_ref)?;
            return is_ancestor_of_any(&self.0, head_oid, &[upstream_oid], deadline);
        }

        let refs = self.0.references().ok()?;
        let iter = refs.prefixed("refs/remotes/").ok()?;
        let mut remote_oids = Vec::new();
        let mut saw_symbolic = false;
        for (idx, item) in iter.enumerate() {
            if idx >= MAX_REMOTE_REFS || Instant::now() >= deadline {
                return None;
            }
            let reference = item.ok()?;
            match reference.target() {
                gix::refs::TargetRef::Symbolic(_) => {
                    saw_symbolic = true;
                }
                gix::refs::TargetRef::Object(id) => {
                    let name = reference.name().as_bstr().to_str().ok()?;
                    check_loose(&common.join(name))?;
                    let oid = id.to_owned();
                    if oid == head_oid {
                        return Some(true);
                    }
                    remote_oids.push(oid);
                }
            }
        }
        if remote_oids.is_empty() {
            return (!saw_symbolic).then_some(false);
        }
        match is_ancestor_of_any(&self.0, head_oid, &remote_oids, deadline)? {
            true => Some(true),
            false if saw_symbolic => None,
            false => Some(false),
        }
    }

    /// Pure-Rust bounded status + commit history snapshot for `/v1/workspace/git`.
    /// Open with [`Self::from_git_dir_with_worktree_all_untracked`] so
    /// `status.showUntrackedFiles=all` is enforced. Returns `None` on unsupported states or timeout.
    pub fn workspace_snapshot(
        &self,
        max_status_bytes: usize,
        max_log_entries: usize,
        max_log_bytes: usize,
        deadline: Instant,
    ) -> Option<WorkspaceGitSnapshot> {
        if Instant::now() >= deadline
            || !self.has_clean_filter_config()
            || !can_diff_in_process(&self.0, self.has_includes())
        {
            return None;
        }
        let workdir = self.0.workdir()?;
        let index = self.0.index_or_empty().ok()?;
        if has_unsupported_index_entries(&index) {
            return None;
        }

        let head = self.0.head().ok()?;
        let (branch, head_oid, unborn, tracking_ref) = match head.referent_name() {
            Some(name) => {
                let branch = name
                    .as_bstr()
                    .to_str()
                    .ok()?
                    .strip_prefix("refs/heads/")?
                    .to_owned();
                let oid = head.id().map(|id| id.detach());
                let tracking = if oid.is_some() {
                    self.upstream_tracking_ref(&branch).ok()?
                } else {
                    None
                };
                (branch, oid, oid.is_none(), tracking)
            }
            None => (
                "HEAD (no branch)".to_owned(),
                Some(head.id()?.detach()),
                false,
                None,
            ),
        };

        let (ahead, behind, upstream_label) = match (head_oid, tracking_ref.as_deref()) {
            (Some(head_oid), Some(tracking)) => {
                if self.0.is_shallow().ok()? {
                    return None;
                }
                let common = self.common_dir().canonicalize().ok()?;
                let upstream_oid = self.direct_remote_oid(&common, tracking)?;
                let (a, b) = if head_oid == upstream_oid {
                    (0, 0)
                } else {
                    (
                        count_exclusive(&self.0, head_oid, upstream_oid, deadline)?,
                        count_exclusive(&self.0, upstream_oid, head_oid, deadline)?,
                    )
                };
                (a, b, tracking.strip_prefix("refs/remotes/"))
            }
            _ => (0, 0, None),
        };

        let header_len = status_header_len(&branch, unborn, upstream_label, ahead, behind);
        if header_len > max_status_bytes {
            return None;
        }
        let mut tracked = self.collect_head_to_index(&index, deadline)?;
        let (untracked, unstaged_diffs) =
            self.collect_index_to_worktree(&index, &mut tracked, deadline)?;
        if !unstaged_diffs.is_empty() {
            // Confirm unstaged entries against blob bytes so racily-clean files are not counted.
            let unchanged =
                confirm_unchanged_unstaged(self, &index, &unstaged_diffs, workdir, deadline)?;
            for path in unchanged {
                if let Some(entry) = tracked.get_mut(&path) {
                    if entry.0 == b' ' {
                        tracked.remove(&path);
                    } else {
                        entry.1 = b' ';
                    }
                }
            }
        }
        let (status_z, status_truncated) =
            serialize_status_z(&tracked, &untracked, max_status_bytes - header_len);
        std::str::from_utf8(&status_z).ok()?;

        let (log_z, log_truncated) = match head_oid {
            Some(oid) if max_log_entries > 0 => {
                self.collect_workspace_log(oid, max_log_entries, max_log_bytes, deadline)?
            }
            _ => (Vec::new(), false),
        };
        std::str::from_utf8(&log_z).ok()?;

        (Instant::now() < deadline).then_some(WorkspaceGitSnapshot {
            branch,
            ahead,
            behind,
            status_z,
            status_truncated,
            log_z,
            log_truncated,
        })
    }

    fn collect_workspace_log(
        &self,
        head_oid: ObjectId,
        max_entries: usize,
        max_bytes: usize,
        deadline: Instant,
    ) -> Option<(Vec<u8>, bool)> {
        let abbrev_len = resolve_abbrev_len(&self.0)?;
        let empty_tree = self.0.empty_tree();
        let walk = self
            .0
            .rev_walk([head_oid])
            .sorting(Sorting::ByCommitTime(CommitTimeOrder::NewestFirst))
            .all()
            .ok()?;
        let mut out = Vec::new();
        let mut truncated = false;
        for info in walk.take(max_entries) {
            if Instant::now() >= deadline {
                return None;
            }
            let commit = self.0.find_commit(info.ok()?.id).ok()?;
            if commit.decode().ok()?.encoding.is_some() {
                return None;
            }
            let short = shorten_oid_against_odb(&self.0, commit.id, abbrev_len)?;
            let summary = commit.message().ok()?.summary();
            let summary_str = summary.to_str().ok()?;
            if summary_str.contains('\0') {
                return None;
            }
            let mut record = Vec::with_capacity(short.len() + summary_str.len() + 3);
            record.push(0);
            record.extend_from_slice(short.as_bytes());
            record.push(b' ');
            record.extend_from_slice(summary_str.as_bytes());
            record.push(0);

            let new_tree = commit.tree().ok()?;
            let old_tree = match commit.parent_ids().next() {
                Some(parent_id) => self.0.find_commit(parent_id).ok()?.tree().ok()?,
                None => empty_tree.clone(),
            };
            let mut first_path = true;
            let mut failed = false;
            let mut hit_cap = false;
            old_tree
                .changes()
                .ok()?
                .options(|opts| {
                    opts.track_path().track_rewrites(None);
                })
                .for_each_to_obtain_tree(&new_tree, |change| {
                    if change.entry_mode().is_tree() {
                        return Ok(ControlFlow::Continue(()));
                    }
                    if Instant::now() >= deadline {
                        failed = true;
                        return Ok(ControlFlow::Break(()));
                    }
                    if matches!(change, Change::Rewrite { .. }) {
                        failed = true;
                        return Ok(ControlFlow::Break(()));
                    }
                    let Ok(path) = change.location().to_str() else {
                        failed = true;
                        return Ok(ControlFlow::Break(()));
                    };
                    if first_path {
                        record.push(b'\n');
                        first_path = false;
                    }
                    record.extend_from_slice(path.as_bytes());
                    record.push(0);
                    if out.len().saturating_add(record.len()) >= max_bytes {
                        hit_cap = true;
                        return Ok(ControlFlow::Break(()));
                    }
                    Ok(ControlFlow::Continue(()))
                })
                .ok()?;
            if failed {
                return None;
            }
            if hit_cap || out.len().saturating_add(record.len()) > max_bytes {
                let take = max_bytes.saturating_sub(out.len());
                out.extend_from_slice(&record[..take.min(record.len())]);
                truncated = true;
                break;
            }
            out.extend_from_slice(&record);
            if out.len() >= max_bytes {
                truncated = true;
                break;
            }
        }
        Some((out, truncated))
    }

    /// Resolve `branch.<name>.(remote, merge)` when it maps unambiguously onto a
    /// `refs/remotes/<remote>/<branch>` ref via standard wildcard fetch refspec.
    /// Returns `Ok(None)` when no remote upstream is configured (including local `.`),
    /// or `Err(())` when config is unusual and the caller must fall back to `git`.
    fn upstream_tracking_ref(&self, branch: &str) -> Result<Option<String>, ()> {
        let config = self.0.config_snapshot();
        let remote_key = format!("branch.{branch}.remote");
        let merge_key = format!("branch.{branch}.merge");
        let (Some(remote_raw), Some(merge_raw)) =
            (config.string(&remote_key), config.string(&merge_key))
        else {
            return Ok(None);
        };
        let remote = remote_raw.to_str().map_err(|_| ())?;
        if remote.is_empty() || remote == "." {
            return Ok(None);
        }
        if remote.contains(['/', '\\']) || remote.contains("..") {
            return Err(());
        }
        let merge = merge_raw.to_str().map_err(|_| ())?;
        let suffix = merge.strip_prefix("refs/heads/").ok_or(())?;
        let fetch_key = format!("remote.{remote}.fetch");
        let specs = config.strings(&fetch_key).ok_or(())?;
        if specs.len() != 1 {
            return Err(());
        }
        let spec = specs[0].to_str().map_err(|_| ())?;
        let spec = spec.strip_prefix('+').unwrap_or(spec);
        let expected = format!("refs/heads/*:refs/remotes/{remote}/*");
        if spec != expected {
            return Err(());
        }
        let tracking = format!("refs/remotes/{remote}/{suffix}");
        gix::refs::FullName::try_from(tracking.as_str()).map_err(|_| ())?;
        Ok(Some(tracking))
    }

    fn direct_remote_oid(&self, common: &std::path::Path, tracking_ref: &str) -> Option<ObjectId> {
        check_loose(&common.join(tracking_ref))?;
        let reference = self.0.try_find_reference(tracking_ref).ok()??;
        match reference.target() {
            gix::refs::TargetRef::Object(id) => Some(id.to_owned()),
            gix::refs::TargetRef::Symbolic(_) => None,
        }
    }
}

fn confirm_unchanged_unstaged(
    repo: &Repository,
    index: &gix::worktree::Index,
    unstaged_diffs: &UnstagedDiffMap,
    workdir: &Path,
    deadline: Instant,
) -> Option<Vec<BString>> {
    repo.check_modified_attributes(index, unstaged_diffs.keys())?;
    let root_vdir = VerifiedDir::strict(workdir).ok()?;
    let mut unchanged = Vec::new();
    for (rela_path, &(entry_index, summary)) in unstaged_diffs {
        if Instant::now() >= deadline {
            return None;
        }
        if summary != Summary::Modified {
            continue;
        }
        let path_str = safe_unquoted_utf8_path(rela_path.as_bstr())?;
        let old_bytes = repo.read_index_blob(index.entries()[entry_index].id)?;
        let new_bytes = read_worktree_blob(&root_vdir, path_str)?;
        if new_bytes == old_bytes {
            unchanged.push(rela_path.clone());
        }
    }
    Some(unchanged)
}

fn has_unsupported_index_entries(index: &gix::worktree::Index) -> bool {
    index.is_sparse()
        || index.entries().iter().any(|e| {
            e.mode.is_submodule()
                || e.mode == Mode::DIR
                || e.flags.stage() != Stage::Unconflicted
                || e.flags.contains(Flags::INTENT_TO_ADD)
        })
}

fn status_header_len(
    branch: &str,
    unborn: bool,
    upstream_label: Option<&str>,
    ahead: u32,
    behind: u32,
) -> usize {
    if unborn {
        return "## No commits yet on ".len() + branch.len() + 1;
    }
    let mut len = "## ".len() + branch.len() + 1;
    if let Some(upstream) = upstream_label {
        len += "...".len() + upstream.len();
        if ahead > 0 || behind > 0 {
            len += " [".len() + 1;
            if ahead > 0 {
                len += format!("ahead {ahead}").len();
            }
            if ahead > 0 && behind > 0 {
                len += ", ".len();
            }
            if behind > 0 {
                len += format!("behind {behind}").len();
            }
        }
    }
    len
}

fn is_ancestor_of_any(
    repo: &gix::Repository,
    head_oid: ObjectId,
    tips: &[ObjectId],
    deadline: Instant,
) -> Option<bool> {
    if tips.contains(&head_oid) {
        return Some(true);
    }
    let mut walk = repo
        .rev_walk([head_oid])
        .with_hidden(tips.iter().copied())
        .all()
        .ok()?;
    let outcome = match walk.next() {
        None => Some(true),
        Some(Ok(_)) => Some(false),
        Some(Err(_)) => None,
    };
    (Instant::now() < deadline).then_some(outcome)?
}

fn count_exclusive(
    repo: &gix::Repository,
    tip: ObjectId,
    hidden: ObjectId,
    deadline: Instant,
) -> Option<u32> {
    let walk = repo.rev_walk([tip]).with_hidden([hidden]).all().ok()?;
    let mut count = 0u32;
    for item in walk {
        if Instant::now() >= deadline || count as usize >= MAX_AHEAD_BEHIND_WALK {
            return None;
        }
        item.ok()?;
        count += 1;
    }
    Some(count)
}
