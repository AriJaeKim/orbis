//! Resolve queue repository names only against the startup allowlist. The queue
//! cannot select an arbitrary repository, root, base ref or cleanup target.
use super::{WorktreeError, WorktreeInfo, WorktreeService, git, validation::path_for_git};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[derive(Default, Clone)]
pub(crate) struct RefillRepos(Option<Arc<Repositories>>);

struct Repositories {
    service: Arc<WorktreeService>,
    entries: Vec<(PathBuf, Option<String>)>,
}

pub(crate) struct RefillPlan {
    service: Arc<WorktreeService>,
    repo: PathBuf,
    key: String,
    id: String,
    pub path: String,
    pub branch: String,
}

fn probe(repo: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = git::git_command(repo);
    cmd.args(args);
    let out = git::run_git_bounded_with_timeout(cmd, 4096, 1024, Duration::from_secs(2)).ok()?;
    (out.status.success() && !out.stdout_truncated).then_some(())?;
    Some(std::str::from_utf8(&out.stdout).ok()?.trim().to_owned())
}

fn slug(repo: &Path) -> Option<String> {
    let url = probe(repo, &["remote", "get-url", "origin"])?.to_ascii_lowercase();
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
        Self(Some(Arc::new(Repositories { service, entries })))
    }

    pub fn plan(&self, key: &str, item: &str) -> Option<RefillPlan> {
        let repos = self.0.as_ref()?;
        let key = key.replace('\\', "/");
        let mut matches = repos.entries.iter().filter(|(path, name)| {
            name.as_ref() == Some(&key) || local_name(path).as_ref() == Some(&key)
        });
        let (repo, _) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let id = format!("refill-{item}");
        let path = path_for_git(repos.service.worktree_root())
            .join(&id)
            .to_str()?
            .to_owned();
        Some(RefillPlan {
            service: repos.service.clone(),
            repo: repo.clone(),
            key,
            id,
            path,
            branch: format!("refill/{item}"),
        })
    }
}

impl RefillPlan {
    pub fn create(&self) -> Result<WorktreeInfo, WorktreeError> {
        let repo = path_for_git(&self.repo);
        if local_name(&repo).as_ref() != Some(&self.key) && slug(&repo).as_ref() != Some(&self.key)
        {
            return Err(WorktreeError::Conflict("repository changed".into()));
        }
        let base = [
            "refs/remotes/origin/dev",
            "refs/remotes/origin/HEAD",
            "refs/heads/main",
            "refs/heads/master",
            "HEAD",
        ]
        .iter()
        .find_map(|r| {
            probe(
                &repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{r}^{{commit}}"),
                ],
            )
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
