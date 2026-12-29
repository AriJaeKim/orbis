//! Portable GitHub repository identity, read from one checkout's local Git metadata.
//! Nothing here fetches, runs hooks or asks a credential helper.

use fw_core::{commit_pin::SourceRepo, git_read::Repository};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    time::{Duration, Instant},
};

const HOST: &str = "github.com";
const MAX_WORKTREE_BYTES: usize = 256 * 1024;
const WORKTREE_DEADLINE: Duration = Duration::from_millis(500);

/// `github.com/owner/repo` for a GitHub remote URL. Credentials, other hosts, ports,
/// queries, fragments, traversal and encoded separators are refused.
pub(crate) fn from_remote(raw: &str) -> Option<String> {
    let ssh = raw
        .strip_prefix("ssh://git@")
        .and_then(|rest| rest.split_once('/'))
        .or_else(|| raw.strip_prefix("git@").and_then(|rest| rest.split_once(':')));
    let key = match ssh {
        Some((host, path)) if host.eq_ignore_ascii_case(HOST) => {
            SourceRepo::parse(&format!("https://{HOST}/{path}"))
        }
        Some(_) => None,
        None => SourceRepo::parse(raw),
    }?;
    let key = key.match_key().strip_prefix("https://")?;
    key.strip_prefix(HOST)?.starts_with('/').then(|| key.to_owned())
}

/// A stated repository: the portable form, or any remote URL accepted above.
pub(crate) fn canonical(raw: &str) -> Option<String> {
    if raw.contains(':') { from_remote(raw) } else { from_remote(&format!("https://{raw}")) }
}

/// What one checkout says about its own identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    /// The canonical origin, when it is one trusted GitHub repository.
    pub origin: Option<String>,
    pub origin_present: bool,
    /// The configured and effective origins differ, or included config can change them.
    pub conflicting: bool,
    pub linked_worktree: bool,
    pub multiple_checkouts: bool,
    /// Changes when the origin configuration changes. It holds no raw URL.
    pub fingerprint: String,
}

pub(crate) fn inspect(root: &Path) -> Option<Identity> {
    let repo = Repository::open(root)?;
    let configured = repo.local_origin();
    let effective = repo.fetch_origin();
    let includes = repo.has_includes();
    let normal = |raw: &Option<String>| raw.as_deref().and_then(from_remote);
    let (origin, fetch) = (normal(&configured), normal(&effective));
    let stable = |raw: &Option<String>, key: &Option<String>| key.clone().or_else(|| raw.clone());
    let record = serde_json::to_vec(&(
        stable(&configured, &origin),
        stable(&effective, &fetch),
        includes,
    ))
    .ok()?;
    let canonical = |path: &Path| path.canonicalize().ok();
    let linked_worktree = canonical(repo.git_dir()) != canonical(repo.common_dir());
    let worktrees = repo.worktrees(MAX_WORKTREE_BYTES, Instant::now() + WORKTREE_DEADLINE);
    let multiple_checkouts = worktrees.is_none_or(|(records, truncated)| {
        truncated
            || records
                .split(|byte| *byte == 0)
                .filter(|field| field.starts_with(b"worktree "))
                .count()
                > 1
    });
    Some(Identity {
        conflicting: includes || (effective.is_some() && fetch != origin),
        origin_present: configured.is_some(),
        origin,
        linked_worktree,
        multiple_checkouts,
        fingerprint: hex::encode(Sha256::digest(record)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_remotes_share_one_canonical_key() {
        for raw in [
            "https://github.com/Owner/Repo",
            "https://GitHub.com/owner/repo.git",
            "https://github.com/owner/repo.git/",
            "ssh://git@github.com/owner/Repo.git",
            "git@github.com:OWNER/repo.git",
            "github.com/owner/repo",
        ] {
            assert_eq!(canonical(raw).as_deref(), Some("github.com/owner/repo"), "{raw}");
        }
        assert_eq!(canonical("github.com/fork/repo").as_deref(), Some("github.com/fork/repo"));
        assert!(crate::http::peer_export::portable("github.com/owner/repo"));
    }

    #[test]
    fn untrusted_or_malformed_remotes_are_refused() {
        for raw in [
            "",
            "github.com",
            "github.com/owner",
            "github.com/owner/repo/extra",
            concat!("https://user:secret@", "github.com/owner/repo"),
            concat!("https://token@", "github.com/owner/repo"),
            "https://github.com:8443/owner/repo",
            "https://github.com/owner/repo?ref=main",
            "https://github.com/owner/repo#readme",
            "https://github.com/owner/../repo",
            "https://github.com/owner%2Frepo/x",
            "https://github.com.example.org/owner/repo",
            "https://gitlab.com/owner/repo",
            "http://github.com/owner/repo",
            concat!("ssh://root@", "github.com/owner/repo"),
            "ssh://git@github.com:22/owner/repo",
            "ssh://git@example.org/owner/repo",
            "git@example.org:owner/repo",
            "git@github.com:/owner/repo",
            "git@github.com:owner/..",
            "file:///srv/owner/repo",
            "../owner/repo",
        ] {
            assert_eq!(canonical(raw), None, "{raw}");
        }
    }
}
