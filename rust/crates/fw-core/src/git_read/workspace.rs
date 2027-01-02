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
    objs::{FindExt, commit::ref_iter::Token},
    revision::walk::{CommitTimeOrder, Sorting},
    status::index_worktree::iter::Summary,
};
use std::{collections::{BinaryHeap, HashMap}, ops::ControlFlow, path::Path, time::Instant};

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
        if self.has_includes() || !matches!(self.0.git_dir().join("config.worktree").try_exists(), Ok(false)) {
            return false;
        }
        let config = self.0.config_snapshot();
        let plumbing = config.plumbing();
        if config.boolean("core.bare") == Some(true) || plumbing.sections_by_name("filter").is_some() {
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
            && let Some(tracking_ref) = self.upstream_tracking_ref(&branch, false).ok()?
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
                let b = name.as_bstr().to_str().ok()?.strip_prefix("refs/heads/")?.to_owned();
                let oid = head.id().map(|id| id.detach());
                let tr = if oid.is_some() { self.upstream_tracking_ref(&b, true).ok()? } else { None };
                (b, oid, oid.is_none(), tr)
            }
            None => ("HEAD (no branch)".to_owned(), Some(head.id()?.detach()), false, None),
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
            let msg = commit.message().ok()?;
            let summary = msg.summary();
            let summary_str = summary.to_str().ok()?;
            if msg.title.contains_str("\0")
                || msg.title.iter().any(|b| matches!(b, b'\n' | b'\r'))
                || summary_str.contains(['\0', '\n', '\r'])
            {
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
            let (mut first_path, mut failed, mut hit_cap) = (true, false, false);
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
                    let Ok(path) = change.location().to_str() else {
                        failed = true;
                        return Ok(ControlFlow::Break(()));
                    };
                    if Instant::now() >= deadline || matches!(change, Change::Rewrite { .. }) {
                        failed = true;
                        return Ok(ControlFlow::Break(()));
                    }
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
    /// Returns `Ok(None)` when no remote upstream is configured (including local `.`
    /// when `!reject_local`), or `Err(())` when config requires falling back to `git`.
    fn upstream_tracking_ref(
        &self,
        branch: &str,
        reject_local: bool,
    ) -> Result<Option<String>, ()> {
        let config = self.0.config_snapshot();
        let remote_key = format!("branch.{branch}.remote");
        let merge_key = format!("branch.{branch}.merge");
        let merges = config.strings(&merge_key);
        if merges.as_ref().is_some_and(|m| m.len() > 1) {
            return Err(());
        }
        let (Some(remote_raw), Some(merge_raw)) =
            (config.string(&remote_key), merges.and_then(|mut m| m.pop()))
        else {
            return Ok(None);
        };
        let remote = remote_raw.to_str().map_err(|_| ())?;
        if remote.is_empty() {
            return Err(());
        }
        let merge = merge_raw.to_str().map_err(|_| ())?;
        let suffix = merge.strip_prefix("refs/heads/").ok_or(())?;
        if remote == "." {
            return if reject_local { Err(()) } else { Ok(None) };
        }
        if remote.contains(['/', '\\']) || remote.contains("..") {
            return Err(());
        }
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
            len += if ahead > 0 { format!("ahead {ahead}").len() } else { 0 };
            len += if ahead > 0 && behind > 0 { ", ".len() } else { 0 };
            len += if behind > 0 { format!("behind {behind}").len() } else { 0 };
        }
    }
    len
}

const FLAG_VISIBLE: u8 = 1 << 0;
const FLAG_HIDDEN: u8 = 1 << 1;
const FLAG_STALE: u8 = 1 << 2;
const FLAG_COUNTED: u8 = 1 << 3;
/// Matches Git's `DEFAULT_COMMIT_SLOP` in `revision.c` when stopping date-ordered hidden walks.
const COMMIT_DATE_SLOP: u8 = 5;

struct PaintNode {
    time: i64,
    parents: Vec<ObjectId>,
    flags: u8,
    in_queue: bool,
}

fn decode_commit_node(
    repo: &gix::Repository,
    id: ObjectId,
    buf: &mut Vec<u8>,
) -> Option<(i64, Vec<ObjectId>)> {
    let iter = repo.objects.find_commit_iter(&id, buf).ok()?;
    let (mut parents, mut time) = (Vec::new(), None);
    for token in iter {
        match token.ok()? {
            Token::Tree { .. } | Token::Author { .. } => {}
            Token::Parent { id } => parents.push(id),
            Token::Committer { signature } => {
                time = Some(signature.seconds());
                break;
            }
            _ => break,
        }
    }
    Some((time?, parents))
}

