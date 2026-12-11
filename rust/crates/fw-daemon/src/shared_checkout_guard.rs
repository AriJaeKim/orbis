//! Refuses dangerous git operations (reset, checkout, rebase, clean, branch
//! switch) in a checkout that another active thread is still working in.
//! Pure functions only: callers resolve repository roots, project folders and
//! thread snapshots, then ask this module whether the checkout is idle.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! (`apps/server/src/git/sharedCheckoutGuard.ts`).
#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashSet};
use std::fmt;

/// Thread titles named individually in a refusal before the rest are counted.
pub const MAX_NAMED_TITLES: usize = 2;
/// Git command reported in a refusal.
pub const GUARDED_GIT_COMMAND: &str = "git checkout";

const PATH_SEPARATOR: char = '/';
const CURRENT_DIR: &str = ".";
const PARENT_DIR: &str = "..";
const UNC_PREFIX: &str = "//";
const WINDOWS_DRIVE_PREFIX_LEN: usize = 2;
const WINDOWS_DRIVE_ABS_LEN: usize = 3;

/// A thread as seen by the guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutThread {
    pub id: String,
    pub title: String,
    pub project_id: String,
    /// `None` for a thread working in its project's own checkout.
    pub worktree_path: Option<String>,
    /// `Some` while a run is preparing, starting, running or waiting.
    pub activity_run_status: Option<String>,
}

/// A project folder known to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutProject {
    pub id: String,
    pub workspace_root: String,
    pub tracked_folders: Vec<String>,
}

/// Refusal raised when a shared checkout still has active threads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedCheckoutError {
    pub operation: String,
    pub command: &'static str,
    pub cwd: String,
    pub detail: String,
}

impl fmt::Display for SharedCheckoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} failed in {}: {}",
            self.operation, self.cwd, self.detail
        )
    }
}

impl std::error::Error for SharedCheckoutError {}

/// Drops the leading slash of a `/C:/...` style drive path.
fn strip_slash_prefixed_windows_drive(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= WINDOWS_DRIVE_ABS_LEN
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
    {
        return path[1..].to_string();
    }
    path.to_string()
}

fn is_windows_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= WINDOWS_DRIVE_PREFIX_LEN
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == WINDOWS_DRIVE_PREFIX_LEN || matches!(bytes[2], b'/' | b'\\'))
}

fn is_unc(path: &str) -> bool {
    path.starts_with("\\\\") || path.starts_with(UNC_PREFIX)
}

/// Path of `path` relative to `root`: `Some(".")` when they are the same
/// directory, `None` when `path` is outside `root` or escapes it with `..`.
/// Windows drive paths compare case-insensitively and ignore slash direction.
pub fn workspace_relative_path(path: &str, root: &str) -> Option<String> {
    if root.is_empty() {
        return None;
    }
    let case_insensitive = is_windows_absolute(&strip_slash_prefixed_windows_drive(root))
        || (is_unc(root) && is_unc(path));
    let normalize = |value: &str| -> String {
        if case_insensitive {
            strip_slash_prefixed_windows_drive(&value.replace('\\', "/"))
        } else {
            value.to_string()
        }
    };
    let norm_path = normalize(path);
    let norm_root = normalize(root).trim_end_matches(PATH_SEPARATOR).to_string();
    let (cmp_path, cmp_root) = if case_insensitive {
        (norm_path.to_lowercase(), norm_root.to_lowercase())
    } else {
        (norm_path.clone(), norm_root.clone())
    };
    if cmp_path.trim_end_matches(PATH_SEPARATOR) == cmp_root {
        return Some(CURRENT_DIR.to_string());
    }
    let prefix = format!("{cmp_root}{PATH_SEPARATOR}");
    if !cmp_path.starts_with(&prefix) {
        return None;
    }
    let relative = norm_path
        .get(norm_root.len() + 1..)?
        .trim_start_matches(PATH_SEPARATOR)
        .to_string();
    // `/repo/../x` starts with the root but escapes it.
    let mut depth: i64 = 0;
    for segment in relative.split(PATH_SEPARATOR) {
        if segment == PARENT_DIR {
            depth -= 1;
        } else if !segment.is_empty() && segment != CURRENT_DIR {
            depth += 1;
        }
        if depth < 0 {
            return None;
        }
    }
    Some(relative)
}

/// True when both paths name the same directory.
pub fn same_path(left: &str, right: &str) -> bool {
    workspace_relative_path(left, right).as_deref() == Some(CURRENT_DIR)
}

