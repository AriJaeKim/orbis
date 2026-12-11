//! Local opt-in to loading reviewed project files.
//!
//! Inspired by `earendil-works/pi` (MIT), `packages/coding-agent/src/core/project-trust.ts`.
//! Copyright (c) 2026 Earendil Inc. See NOTICE.

#![forbid(unsafe_code)]

use std::{
    collections::BTreeMap,
    io,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    project_config::{ORBIS_PROJECT_FILE_NAME, T3_PROJECT_FILE_NAME},
    storage::{LOCK_WAIT, VerifiedDir, lock_sidecar},
};

pub const MAX_TRUSTED_PROJECTS: usize = 1024;
pub const MAX_PROJECT_FILES: usize = 256;
pub const MAX_PROJECT_FILE_BYTES: usize = 1024 * 1024;
const MAX_TRUST_STORE_BYTES: usize = 1024 * 1024;
const SHA256_DIGEST_BYTES: usize = 32;
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(50);
const STORE_VERSION: u32 = 1;
const STORE_FILE: &str = "project-trust.json";
const LOCK_FILE: &str = "project-trust.lock";
const OPTIONAL_PROJECT_CONFIGS: &[&str] =
    &[ORBIS_PROJECT_FILE_NAME, ".orbis.json", T3_PROJECT_FILE_NAME];

/// Preferred filename and the exact bytes covered by the trust check.
pub type InspectedConfig = (&'static str, Vec<u8>);

type Fingerprint = [u8; SHA256_DIGEST_BYTES];

/// Only `Trusted` permits loading any project-controlled content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustStatus {
    Untrusted,
    Trusted,
    FingerprintMismatch,
    Unknown,
}

