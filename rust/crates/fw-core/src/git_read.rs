//! Local Git queries. Never discover a parent, fetch objects, update the index,
//! follow replacement refs or run repository-provided programs.
#![forbid(unsafe_code)]

mod diff;
mod diff_format;
mod hot;
mod workspace;

pub use diff::RawWorktreeDiff;
pub use workspace::WorkspaceGitSnapshot;

use gix::bstr::ByteSlice;
use std::{collections::BTreeSet, ops::ControlFlow, path::Path, time::Instant};

pub struct Repository(gix::Repository);

fn base_overrides() -> [&'static str; 6] {
    [
        "core.useReplaceRefs=false",
        "core.fsmonitor=false",
        "core.quotepath=false",
        "diff.external=",
        "diff.ignoreSubmodules=all",
        "submodule.recurse=false",
    ]
}

fn options() -> gix::open::Options {
    let mut overrides = base_overrides().to_vec();
    // ls-files --others must still see new files when status hides them.
    overrides.push("status.showUntrackedFiles=all");
    gix::open::Options::isolated().config_overrides(overrides)
}

pub(crate) fn porcelain_options() -> gix::open::Options {
    gix::open::Options::isolated().config_overrides(base_overrides())
}

impl Repository {
    /// Require the checkout itself, not a bare repo or a directory inside a checkout.
    pub fn open(root: &Path) -> Option<Self> {
        Self::open_with_options(root, options())
    }

    /// Open a checkout preserving `status.showUntrackedFiles` for porcelain status/diff.
    pub fn open_porcelain(root: &Path) -> Option<Self> {
        Self::open_with_options(root, porcelain_options())
    }

    fn open_with_options(root: &Path, opts: gix::open::Options) -> Option<Self> {
        let common = hot::checkout_common(root)?;
        let repo = gix::open_opts(root, opts).ok()?;
        if repo.is_bare()
            || repo.workdir()?.canonicalize().ok()? != root.canonicalize().ok()?
            || repo.common_dir().canonicalize().ok()? != common.canonicalize().ok()?
        {
            return None;
        }
        Some(Self(repo))
    }

    /// Read through the already validated private admin directory, never a second
    /// lookup through a potentially changed checkout .git file.
    pub fn from_git_dir(dir: &Path) -> Option<Self> {
        let repo = gix::open_opts(dir, options().open_path_as_is(true)).ok()?;
        (repo.git_dir().canonicalize().ok()? == dir.canonicalize().ok()?).then_some(Self(repo))
    }

    /// Open an already validated linked-worktree admin directory paired with its worktree root.
    /// Does not read `<worktree>/.git`, so tampered worktree gitfiles are ignored.
    pub fn from_git_dir_with_worktree(admin: &Path, worktree: &Path) -> Option<Self> {
        Self::from_git_dir_with_worktree_opts(admin, worktree, porcelain_options())
    }

    /// Open an already validated admin directory paired with its worktree root,
    /// forcing `status.showUntrackedFiles=all` for callers requiring `--untracked-files=all`.
    pub fn from_git_dir_with_worktree_all_untracked(admin: &Path, worktree: &Path) -> Option<Self> {
        Self::from_git_dir_with_worktree_opts(admin, worktree, options())
    }

    fn from_git_dir_with_worktree_opts(
        admin: &Path,
        worktree: &Path,
        opts: gix::open::Options,
    ) -> Option<Self> {
        hot::check_worktree_admin(admin, worktree)?;
        let mut repo = gix::open_opts(admin, opts.open_path_as_is(true)).ok()?;
        if repo.git_dir().canonicalize().ok()? != admin.canonicalize().ok()? {
            return None;
        }
        repo.set_workdir(Some(worktree.to_owned())).ok()?;
        Some(Self(repo))
    }

    pub fn git_dir(&self) -> &Path {
        self.0.git_dir()
    }

