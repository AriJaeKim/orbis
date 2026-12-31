//! Resolve queue repository names only against the startup allowlist. The queue
//! cannot select an arbitrary repository, root, base ref or cleanup target.
use super::{WorktreeError, WorktreeInfo, WorktreeService, git, validation::path_for_git};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[derive(Default, Clone)]
pub(crate) struct RefillRepos {
    known: Option<Arc<Repositories>>,
    #[cfg(test)]
    unverified: bool,
}

struct Repositories {
    service: Arc<WorktreeService>,
    entries: Vec<(PathBuf, Option<String>)>,
}

pub(crate) struct RefillPlan {
    service: Arc<WorktreeService>,
    repo: PathBuf,
    expected_slug: Option<String>,
    id: String,
    pub path: String,
    pub branch: String,
    requested: bool,
    head: Option<String>,
}

fn origin(repo: &Path) -> Option<String> {
    let reader = fw_core::git_read::Repository::open(repo)?;
    if !reader.has_includes() {
        return reader.fetch_origin().filter(|url| url.len() < 4096);
    }
    // Git's conditional include rules affect both URL selection and rewriting.
    let mut cmd = git::git_command(repo);
    cmd.args(["remote", "get-url", "origin"]);
    let out = git::run_git_bounded_with_timeout(cmd, 4096, 1024, Duration::from_secs(2)).ok()?;
    (out.status.success() && !out.stdout_truncated).then_some(())?;
    Some(std::str::from_utf8(&out.stdout).ok()?.trim().to_owned())
}

fn slug(repo: &Path) -> Option<String> {
    let url = origin(repo)?.to_ascii_lowercase();
    let name = [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .iter()
    .find_map(|prefix| url.strip_prefix(prefix))?
    .trim_end_matches('/')
    .trim_end_matches(".git");
    crate::repo_updater::validate_repo_slug(name).then(|| name.to_owned())
}

fn local_name(path: &Path) -> Option<String> {
    Some(
        path_for_git(path)
            .to_str()?
            .replace('\\', "/")
            .to_ascii_lowercase(),
    )
}

impl RefillRepos {
    pub fn new(service: Arc<WorktreeService>) -> Self {
        if service.worktree_root().components().any(|p| {
            p.as_os_str()
                .eq_ignore_ascii_case(std::ffi::OsStr::new("Documents"))
        }) {
            return Self::default();
        }
        let entries = service
            .project_paths()
            .iter()
            .map(|p| (p.clone(), slug(p)))
            .collect();
        Self {
            known: Some(Arc::new(Repositories { service, entries })),
            #[cfg(test)]
            unverified: false,
        }
    }

    /// Accepts any checkout, for scheduler tests that do not cover ownership.
    #[cfg(test)]
    pub fn unverified() -> Self {
        Self { known: None, unverified: true }
    }

    fn resolve(&self, key: &str) -> Option<(&Repositories, &PathBuf, Option<&str>)> {
        let repos = self.known.as_ref()?;
        let key = key.replace('\\', "/");
        let mut matches = repos.entries.iter().filter(|(path, name)| {
            name.as_ref() == Some(&key) || local_name(path).as_ref() == Some(&key)
        });
        let (repo, name) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some((repos, repo, name.as_deref()))
    }

    pub fn owns(&self, key: &str, path: &Path) -> bool {
        let Some((repos, repo, expected)) = self.resolve(key) else {
            return false;
        };
        let Ok(root) = super::validation::validate_existing_safe_dir(path, "worktree") else {
            return false;
        };
        let timeout = repos.service.git_timeout();
        let Ok(common) = git::resolve_repo_common_git_dir(repo, timeout) else {
            return false;
        };
        git::verify_repo_root(&root, timeout).is_ok()
            && git::resolve_repo_common_git_dir(&root, timeout).is_ok_and(|dir| dir == common)
            && slug(&root).as_deref() == expected
            && (root == *repo || slug(repo).as_deref() == expected)
    }

    pub fn matches_checkout(
        &self,
        key: &str,
        path: &Path,
        branch: Option<&str>,
        head: Option<&str>,
        pr: bool,
    ) -> bool {
        #[cfg(test)]
        if self.unverified {
            return true;
        }
        (!pr || branch.is_some())
            && self.owns(key, path)
            && branch.is_none_or(|name| {
                super::validate_branch_name(name).is_ok()
                    && fw_core::git_read::Repository::open(path)
                        .and_then(|repo| repo.branch()).as_deref() == Some(name)
            })
            && head.is_none_or(|sha| {
                fw_core::git_read::Repository::open(path).and_then(|repo| repo.commit("HEAD"))
                    .is_some_and(|tip| tip.eq_ignore_ascii_case(sha))
            })
    }

    pub fn plan(
        &self,
        key: &str,
        item: &str,
        branch: Option<&str>,
        head: Option<&str>,
        pr: bool,
    ) -> Option<RefillPlan> {
        let (repos, repo, expected) = self.resolve(key)?;
        if pr && branch.is_none() {
            return None;
        }
        if let Some(name) = branch {
            super::validate_branch_name(name).ok()?;
        }
        if let Some(sha) = head {
            (matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()))
                .then_some(())?;
        }
        let id = format!("refill-{item}");
        let path = path_for_git(repos.service.worktree_root())
            .join(&id)
            .to_str()?
            .to_owned();
        Some(RefillPlan {
            service: repos.service.clone(),
            repo: repo.clone(),
            expected_slug: expected.map(str::to_owned),
            id,
            path,
            branch: branch.map_or_else(|| format!("refill/{item}"), str::to_owned),
            requested: branch.is_some(),
            head: head.map(str::to_ascii_lowercase),
        })
    }
}