/// True when `candidate` lies strictly below `parent`.
pub fn is_strictly_inside(candidate: &str, parent: &str) -> bool {
    matches!(workspace_relative_path(candidate, parent), Some(rel) if rel != CURRENT_DIR)
}

/// Threads with an active run whose working directory is one of
/// `checkout_paths`, or whose project is in `project_ids` and that run in the
/// project's own checkout (no worktree).
pub fn busy_threads_in_checkout<'a>(
    checkout_paths: &[String],
    project_ids: &HashSet<String>,
    threads: &'a [CheckoutThread],
) -> Vec<&'a CheckoutThread> {
    threads
        .iter()
        .filter(|thread| {
            if thread.activity_run_status.is_none() {
                return false;
            }
            match &thread.worktree_path {
                None => project_ids.contains(&thread.project_id),
                Some(path) => checkout_paths.iter().any(|c| same_path(path, c)),
            }
        })
        .collect()
}

/// Human-readable refusal text naming up to [`MAX_NAMED_TITLES`] threads.
pub fn describe_busy_checkout(titles: &[String]) -> String {
    let quoted: Vec<String> = titles.iter().map(|t| format!("'{t}'")).collect();
    let names = if quoted.len() <= MAX_NAMED_TITLES {
        quoted.join(" and ")
    } else {
        format!(
            "{} and {} more",
            quoted[..MAX_NAMED_TITLES].join(", "),
            quoted.len() - MAX_NAMED_TITLES
        )
    };
    let single = quoted.len() == 1;
    format!(
        "{names} {} still working in this checkout. Wait for {} to finish, or use a worktree for a separate branch.",
        if single { "is" } else { "are" },
        if single { "it" } else { "them" },
    )
}

/// Project ids whose folders share the checkout named by `checkout_paths`.
///
/// `repository_root` resolves a folder to its git root (`None` when it is not
/// a repository); `root` is the checkout's own repository root, if known.
pub fn matching_project_ids(
    checkout_paths: &[String],
    root: Option<&str>,
    projects: &[CheckoutProject],
    repository_root: &dyn Fn(&str) -> Option<String>,
) -> HashSet<String> {
    let matches_checkout = |folder: &str| checkout_paths.iter().any(|c| same_path(folder, c));
    let mut ids = HashSet::new();
    for project in projects {
        let paths: Vec<&str> = std::iter::once(project.workspace_root.as_str())
            .chain(project.tracked_folders.iter().map(String::as_str))
            .collect();
        if paths.iter().any(|p| matches_checkout(p)) {
            ids.insert(project.id.clone());
            continue;
        }
        let Some(root) = root else { continue };
        // A project folder inside the checkout shares it unless it is its own nested repository.
        let shares = paths.iter().any(|folder| {
            is_strictly_inside(folder, root)
                && repository_root(folder).is_some_and(|r| same_path(&r, root))
        });
        if shares {
            ids.insert(project.id.clone());
        }
    }
    ids
}

/// Inputs for [`assert_checkout_idle`], already resolved by the caller.
#[derive(Debug, Clone)]
pub struct CheckoutIdleInput<'a> {
    pub operation: &'a str,
    pub cwd: &'a str,
    /// Git repository root of `cwd`, when it could be resolved.
    pub repository_root: Option<&'a str>,
    /// Project folders recorded by task folders sitting beside or above a checkout.
    pub task_project_paths: &'a [String],
    pub projects: &'a [CheckoutProject],
    /// Live and archived threads; archiving does not stop a run.
    pub threads: &'a [CheckoutThread],
}