    pub fn common_dir(&self) -> &Path {
        self.0.common_dir()
    }

    pub fn head(&self) -> Option<String> {
        Some(self.0.head().ok()?.id()?.to_string())
    }

    pub fn branch(&self) -> Option<String> {
        let name = self.0.head_name().ok()??;
        Some(
            name.as_bstr()
                .to_str()
                .ok()?
                .strip_prefix("refs/heads/")?
                .to_owned(),
        )
    }

    pub fn commit(&self, reference: &str) -> Option<String> {
        let spec = format!("{reference}^{{commit}}");
        Some(self.0.rev_parse_single(spec.as_str()).ok()?.to_string())
    }

    pub fn local_origin(&self) -> Option<String> {
        let url = self.0.config_snapshot().string("remote.origin.url")?;
        Some(url.to_str().ok()?.to_owned())
    }

    pub fn has_includes(&self) -> bool {
        let config = self.0.config_snapshot();
        ["include", "includeIf"]
            .iter()
            .any(|s| config.plumbing().sections_by_name(s).is_some())
    }

    /// First fetch URL, including repository-local url.*.insteadOf rewrites.
    pub fn fetch_origin(&self) -> Option<String> {
        let remote = self.0.try_find_remote("origin")?.ok()?;
        let url = remote.url(gix::remote::Direction::Fetch)?.to_bstring();
        Some(url.to_str().ok()?.to_owned())
    }

    /// The fields consumed by worktree list and membership checks, in Git's
    /// porcelain -z format. Keep primary first and never return a partial record.
    pub fn worktrees(&self, cap: usize, deadline: Instant) -> Option<(Vec<u8>, bool)> {
        hot::check_registry(self.common_dir(), deadline)?;
        let mut records = Vec::new();
        let mut size = 0;
        for repo in self.0.worktrees_including_main().ok()? {
            if Instant::now() >= deadline {
                return None;
            }
            let Some(record) = repo.ok().and_then(Self::worktree_record) else {
                continue;
            };
            size += record.len();
            if size > cap {
                return Some((records.concat(), true));
            }
            records.push(record.into_bytes());
        }
        if let Some((_, linked)) = records.split_first_mut() {
            linked.sort();
        }
        Some((records.concat(), false))
    }