struct PaintWalk<'a> {
    repo: &'a gix::Repository,
    nodes: HashMap<ObjectId, PaintNode>,
    queue: BinaryHeap<(i64, ObjectId)>,
    queued_unhidden: usize,
    visits: usize,
    max_visits: usize,
    deadline: Instant,
    buf: Vec<u8>,
}

impl<'a> PaintWalk<'a> {
    fn apply_flags(&mut self, id: ObjectId, add_flags: u8) -> Option<()> {
        if let Some(node) = self.nodes.get_mut(&id) {
            if (node.flags & add_flags) == add_flags {
                return Some(());
            }
            let was_unhidden = (node.flags & FLAG_HIDDEN) == 0;
            node.flags |= add_flags;
            let is_unhidden = (node.flags & FLAG_HIDDEN) == 0;
            if node.in_queue {
                self.queued_unhidden -= usize::from(was_unhidden && !is_unhidden);
            } else {
                node.in_queue = true;
                self.queued_unhidden += usize::from(is_unhidden);
                self.queue.push((node.time, id));
            }
            return Some(());
        }
        if Instant::now() >= self.deadline || self.visits >= self.max_visits {
            return None;
        }
        self.visits += 1;
        let (time, parents) = decode_commit_node(self.repo, id, &mut self.buf)?;
        self.queued_unhidden += usize::from((add_flags & FLAG_HIDDEN) == 0);
        self.nodes.insert(id, PaintNode { time, parents, flags: add_flags, in_queue: true });
        self.queue.push((time, id));
        Some(())
    }

    fn tip_hidden(&self, tip: ObjectId) -> bool {
        self.nodes.get(&tip).is_some_and(|n| (n.flags & FLAG_HIDDEN) != 0)
    }
}

/// Deadline- and visit-bounded two-color commit walk returning `|Anc({visible_tip}) \ Anc(hidden_tips)|`.
/// Checks `deadline` and `max_visits` on every commit lookup and queue step so large or divergent
/// histories never block past `deadline`, returning `None` so callers fall back to `git`.
fn paint_exclusive_count(
    repo: &gix::Repository,
    visible_tip: ObjectId,
    hidden_tips: &[ObjectId],
    max_visits: usize,
    deadline: Instant,
) -> Option<u32> {
    if Instant::now() >= deadline || max_visits == 0 {
        return None;
    }
    if hidden_tips.contains(&visible_tip) {
        return Some(0);
    }
    let mut walk = PaintWalk {
        repo,
        nodes: HashMap::new(),
        queue: BinaryHeap::new(),
        queued_unhidden: 0,
        visits: 0,
        max_visits,
        deadline,
        buf: Vec::new(),
    };
    walk.apply_flags(visible_tip, FLAG_VISIBLE)?;
    for &hidden in hidden_tips {
        walk.apply_flags(hidden, FLAG_HIDDEN)?;
    }

    let (mut last_visible_time, mut slop, mut stopped_on_date) = (i64::MAX, COMMIT_DATE_SLOP, false);
    while let Some((_, id)) = walk.queue.pop() {
        if Instant::now() >= deadline {
            return None;
        }
        if walk.tip_hidden(visible_tip) {
            return Some(0);
        }
        let (flags, parents) = {
            let node = walk.nodes.get_mut(&id)?;
            node.in_queue = false;
            if (node.flags & FLAG_HIDDEN) == 0 {
                walk.queued_unhidden -= 1;
                last_visible_time = node.time;
            }
            if (node.flags & (FLAG_VISIBLE | FLAG_HIDDEN)) == (FLAG_VISIBLE | FLAG_HIDDEN) {
                node.flags |= FLAG_STALE;
            }
            (node.flags, node.parents.clone())
        };
        for parent_id in parents {
            walk.apply_flags(parent_id, flags)?;
        }
        if walk.tip_hidden(visible_tip) {
            return Some(0);
        }
        if (flags & FLAG_HIDDEN) != 0 {
            if walk.queued_unhidden > 0
                || walk.queue.peek().is_some_and(|&(t, _)| t >= last_visible_time)
            {
                slop = COMMIT_DATE_SLOP;
            } else {
                slop -= 1;
                if slop == 0 {
                    stopped_on_date = true;
                    break;
                }
            }
        }
    }

    if stopped_on_date {
        let mut pending = hidden_tips.to_vec();
        while let Some(id) = pending.pop() {
            if Instant::now() >= deadline {
                return None;
            }
            if let Some(node) = walk.nodes.get_mut(&id)
                && (node.flags & FLAG_COUNTED) == 0
            {
                node.flags |= FLAG_HIDDEN | FLAG_COUNTED;
                pending.extend_from_slice(&node.parents);
            }
        }
        if walk.tip_hidden(visible_tip) {
            return Some(0);
        }
        for node in walk.nodes.values_mut() {
            node.flags &= !FLAG_COUNTED;
        }
    }

    let (mut count, mut stack) = (0u32, vec![visible_tip]);
    while let Some(id) = stack.pop() {
        if Instant::now() >= deadline {
            return None;
        }
        let node = walk.nodes.get_mut(&id)?;
        if (node.flags & (FLAG_HIDDEN | FLAG_COUNTED)) == 0 {
            node.flags |= FLAG_COUNTED;
            count = count.checked_add(1)?;
            stack.extend_from_slice(&node.parents);
        }
    }
    (Instant::now() < deadline).then_some(count)
}