/// Stores grants in a caller-owned, existing local application directory.
///
/// The directory must be outside the control of the project being evaluated.
/// Discover the complete file list anew on each check. A caller that executes
/// content must also ensure that the bytes it loads are the bytes it checked.
#[derive(Debug, Clone)]
pub struct ProjectTrustStore {
    directory: PathBuf,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Store {
    version: u32,
    projects: Vec<TrustedProject>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TrustedProject {
    root: PathBuf,
    fingerprint: Fingerprint,
}

impl ProjectTrustStore {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    /// Checks the optional root configs plus all caller-supplied required files
    /// (for example, discovered hooks, scripts, manifests or skill files).
    /// An empty list checks only the optional root configs.
    pub fn status(&self, root: &Path, required_files: &[&Path]) -> TrustStatus {
        self.check(root, required_files)
            .unwrap_or(TrustStatus::Unknown)
    }

    fn check(&self, root: &Path, required_files: &[&Path]) -> io::Result<TrustStatus> {
        let root = canonical_directory(root)?;
        let directory = VerifiedDir::strict(&canonical_directory(&self.directory)?)?;
        let projects = read_projects(&directory)?;
        let Some(expected) = projects.get(&root) else {
            return Ok(TrustStatus::Untrusted);
        };
        Ok(
            if project_fingerprint(&root, required_files)? == *expected {
                TrustStatus::Trusted
            } else {
                TrustStatus::FingerprintMismatch
            },
        )
    }

    /// Return the preferred root config from the same reads used to check the grant.
    /// Untrusted bytes are for bounded, inert inspection only.
    pub fn inspect_config(
        &self,
        root: &Path,
    ) -> io::Result<(TrustStatus, Option<InspectedConfig>)> {
        let root = canonical_directory(root)?;
        let mut selected = None;
        let actual = fingerprint_with_config(&root, &[], &mut selected)?;
        let grants = canonical_directory(&self.directory)
            .and_then(|path| VerifiedDir::strict(&path))
            .and_then(|directory| read_projects(&directory));
        let status = match grants.as_ref().map(|projects| projects.get(&root)) {
            Ok(Some(expected)) if expected == &actual => TrustStatus::Trusted,
            Ok(Some(_)) => TrustStatus::FingerprintMismatch,
            Ok(None) => TrustStatus::Untrusted,
            Err(_) => TrustStatus::Unknown,
        };
        Ok((status, selected))
    }

    /// Grants or renews trust for the observed contents. Call after explicit approval.
    pub fn grant(&self, root: &Path, required_files: &[&Path]) -> io::Result<()> {
        let root = canonical_directory(root)?;
        self.update(|projects| {
            if projects.len() >= MAX_TRUSTED_PROJECTS && !projects.contains_key(&root) {
                return Err(invalid_data("trusted project limit reached"));
            }
            let fingerprint = project_fingerprint(&root, required_files)?;
            projects.insert(root, fingerprint);
            Ok(true)
        })?;
        Ok(())
    }

    /// Removes a grant for the resolved project root. Returns whether it existed.
    pub fn revoke(&self, root: &Path) -> io::Result<bool> {
        let root = canonical_directory(root)?;
        self.update(|projects| Ok(projects.remove(&root).is_some()))
    }

    fn update(
        &self,
        change: impl FnOnce(&mut BTreeMap<PathBuf, Fingerprint>) -> io::Result<bool>,
    ) -> io::Result<bool> {
        let path = canonical_directory(&self.directory)?;
        let _lock = lock_sidecar(&path.join(LOCK_FILE), LOCK_WAIT, LOCK_POLL_INTERVAL)?;
        let directory = VerifiedDir::strict(&path)?;
        let mut projects = read_projects(&directory)?;
        if !change(&mut projects)? {
            return Ok(false);
        }
        let bytes = serde_json::to_vec(&Store {
            version: STORE_VERSION,
            projects: projects
                .into_iter()
                .map(|(root, fingerprint)| TrustedProject { root, fingerprint })
                .collect(),
        })?;
        if bytes.len() > MAX_TRUST_STORE_BYTES {
            return Err(invalid_data("trust store exceeds byte limit"));
        }
        directory.atomic_replace(STORE_FILE, &bytes)?;
        Ok(true)
    }
}

fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn canonical_directory(path: &Path) -> io::Result<PathBuf> {
    // Filesystem resolution supplies the actual spelling on Windows, keeping
    // case-sensitive directories distinct without manual Unicode case folding.
    let resolved = path.canonicalize()?;
    if resolved.to_str().is_none() || !resolved.metadata()?.is_dir() {
        return Err(invalid_data("expected a resolvable UTF-8 directory"));
    }
    Ok(resolved)
}

fn read_projects(directory: &VerifiedDir) -> io::Result<BTreeMap<PathBuf, Fingerprint>> {
    let bytes = match directory.bounded_read(STORE_FILE, MAX_TRUST_STORE_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error),
    };
    let store: Store = serde_json::from_slice(&bytes)?;
    if store.version != STORE_VERSION || store.projects.len() > MAX_TRUSTED_PROJECTS {
        return Err(invalid_data(
            "unsupported trust store version or project count",
        ));
    }
    let mut projects = BTreeMap::new();
    for project in store.projects {
        if !project.root.is_absolute()
            || project
                .root
                .components()
                .any(|part| part == Component::ParentDir)
            || projects.insert(project.root, project.fingerprint).is_some()
        {
            return Err(invalid_data("invalid or duplicate trusted root"));
        }
    }
    Ok(projects)
}

fn project_fingerprint(root: &Path, required_files: &[&Path]) -> io::Result<Fingerprint> {
    fingerprint_with_config(root, required_files, &mut None)
}

fn fingerprint_with_config(
    root: &Path,
    required_files: &[&Path],
    selected: &mut Option<InspectedConfig>,
) -> io::Result<Fingerprint> {
    if required_files.len() > MAX_PROJECT_FILES - OPTIONAL_PROJECT_CONFIGS.len() {
        return Err(invalid_data("project file limit reached"));
    }
    // Sort by normalized relative path so discovery order does not affect trust.
    let mut sources = BTreeMap::new();
    for name in OPTIONAL_PROJECT_CONFIGS {
        sources.insert(PathBuf::from(name), false);
    }
    for file in required_files {
        let mut relative = PathBuf::new();
        for component in file.components() {
            match component {
                Component::Normal(part) => relative.push(part),
                _ => return Err(invalid_data("expected a project-relative file path")),
            }
        }
        if relative.as_os_str().is_empty() {
            return Err(invalid_data("empty project file path"));
        }
        sources.insert(relative, true);
    }

    let project = VerifiedDir::strict(root)?;
    let mut hash = Sha256::new();
    hash.update(b"orbis-project-trust-v1\0");
    for (relative, required) in sources {
        let name = relative
            .to_str()
            .ok_or_else(|| invalid_data("project file path is not UTF-8"))?;
        let leaf = relative
            .file_name()
            .and_then(|part| part.to_str())
            .ok_or_else(|| invalid_data("missing project file name"))?;
        let parent = relative.parent().expect("relative file has a parent");
        let nested;
        let directory = if parent.as_os_str().is_empty() {
            &project
        } else {
            nested = VerifiedDir::strict(&root.join(parent))?;
            &nested
        };
        hash.update((name.len() as u64).to_be_bytes());
        hash.update(name.as_bytes());
        match directory.bounded_read(leaf, MAX_PROJECT_FILE_BYTES) {
            Ok(bytes) => {
                hash.update(b"present");
                hash.update(Sha256::digest(&bytes));
                match name {
                    ORBIS_PROJECT_FILE_NAME => *selected = Some((ORBIS_PROJECT_FILE_NAME, bytes)),
                    T3_PROJECT_FILE_NAME if selected.is_none() => {
                        *selected = Some((T3_PROJECT_FILE_NAME, bytes))
                    }
                    _ => {}
                }
            }
            Err(error) if !required && error.kind() == io::ErrorKind::NotFound => {
                hash.update(b"missing");
            }
            Err(error) => return Err(error),
        }
    }
    Ok(hash.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::Barrier, thread};

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            const TEMP_ID_BYTES: usize = 16;
            let mut token = [0; TEMP_ID_BYTES];
            getrandom::fill(&mut token).unwrap();
            let path = std::env::temp_dir().join(format!("orbis-project-trust-{token:02x?}"));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn directory(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir(&path).unwrap();
            path
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn missing_grants_are_untrusted_and_unresolvable_paths_are_unknown() {
        let sandbox = Sandbox::new();
        let store = ProjectTrustStore::new(sandbox.directory("state"));
        assert_eq!(
            store.status(&sandbox.directory("repo"), &[]),
            TrustStatus::Untrusted
        );
        assert_eq!(
            store.status(&sandbox.0.join("missing"), &[]),
            TrustStatus::Unknown
        );
        let unavailable_store = ProjectTrustStore::new(sandbox.0.join("missing-state"));
        assert_eq!(
            unavailable_store.status(&sandbox.0, &[]),
            TrustStatus::Unknown
        );
    }

    #[test]
    fn grant_and_revoke_survive_reopening() {
        let sandbox = Sandbox::new();
        let root = sandbox.directory("repo");
        let state = sandbox.directory("state");
        ProjectTrustStore::new(&state).grant(&root, &[]).unwrap();
        assert_eq!(
            ProjectTrustStore::new(&state).status(&root, &[]),
            TrustStatus::Trusted
        );
        assert!(ProjectTrustStore::new(&state).revoke(&root).unwrap());
        assert!(!ProjectTrustStore::new(&state).revoke(&root).unwrap());
        assert_eq!(
            ProjectTrustStore::new(&state).status(&root, &[]),
            TrustStatus::Untrusted
        );
    }

    #[test]
    fn changed_added_and_removed_configs_invalidate_grants() {
        let sandbox = Sandbox::new();
        let root = sandbox.directory("repo");
        let store = ProjectTrustStore::new(sandbox.directory("state"));
        let config = root.join(ORBIS_PROJECT_FILE_NAME);
        fs::write(&config, b"one").unwrap();
        store.grant(&root, &[]).unwrap();
        fs::write(&config, b"two").unwrap();
        assert_eq!(store.status(&root, &[]), TrustStatus::FingerprintMismatch);
        store.grant(&root, &[]).unwrap();
        let added = root.join(T3_PROJECT_FILE_NAME);
        fs::write(&added, b"").unwrap();
        assert_eq!(store.status(&root, &[]), TrustStatus::FingerprintMismatch);
        store.grant(&root, &[]).unwrap();
        fs::remove_file(&added).unwrap();
        assert_eq!(store.status(&root, &[]), TrustStatus::FingerprintMismatch);
    }

    #[test]
    fn explicit_file_set_is_order_independent_and_fails_closed_on_read_errors() {
        let sandbox = Sandbox::new();
        let root = sandbox.directory("repo");
        let store = ProjectTrustStore::new(sandbox.directory("state"));
        let script = Path::new("hooks/start");
        let skill = Path::new("SKILL.md");
        fs::create_dir(root.join("hooks")).unwrap();
        fs::write(root.join(script), b"script").unwrap();
        fs::write(root.join(skill), b"skill").unwrap();
        store.grant(&root, &[script, skill]).unwrap();
        assert_eq!(
            store.status(&root, &[skill, script, script]),
            TrustStatus::Trusted
        );
        assert_eq!(
            store.status(&root, &[skill]),
            TrustStatus::FingerprintMismatch
        );
        assert_eq!(
            store.status(&root, &[Path::new("../state")]),
            TrustStatus::Unknown
        );
        fs::remove_file(root.join(script)).unwrap();
        assert_eq!(store.status(&root, &[skill, script]), TrustStatus::Unknown);
    }

    #[test]
    fn canonical_root_aliases_share_one_grant() {
        let sandbox = Sandbox::new();
        let root = sandbox.directory("Repo");
        let state = sandbox.directory("state");
        let store = ProjectTrustStore::new(&state);
        fs::create_dir(root.join("child")).unwrap();
        let alias = root.join("child").join("..");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&root, sandbox.0.join("alias")).unwrap();
        store.grant(&root, &[]).unwrap();
        store.grant(&alias, &[]).unwrap();
        #[cfg(unix)]
        assert_eq!(
            store.status(&sandbox.0.join("alias"), &[]),
            TrustStatus::Trusted
        );
        #[cfg(windows)]
        assert_eq!(
            store.status(&sandbox.0.join("rEPO"), &[]),
            TrustStatus::Trusted
        );
        let entries = read_projects(&VerifiedDir::strict(&state.canonicalize().unwrap()).unwrap());
        assert_eq!(entries.unwrap().len(), 1);
        assert!(store.revoke(&alias).unwrap());
        assert_eq!(store.status(&root, &[]), TrustStatus::Untrusted);
    }

    #[test]
    fn corrupt_store_fails_closed_without_overwriting_it() {
        let sandbox = Sandbox::new();
        let root = sandbox.directory("repo");
        let state = sandbox.directory("state");
        let store = ProjectTrustStore::new(&state);
        store.grant(&root, &[]).unwrap();
        let corrupt = b"{\"projects\":[";
        fs::write(state.join(STORE_FILE), corrupt).unwrap();
        assert_eq!(store.status(&root, &[]), TrustStatus::Unknown);
        assert!(store.grant(&root, &[]).is_err());
        assert!(store.revoke(&root).is_err());
        assert_eq!(fs::read(state.join(STORE_FILE)).unwrap(), corrupt);
    }

    #[test]
    fn the_project_limit_allows_renewal_but_no_new_project() {
        let sandbox = Sandbox::new();
        let root = sandbox.directory("repo");
        let state = sandbox.directory("state");
        let store = ProjectTrustStore::new(&state);
        let canonical = root.canonicalize().unwrap();
        let projects = (0..MAX_TRUSTED_PROJECTS)
            .map(|index| TrustedProject {
                root: canonical.join(index.to_string()),
                fingerprint: [0; SHA256_DIGEST_BYTES],
            })
            .collect();
        let full = Store {
            version: STORE_VERSION,
            projects,
        };
        fs::write(state.join(STORE_FILE), serde_json::to_vec(&full).unwrap()).unwrap();
        assert!(store.grant(&root, &[]).is_err());
        let existing = root.join("0");
        fs::create_dir(&existing).unwrap();
        store.grant(&existing, &[]).unwrap();
        assert_eq!(store.status(&existing, &[]), TrustStatus::Trusted);
    }

    #[test]
    fn concurrent_grants_keep_both_projects() {
        const WRITER_COUNT: usize = 2;
        let sandbox = Sandbox::new();
        let first = sandbox.directory("first");
        let second = sandbox.directory("second");
        let store = ProjectTrustStore::new(sandbox.directory("state"));
        let barrier = Barrier::new(WRITER_COUNT);
        thread::scope(|scope| {
            for project in [&first, &second] {
                scope.spawn(|| {
                    barrier.wait();
                    store.grant(project, &[]).unwrap();
                });
            }
        });
        assert_eq!(store.status(&first, &[]), TrustStatus::Trusted);
        assert_eq!(store.status(&second, &[]), TrustStatus::Trusted);
    }
}