/// Switching a shared checkout's ref moves every thread working in it,
/// mid-turn included. Errors when any of them still has an active run.
pub fn assert_checkout_idle(
    input: &CheckoutIdleInput<'_>,
    repository_root: &dyn Fn(&str) -> Option<String>,
) -> Result<(), SharedCheckoutError> {
    // `git checkout` from a subdirectory moves the whole checkout; records may hold either spelling.
    let mut checkout_paths = vec![input.cwd.to_string()];
    if let Some(root) = input.repository_root
        && root != input.cwd
    {
        checkout_paths.push(root.to_string());
    }
    let thread_paths: Vec<String> = checkout_paths
        .iter()
        .chain(input.task_project_paths.iter())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let project_ids = matching_project_ids(
        &checkout_paths,
        input.repository_root,
        input.projects,
        repository_root,
    );
    let busy = busy_threads_in_checkout(&thread_paths, &project_ids, input.threads);
    let mut seen = HashSet::new();
    let titles: Vec<String> = busy
        .iter()
        .filter(|t| seen.insert(t.id.as_str()))
        .map(|t| t.title.clone())
        .collect();
    if titles.is_empty() {
        return Ok(());
    }
    Err(SharedCheckoutError {
        operation: input.operation.to_string(),
        command: GUARDED_GIT_COMMAND,
        cwd: input.cwd.to_string(),
        detail: describe_busy_checkout(&titles),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(title: &str) -> CheckoutThread {
        CheckoutThread {
            id: title.to_string(),
            title: title.to_string(),
            project_id: "project-a".to_string(),
            worktree_path: None,
            activity_run_status: Some("running".to_string()),
        }
    }

    fn in_worktree(title: &str, path: &str) -> CheckoutThread {
        CheckoutThread {
            worktree_path: Some(path.to_string()),
            ..thread(title)
        }
    }

    fn idle(mut t: CheckoutThread) -> CheckoutThread {
        t.activity_run_status = None;
        t
    }

    fn project(id: &str, root: &str, tracked: &[&str]) -> CheckoutProject {
        CheckoutProject {
            id: id.to_string(),
            workspace_root: root.to_string(),
            tracked_folders: tracked.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn ids(items: &[&str]) -> HashSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn titles(busy: Vec<&CheckoutThread>) -> Vec<String> {
        busy.into_iter().map(|t| t.title.clone()).collect()
    }

    #[test]
    fn relative_path_basics() {
        assert_eq!(
            workspace_relative_path("/repo", "/repo").as_deref(),
            Some(".")
        );
        assert_eq!(
            workspace_relative_path("/repo/", "/repo").as_deref(),
            Some(".")
        );
        assert_eq!(
            workspace_relative_path("/repo/a/b", "/repo").as_deref(),
            Some("a/b")
        );
        assert_eq!(workspace_relative_path("/repository", "/repo"), None);
        assert_eq!(workspace_relative_path("/other", "/repo"), None);
        assert_eq!(workspace_relative_path("/repo", ""), None);
    }

    #[test]
    fn relative_path_rejects_escapes() {
        assert_eq!(workspace_relative_path("/repo/../x", "/repo"), None);
        assert_eq!(
            workspace_relative_path("/repo/a/../b", "/repo").as_deref(),
            Some("a/../b")
        );
    }

    #[test]
    fn windows_paths_compare_case_insensitively() {
        assert!(same_path("C:\\Repo", "c:/repo"));
        assert!(same_path("/C:/Repo/", "c:\\repo"));
        assert!(is_strictly_inside("C:\\Repo\\sub", "c:/repo"));
        assert!(!is_strictly_inside("D:\\Repo\\sub", "c:/repo"));
    }

    #[test]
    fn posix_paths_are_case_sensitive() {
        assert!(!same_path("/Repo", "/repo"));
        assert!(!is_strictly_inside("/repo", "/repo"));
        assert!(is_strictly_inside("/repo/a", "/repo"));
    }

    #[test]
    fn finds_running_local_threads_in_project_root() {
        let threads = vec![
            thread("local running"),
            idle(thread("local idle")),
            in_worktree("worktree running", "/worktrees/a"),
            CheckoutThread {
                project_id: "project-b".to_string(),
                ..thread("other project")
            },
        ];
        let busy = busy_threads_in_checkout(&["/repo".to_string()], &ids(&["project-a"]), &threads);
        assert_eq!(titles(busy), vec!["local running"]);
    }

    #[test]
    fn finds_running_threads_sharing_a_worktree() {
        let mut waiting = in_worktree("same worktree", "/worktrees/a");
        waiting.activity_run_status = Some("waiting".to_string());
        let threads = vec![
            waiting,
            in_worktree("other worktree", "/worktrees/b"),
            thread("local running"),
        ];
        let busy =
            busy_threads_in_checkout(&["/worktrees/a".to_string()], &HashSet::new(), &threads);
        assert_eq!(titles(busy), vec!["same worktree"]);
    }

    #[test]
    fn describes_one_two_and_many_threads() {
        let one = describe_busy_checkout(&["a".to_string()]);
        assert_eq!(
            one,
            "'a' is still working in this checkout. Wait for it to finish, or use a worktree for a separate branch."
        );
        let two = describe_busy_checkout(&["a".to_string(), "b".to_string()]);
        assert!(two.starts_with("'a' and 'b' are still working"));
        assert!(two.contains("Wait for them to finish"));
        let many: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
        assert!(describe_busy_checkout(&many).starts_with("'a', 'b' and 2 more are still working"));
    }

    fn no_repo(_: &str) -> Option<String> {
        None
    }

    fn run(
        cwd: &str,
        root: Option<&str>,
        projects: &[CheckoutProject],
        threads: &[CheckoutThread],
        resolver: &dyn Fn(&str) -> Option<String>,
    ) -> Result<(), SharedCheckoutError> {
        assert_checkout_idle(
            &CheckoutIdleInput {
                operation: "git.checkout",
                cwd,
                repository_root: root,
                task_project_paths: &[],
                projects,
                threads,
            },
            resolver,
        )
    }

    #[test]
    fn refuses_when_a_project_thread_runs_in_the_checkout() {
        let projects = [project("project-a", "/repo", &[])];
        let err = run(
            "/repo",
            Some("/repo"),
            &projects,
            &[thread("local running")],
            &no_repo,
        )
        .unwrap_err();
        assert_eq!(err.command, "git checkout");
        assert_eq!(err.operation, "git.checkout");
        assert!(err.detail.contains("'local running'"));
        assert!(err.to_string().contains("git.checkout failed in /repo"));
    }

    #[test]
    fn allows_idle_checkout() {
        let projects = [project("project-a", "/repo", &[])];
        assert!(
            run(
                "/repo",
                Some("/repo"),
                &projects,
                &[idle(thread("quiet"))],
                &no_repo
            )
            .is_ok()
        );
        assert!(run("/repo", Some("/repo"), &projects, &[], &no_repo).is_ok());
    }

    #[test]
    fn subdirectory_cwd_uses_repository_root() {
        let projects = [project("project-a", "/repo", &[])];
        let err = run(
            "/repo/sub",
            Some("/repo"),
            &projects,
            &[thread("working on api")],
            &no_repo,
        )
        .unwrap_err();
        assert!(err.detail.contains("'working on api'"));
    }

    #[test]
    fn tracked_folder_project_shares_checkout() {
        let projects = [project("project-tracked", "/workspace", &["/repo"])];
        let mut t = thread("tracked running");
        t.project_id = "project-tracked".to_string();
        assert!(run("/repo", Some("/repo"), &projects, &[t], &no_repo).is_err());
    }

    #[test]
    fn nested_project_shares_unless_own_repository() {
        let projects = [
            project("project-nested", "/repo/packages/app", &[]),
            project("project-child", "/repo/child", &[]),
        ];
        let resolver = |p: &str| {
            if p.starts_with("/repo/child") {
                Some("/repo/child".to_string())
            } else {
                Some("/repo".to_string())
            }
        };
        let mut nested = thread("nested running");
        nested.project_id = "project-nested".to_string();
        assert!(run("/repo", Some("/repo"), &projects, &[nested], &resolver).is_err());
        let mut child = thread("child running");
        child.project_id = "project-child".to_string();
        assert!(run("/repo", Some("/repo"), &projects, &[child], &resolver).is_ok());
    }

    #[test]
    fn unresolvable_root_only_matches_exact_folders() {
        let projects = [project("project-nested", "/repo/packages/app", &[])];
        let mut nested = thread("nested running");
        nested.project_id = "project-nested".to_string();
        assert!(run("/repo", None, &projects, &[nested], &no_repo).is_ok());
    }

    #[test]
    fn worktree_thread_in_task_project_path_is_busy() {
        let threads = [in_worktree("task thread", "/projects/main")];
        let task_paths = vec!["/projects/main".to_string()];
        let err = assert_checkout_idle(
            &CheckoutIdleInput {
                operation: "git.reset",
                cwd: "/projects/main/task-1",
                repository_root: Some("/projects/main/task-1"),
                task_project_paths: &task_paths,
                projects: &[],
                threads: &threads,
            },
            &no_repo,
        )
        .unwrap_err();
        assert!(err.detail.contains("'task thread'"));
    }

    #[test]
    fn duplicate_threads_are_named_once() {
        let projects = [project("project-a", "/repo", &[])];
        let threads = [thread("dup"), thread("dup")];
        let err = run("/repo", Some("/repo"), &projects, &threads, &no_repo).unwrap_err();
        assert!(err.detail.starts_with("'dup' is still working"));
    }

    #[test]
    fn many_busy_threads_are_summarized() {
        let projects = [project("project-a", "/repo", &[])];
        let threads = [thread("one"), thread("two"), thread("three")];
        let err = run("/repo", Some("/repo"), &projects, &threads, &no_repo).unwrap_err();
        assert!(
            err.detail
                .starts_with("'one', 'two' and 1 more are still working")
        );
    }
}
