//! Admission checks for Git operations against checkouts used by active threads.
//!
//! Portions derived from `pingdotgg/t3code` (MIT), `git/sharedCheckoutGuard.ts`.
//! Copyright (c) 2026 T3 Tools Inc. See NOTICE.

#![forbid(unsafe_code)]

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs, io,
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Clone, Copy)]
pub struct ActiveCheckout<'a> {
    pub thread_id: &'a str,
    pub checkout_root: &'a Path,
}

#[derive(Debug)]
pub enum CheckoutDenial {
    Busy { conflicting_thread_ids: Vec<String> },
    PathResolution { path: PathBuf, error: io::Error },
}

impl std::fmt::Display for CheckoutDenial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy {
                conflicting_thread_ids,
            } => write!(
                f,
                "checkout is in use by active thread(s): {}",
                conflicting_thread_ids.join(", ")
            ),
            Self::PathResolution { path, error } => {
                write!(
                    f,
                    "failed to resolve checkout path {}: {error}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for CheckoutDenial {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Busy { .. } => None,
            Self::PathResolution { error, .. } => Some(error),
        }
    }
}

/// Checks a resolved Git builtin and its arguments (without `git` or global options).
/// Supply checkout roots even when a Git command is run from a subdirectory. This
/// operates on a snapshot of active threads. Callers must coordinate changes to
/// that snapshot with the Git operation if new threads can start concurrently.
/// Callers also control Git configuration and any external diff drivers or pagers.
pub fn check_shared_checkout_operation(
    checkout_root: &Path,
    requesting_thread_id: &str,
    git_args: &[&str],
    active_checkouts: &[ActiveCheckout<'_>],
) -> Result<(), CheckoutDenial> {
    if read_only(git_args) {
        return Ok(());
    }
    let mut others = active_checkouts
        .iter()
        .filter(|checkout| checkout.thread_id != requesting_thread_id)
        .peekable();
    if others.peek().is_none() {
        return Ok(());
    }

    let key = |path: &Path| {
        canonicalize_nearest_ancestor(path)
            .map(|p| workspace_path_components(&p))
            .map_err(|error| CheckoutDenial::PathResolution {
                path: path.to_owned(),
                error,
            })
    };
    let target = key(checkout_root)?;
    let mut conflicts = BTreeSet::new();
    let mut unresolved = None;
    for checkout in others {
        match key(checkout.checkout_root) {
            Ok(other) if target.starts_with(&other) || other.starts_with(&target) => {
                conflicts.insert(checkout.thread_id);
            }
            Ok(_) => {}
            Err(error) => {
                unresolved.get_or_insert(error);
            }
        }
    }
    if !conflicts.is_empty() {
        return Err(CheckoutDenial::Busy {
            conflicting_thread_ids: conflicts.into_iter().map(str::to_owned).collect(),
        });
    }
    unresolved.map_or(Ok(()), Err)
}

fn read_only(args: &[&str]) -> bool {
    match args {
        ["status" | "rev-parse", ..] => true,
        ["diff" | "log" | "show", rest @ ..] => {
            !rest.iter().take_while(|arg| **arg != "--").any(|arg| {
                let flag = arg.split_once('=').map_or(*arg, |(key, _)| key);
                flag.starts_with("--")
                    && ["--output", "--ext-diff", "--textconv"]
                        .iter()
                        .any(|option| option.starts_with(flag))
            })
        }
        ["branch"] => true,
        ["branch", "--list", rest @ ..] => rest.iter().take_while(|arg| **arg != "--").all(|arg| {
            !arg.starts_with('-')
                || matches!(
                    *arg,
                    "--all" | "--remotes" | "-a" | "-r" | "--verbose" | "-v" | "-vv"
                )
                || arg.starts_with("--sort=")
                || arg.starts_with("--format=")
        }),
        // Alias expansion and global options belong to the caller. Treat all
        // commands outside the read-only allowlist as potentially mutating.
        _ => false,
    }
}

/// Resolves filesystem aliases, even for a destination that has not been created.
pub fn canonicalize_nearest_ancestor(path: &Path) -> io::Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty checkout path",
        ));
    }
    let absolute = std::path::absolute(path)?;
    let mut ancestor = absolute.as_path();
    let mut suffix = Vec::new();
    loop {
        match fs::canonicalize(ancestor) {
            Ok(mut resolved) => {
                for part in suffix.into_iter().rev() {
                    if part == ".." {
                        resolved.pop();
                    } else {
                        resolved.push(part);
                    }
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // A dangling symlink is an existing entry whose destination is
                // unknown. Keep the error instead of treating it as a new path.
                match fs::symlink_metadata(ancestor) {
                    Err(missing) if missing.kind() == io::ErrorKind::NotFound => {}
                    Err(other) => return Err(other),
                    Ok(_) => return Err(error),
                }
                let Some(parent) = ancestor.parent() else {
                    return Err(error);
                };
                if let Some(part) = ancestor.components().next_back() {
                    suffix.push(part.as_os_str());
                }
                ancestor = parent;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Comparison key shared by the checkout guard and workspace reservations.
/// Keep components separate so that sibling names with a shared prefix do not overlap.
pub fn workspace_path_components(path: &Path) -> Vec<OsString> {
    let root_components = path
        .components()
        .take_while(|c| matches!(c, Component::RootDir | Component::Prefix(_)))
        .count();
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.len() > root_components {
                    parts.pop();
                }
            }
            other => {
                let part = other.as_os_str();
                #[cfg(windows)]
                let part = part.to_str().map_or_else(
                    || part.to_os_string(),
                    |part| OsString::from(part.to_uppercase()),
                );
                #[cfg(not(windows))]
                let part = part.to_os_string();
                parts.push(part);
            }
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(args: &[&str]) -> Result<(), CheckoutDenial> {
        let root = std::env::current_dir().unwrap();
        check_shared_checkout_operation(
            &root,
            "self",
            args,
            &[ActiveCheckout {
                thread_id: "other",
                checkout_root: &root,
            }],
        )
    }

    #[test]
    fn shared_checkout_allows_read_only_operations() {
        for args in [
            &["status", "--porcelain"][..],
            &["diff", "--", "--output"],
            &["log", "-p"],
            &["rev-parse", "HEAD"],
            &["show", "HEAD"],
            &["branch", "--list", "feat/*"],
            &["branch"],
        ] {
            assert!(check(args).is_ok(), "{args:?}");
        }
    }

    #[test]
    fn shared_checkout_refuses_mutations_and_unclassified_commands() {
        for args in [
            &["reset", "--hard"][..],
            &["checkout", "--", "README.md"],
            &["clean", "-fd"],
            &["rebase", "main"],
            &["branch", "-D", "old"],
            &["branch", "--list", "-D", "old"],
            &["switch", "main"],
            &["merge", "feat"],
            &["cherry-pick", "HEAD"],
            &["stash", "drop"],
            &["stash", "pop"],
            &["diff", "HEAD", "--output=patch"],
            &["diff", "--ext-diff"],
            &["show", "--textconv"],
            &["unknown-alias"],
        ] {
            assert!(
                matches!(check(args), Err(CheckoutDenial::Busy { conflicting_thread_ids })
                    if conflicting_thread_ids == ["other"]),
                "{args:?}"
            );
        }
    }

    #[test]
    fn reports_unique_overlapping_threads_including_parents_and_children() {
        let base = std::env::current_dir().unwrap();
        let root = base.join("checkout");
        let child = root.join("future/child");
        let sibling = base.join("checkout-other");
        let scopes = [
            ("self", root.as_path()),
            ("parent", base.as_path()),
            ("same", root.as_path()),
            ("child", child.as_path()),
            ("child", child.as_path()),
            ("sibling", sibling.as_path()),
        ];
        let active = scopes.map(|(thread_id, checkout_root)| ActiveCheckout {
            thread_id,
            checkout_root,
        });
        let result = check_shared_checkout_operation(&root, "self", &["switch"], &active);
        assert!(
            matches!(result, Err(CheckoutDenial::Busy { conflicting_thread_ids })
                if conflicting_thread_ids == ["child", "parent", "same"])
        );
        assert!(
            check_shared_checkout_operation(&root, "self", &["switch"], &[active[0], active[5]])
                .is_ok()
        );
    }

    #[test]
    fn normalization_resolves_missing_tails_with_parent_components() {
        let root = std::env::current_dir().unwrap();
        assert_eq!(
            canonicalize_nearest_ancestor(&root.join("future-dir/../checkout")).unwrap(),
            fs::canonicalize(root).unwrap().join("checkout"),
        );
    }

    #[test]
    fn unknown_checkout_path_denies_mutation_only() {
        let root = std::env::current_dir().unwrap();
        let active = [ActiveCheckout {
            thread_id: "other",
            checkout_root: Path::new(""),
        }];
        assert!(matches!(
            check_shared_checkout_operation(&root, "self", &["merge"], &active),
            Err(CheckoutDenial::PathResolution { .. })
        ));
        assert!(check_shared_checkout_operation(&root, "self", &["status"], &active).is_ok());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn canonicalization_resolves_symlink_ancestors() {
        let link = Path::new("/proc/self/cwd");
        let root = std::env::current_dir().unwrap();
        assert_eq!(
            canonicalize_nearest_ancestor(&link.join("future")).unwrap(),
            canonicalize_nearest_ancestor(&root.join("future")).unwrap(),
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_checkout_matching_ignores_case_in_missing_suffixes() {
        let root = std::env::current_dir().unwrap();
        let upper = root.join("FUTURE-É");
        let lower = root.join("future-é/child");
        let active = [ActiveCheckout {
            thread_id: "other",
            checkout_root: &lower,
        }];
        assert!(matches!(
            check_shared_checkout_operation(&upper, "self", &["switch"], &active),
            Err(CheckoutDenial::Busy { .. })
        ));
    }
}