fn is_ancestor_of_any(
    repo: &gix::Repository,
    head_oid: ObjectId,
    tips: &[ObjectId],
    deadline: Instant,
) -> Option<bool> {
    if Instant::now() >= deadline {
        return None;
    }
    if tips.is_empty() {
        return Some(false);
    }
    paint_exclusive_count(repo, head_oid, tips, MAX_AHEAD_BEHIND_WALK, deadline).map(|n| n == 0)
}

fn count_exclusive(
    repo: &gix::Repository,
    tip: ObjectId,
    hidden: ObjectId,
    deadline: Instant,
) -> Option<u32> {
    paint_exclusive_count(repo, tip, &[hidden], MAX_AHEAD_BEHIND_WALK, deadline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Duration};

    fn write_commit(repo: &gix::Repository, tree: ObjectId, parents: &[ObjectId], s: i64) -> ObjectId {
        let sig = gix::actor::Signature {
            name: "Test".into(),
            email: "test@example.com".into(),
            time: gix::date::Time::new(s, 0),
        };
        repo.write_object(&gix::objs::Commit {
            tree,
            parents: parents.iter().copied().collect(),
            author: sig.clone(),
            committer: sig,
            encoding: None,
            message: "msg\n".into(),
            extra_headers: Vec::new(),
        })
        .unwrap()
        .detach()
    }

    #[test]
    fn bounded_hidden_walk_returns_none_on_expired_deadline_or_visit_cap() {
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("git-walk-{:016x}", getrandom::u64().unwrap()));
        fs::create_dir(&dir).unwrap();
        let repo = gix::init(&dir).unwrap();
        let tree = repo.write_object(gix::objs::Tree::empty()).unwrap().detach();
        let mut base = write_commit(&repo, tree, &[], 1_700_000_000);
        for step in 1..=12 {
            base = write_commit(&repo, tree, &[base], 1_700_000_000 + step);
        }
        let mut left = base;
        for step in 1..=8 {
            left = write_commit(&repo, tree, &[left], 1_700_000_100 + step);
        }
        let side = write_commit(&repo, tree, &[base], 1_700_000_105);
        let merged_left = write_commit(&repo, tree, &[left, side], 1_700_000_120);
        let mut right = base;
        for step in 1..=6 {
            right = write_commit(&repo, tree, &[right], 1_700_000_200 + step);
        }

        let future = Instant::now() + Duration::from_secs(5);
        assert_eq!(count_exclusive(&repo, merged_left, right, future), Some(10));
        assert_eq!(count_exclusive(&repo, right, merged_left, future), Some(6));
        assert_eq!(is_ancestor_of_any(&repo, base, &[right], future), Some(true));
        assert_eq!(is_ancestor_of_any(&repo, side, &[merged_left], future), Some(true));
        assert_eq!(is_ancestor_of_any(&repo, merged_left, &[right], future), Some(false));

        assert_eq!(paint_exclusive_count(&repo, merged_left, &[right], 5, future), None);
        assert_eq!(paint_exclusive_count(&repo, base, &[right], 3, future), None);
        assert_eq!(paint_exclusive_count(&repo, merged_left, &[right], 0, future), None);

        let expired = Instant::now() - Duration::from_millis(1);
        assert_eq!(count_exclusive(&repo, merged_left, right, expired), None);
        assert_eq!(is_ancestor_of_any(&repo, base, &[right], expired), None);
        assert_eq!(is_ancestor_of_any(&repo, right, &[right], expired), None);
        let _ = fs::remove_dir_all(&dir);
    }
}