impl RefillPlan {
    pub fn create(&self) -> Result<WorktreeInfo, WorktreeError> {
        let repo = path_for_git(&self.repo);
        if slug(&repo) != self.expected_slug {
            return Err(WorktreeError::Conflict("repository changed".into()));
        }
        let reader = fw_core::git_read::Repository::open(&repo)
            .ok_or_else(|| WorktreeError::Conflict("repository changed".into()))?;
        let resolve = |r: &str| reader.commit(r);
        if self.requested {
            let local = resolve(&format!("refs/heads/{}", self.branch));
            let tip = local
                .clone()
                .or_else(|| resolve(&format!("refs/remotes/origin/{}", self.branch)))
                .ok_or_else(|| WorktreeError::Conflict("missing requested branch".into()))?;
            if self.head.as_ref().is_some_and(|sha| *sha != tip) {
                return Err(WorktreeError::Conflict("requested branch changed".into()));
            }
            let info = self.service.checkout_branch(
                &self.id,
                &self.branch,
                local.is_none().then_some(tip.as_str()),
                Some(&repo),
            )?;
            if info.head_sha != tip {
                self.rollback(&info)?;
                return Err(WorktreeError::Conflict("requested branch moved".into()));
            }
            return Ok(info);
        }
        let base = self
            .head
            .clone()
            .or_else(|| {
                [
                    "refs/remotes/origin/dev",
                    "refs/remotes/origin/HEAD",
                    "refs/heads/main",
                    "refs/heads/master",
                    "HEAD",
                ]
                .iter()
                .find_map(|r| resolve(r))
            })
            .ok_or_else(|| WorktreeError::Conflict("missing refill base".into()))?;
        self.service
            .create(&self.id, &self.branch, Some(&base), Some(&repo))
    }

    // Keep another owner's work on any doubt. Delete the new ref only if its
    // value is still exactly the commit returned by this attempt's create.
    pub fn rollback(&self, info: &WorktreeInfo) -> Result<(), WorktreeError> {
        let (root, repo) = self
            .service
            .resolve_repository(Some(&path_for_git(&self.repo)))?;
        super::validation::validate_removal_root(&root)?;
        let target = root.join(&self.id);
        let timeout = self.service.git_timeout();
        super::lifecycle::with_lifecycle_workspace(
            &repo,
            &target,
            self.service.bridge_db.as_deref(),
            || {
                let out = git::read_worktree_registry(&repo, timeout)?;
                if !git::parse_worktree_list_z(&out.stdout, out.stdout_truncated)
                    .into_iter()
                    .any(|(p, head, branch)| {
                        head == info.head_sha
                            && branch.as_ref() == Some(&info.branch)
                            && std::fs::canonicalize(p).is_ok_and(|path| path == target)
                    })
                {
                    return Err(WorktreeError::Conflict("refill checkout changed".into()));
                }
                super::lifecycle::remove_worktree_locked(
                    &repo, &root, &target, &self.id, false, timeout,
                )?;
                // Requested refs belong to the operator, even after launch failure.
                if self.requested {
                    return Ok(());
                }
                let mut cmd = git::git_command(&repo);
                cmd.args([
                    "update-ref",
                    "--no-deref",
                    "-d",
                    &format!("refs/heads/{}", info.branch),
                    &info.head_sha,
                ]);
                if !git::run_git_bounded_with_timeout(cmd, 1024, 1024, timeout)?
                    .status
                    .success()
                {
                    return Err(WorktreeError::Conflict("refill branch changed".into()));
                }
                Ok(())
            },
        )
    }
}