    fn worktree_record(repo: gix::Repository) -> Option<String> {
        let path = repo.workdir()?.to_str()?;
        #[cfg(windows)]
        let path = path
            .strip_prefix(r"\\?\")
            .filter(|path| path.as_bytes().get(1) == Some(&b':'))
            .unwrap_or(path)
            .replace('\\', "/");
        let head = repo.head().ok()?;
        let id = head
            .id()
            .map(|id| id.to_string())
            .unwrap_or_else(|| repo.object_hash().null().to_string());
        let branch = match head.referent_name() {
            Some(name) => format!("branch {}", name.as_bstr().to_str().ok()?),
            None => "detached".to_owned(),
        };
        Some(format!("worktree {path}\0HEAD {id}\0{branch}\0\0"))
    }

    /// Recursive name-status -z, without rename detection. An incomplete result
    /// requires a full merge probe, never a guess that two commits are disjoint.
    pub fn name_status(
        &self,
        base: &str,
        tip: &str,
        cap: usize,
        deadline: Instant,
    ) -> Option<String> {
        use gix::object::tree::diff::Change;
        let tree = |hex: &str| {
            self.0
                .find_commit(gix::ObjectId::from_hex(hex.as_bytes()).ok()?)
                .ok()?
                .tree()
                .ok()
        };
        let (old, new) = (tree(base)?, tree(tip)?);
        let mut out = Vec::new();
        let mut complete = true;
        old.changes()
            .ok()?
            .options(|opts| {
                opts.track_path().track_rewrites(None);
            })
            .for_each_to_obtain_tree(&new, |change| {
                if change.entry_mode().is_tree() {
                    return Ok(ControlFlow::Continue(()));
                }
                let path = change.location();
                if out.len() + path.len() + 3 > cap || Instant::now() >= deadline {
                    complete = false;
                    return Ok(ControlFlow::Break(()));
                }
                let code = match change {
                    Change::Addition { .. } => b'A',
                    Change::Deletion { .. } => b'D',
                    Change::Modification {
                        previous_entry_mode,
                        entry_mode,
                        ..
                    } if previous_entry_mode.is_blob() != entry_mode.is_blob()
                        || previous_entry_mode.is_link() != entry_mode.is_link() =>
                    {
                        b'T'
                    }
                    Change::Modification { .. } => b'M',
                    Change::Rewrite { .. } => unreachable!("rewrite detection disabled"),
                };
                out.extend([code, 0]);
                out.extend_from_slice(path);
                out.push(0);
                Ok(ControlFlow::Continue(()))
            })
            .ok()?;
        (complete && Instant::now() < deadline).then(|| String::from_utf8(out).ok())?
    }

    /// Compare the given tree to the index and the index to disk. Revisit
    /// staged-then-edited files even when the second edit undoes the first.
    /// Unsupported cases return None so the indexer does a full sweep.
    pub fn status(&self, base: &str, untracked: bool, limit: usize) -> Option<Status> {
        use gix::status::{
            Item, UntrackedFiles, index_worktree::iter::Summary, tree_index::TrackRenames,
        };
        if self.has_includes()
            || self
                .0
                .config_snapshot()
                .plumbing()
                .sections_by_name("filter")
                .is_some()
        {
            return None;
        }
        let index = self.0.index().ok()?;
        if (untracked && index.entries().len() > limit)
            || index.entries().iter().any(|e| e.mode.is_submodule())
        {
            return None;
        }
        let tree = self
            .0
            .find_commit(gix::ObjectId::from_hex(base.as_bytes()).ok()?)
            .ok()?
            .tree_id()
            .ok()?
            .detach();
        let items = self
            .0
            .status(gix::progress::Discard)
            .ok()?
            .head_tree(tree)
            .index(index.clone().into())
            .tree_index_track_renames(TrackRenames::Disabled)
            .index_worktree_rewrites(None)
            .index_worktree_submodules(None)
            .untracked_files(if untracked {
                UntrackedFiles::Files
            } else {
                UntrackedFiles::None
            })
            .into_iter([])
            .ok()?;
        let mut result = Status::default();
        let mut untracked_paths = BTreeSet::new();
        if untracked {
            for e in index.entries() {
                result.live.insert(e.path(&index).to_str().ok()?.to_owned());
            }
        }
        for item in items {
            let item = item.ok()?;
            let path = item.location().to_str().ok()?.to_owned();
            match item {
                Item::TreeIndex(gix::diff::index::Change::Deletion { .. }) => {
                    result.deleted.insert(path);
                }
                Item::TreeIndex(_) => {
                    result.changed.insert(path);
                }
                Item::IndexWorktree(entry) => match entry.summary() {
                    None => continue,
                    Some(Summary::Conflict) => return None,
                    Some(Summary::Removed) => {
                        result.deleted.insert(path);
                    }
                    Some(Summary::Added) => {
                        result.live.insert(path.clone());
                        untracked_paths.insert(path);
                    }
                    Some(_) => {
                        result.changed.insert(path);
                    }
                },
            }
            if result.changed.len() + result.deleted.len() + untracked_paths.len() > limit {
                return None;
            }
        }
        result.changed.retain(|path| !result.deleted.contains(path));
        for path in untracked_paths {
            result.deleted.remove(&path);
            result.changed.insert(path);
        }
        Some(result)
    }
}

#[derive(Default)]
pub struct Status {
    pub changed: BTreeSet<String>,
    pub deleted: BTreeSet<String>,
    pub live: BTreeSet<String>,
}
