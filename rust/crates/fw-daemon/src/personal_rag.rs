//! Bounded local personal-file retrieval using the current Dynamic RAG policy.
#![forbid(unsafe_code)]

use crate::{
    dynamic_rag::{
        MAX_SNIPPET_BYTES_PER_HIT, RagHitItem, RagPolicyConfig, RagPolicyError,
        extract_query_terms, truncate_utf8_bytes,
    },
    html_render_safety::{MIME_SVG, file_header_mime_type},
    storage::{is_reparse_or_symlink, read, verify_dir_no_reparse},
    workspace_routes::{BLOCKED_DIRS, is_blocked_file, is_windows_device_name},
};
use std::{
    collections::{BTreeSet, VecDeque},
    env, fs, io,
    path::{Component, Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

pub(crate) const MAX_PATHS_PER_LIST: usize = 64;
const MAX_PC_ROOTS: usize = 32;
const MAX_POLICY_PATH_CHARS: usize = 512;
const MAX_FILE_BYTES: usize = 64 * 1024;
const MAX_SCAN_BYTES: usize = 16 * 1024 * 1024;
const MAX_SCAN_ENTRIES: usize = 4096;
const EXCLUDED_COMPONENTS: &[&str] = &[
    "appdata",
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
    "$recycle.bin",
    ".ssh",
    ".gnupg",
    ".aws",
    ".fleet-watch",
    ".codex",
    ".claude",
    ".gemini",
];

// A slow filesystem call can outlive the request deadline. Allow one scanner at a time.
static SCAN: Mutex<()> = Mutex::new(());

pub(crate) fn default_roots() -> Vec<String> {
    let profiles = if cfg!(windows) {
        ["USERPROFILE", "HOME"]
    } else {
        ["HOME", "USERPROFILE"]
    };
    let Some(profile) = profiles
        .into_iter()
        .filter_map(env::var_os)
        .find_map(|value| {
            let path = PathBuf::from(value);
            valid_path(path.to_str()?).then_some(path)
        })
    else {
        return Vec::new();
    };
    ["Documents", "Desktop", "Downloads"]
        .into_iter()
        .filter_map(|name| profile.join(name).into_os_string().into_string().ok())
        .collect()
}

pub(crate) fn validate_paths(roots: &[String], excluded: &[String]) -> Result<(), RagPolicyError> {
    for list in [roots, excluded] {
        if list.len() > MAX_PATHS_PER_LIST {
            return Err(RagPolicyError::InvalidInput("too_many_pc_paths"));
        }
        if list.iter().any(|value| value.chars().count() > MAX_POLICY_PATH_CHARS) {
            return Err(RagPolicyError::InvalidInput("pc_path_too_long"));
        }
        if !list.iter().all(|value| valid_path(value)) {
            return Err(RagPolicyError::InvalidInput("invalid_pc_path"));
        }
    }
    Ok(())
}

/// Validate both replacement lists before saving. Resolve existing ancestors
/// so Windows short names cannot hide a private or excluded directory.
pub(crate) fn validate_source_update(roots: &[String], excluded: &[String]) -> Result<(), RagPolicyError> {
    if roots.len() > MAX_PC_ROOTS {
        return Err(RagPolicyError::InvalidInput("too_many_pc_roots"));
    }
    if excluded.len() > MAX_PATHS_PER_LIST {
        return Err(RagPolicyError::InvalidInput("too_many_excluded_paths"));
    }
    let mut excluded_keys = Vec::new();
    for value in excluded {
        let resolved = resolve_policy_path(value, false)?;
        excluded_keys.extend([path_key(Path::new(value)), path_key(&resolved)]);
    }
    for value in roots {
        let resolved = resolve_policy_path(value, true)?;
        if blocked(Path::new(value), &excluded_keys) || blocked(&resolved, &excluded_keys) {
            return Err(RagPolicyError::InvalidInput("blocked_pc_root"));
        }
    }
    Ok(())
}

fn resolve_policy_path(value: &str, directory: bool) -> Result<PathBuf, RagPolicyError> {
    let invalid = RagPolicyError::InvalidInput("invalid_pc_path");
    let path = Path::new(value);
    if value.chars().count() > MAX_POLICY_PATH_CHARS {
        return Err(RagPolicyError::InvalidInput("pc_path_too_long"));
    }
    if !valid_path(value) || path.parent().is_none() {
        return Err(invalid);
    }
    #[cfg(windows)]
    if path.components().any(|part| match part {
        Component::Normal(name) => name.to_str().is_none_or(|name| {
            name.ends_with([' ', '.']) || is_windows_device_name(name)
        }),
        _ => false,
    }) {
        return Err(invalid);
    }
    let parent = path.parent().ok_or(invalid.clone())?;
    verify_dir_no_reparse(parent).map_err(|_| invalid.clone())?;
    match fs::symlink_metadata(path) {
        Ok(meta) if is_reparse_or_symlink(&meta) || (directory && !meta.is_dir()) => {
            return Err(invalid);
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(invalid),
    }
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(canonical) => {
                let suffix = path.strip_prefix(ancestor).map_err(|_| invalid.clone())?;
                return Ok(canonical.join(suffix));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(invalid),
        }
    }
    Err(invalid)
}

pub(crate) fn valid_path(value: &str) -> bool {
    let path = Path::new(value);
    path.is_absolute()
        && !value.chars().any(char::is_control)
        && path.components().all(|component| match component {
            Component::ParentDir => false,
            #[cfg(windows)]
            Component::Prefix(prefix) => matches!(prefix.kind(), std::path::Prefix::Disk(_)),
            #[cfg(windows)]
            Component::Normal(name) => name
                .to_str()
                .is_some_and(|name| !name.contains([':', '*', '?', '<', '>', '|', '"'])),
            _ => true,
        })
}

// Component boundaries keep an exclusion for "private" from affecting "private-notes".
pub(crate) fn path_key(path: &Path) -> Vec<String> {
    path.components()
        .map(|part| {
            #[cfg(windows)]
            if let Component::Prefix(prefix) = part
                && let std::path::Prefix::Disk(letter) | std::path::Prefix::VerbatimDisk(letter) =
                    prefix.kind()
            {
                return char::from(letter.to_ascii_lowercase()).to_string();
            }
            #[cfg(windows)]
            if matches!(part, Component::RootDir) {
                return String::from("\\");
            }
            let value = part.as_os_str().to_string_lossy();
            if cfg!(windows) {
                value.trim_end_matches([' ', '.']).to_lowercase()
            } else {
                value.into_owned()
            }
        })
        .collect()
}

pub(crate) fn blocked(path: &Path, excluded: &[Vec<String>]) -> bool {
    #[cfg(unix)]
    if [
        "/etc", "/proc", "/sys", "/dev", "/run", "/System", "/Library",
    ]
    .iter()
    .any(|root| path.starts_with(root))
    {
        return true;
    }
    path.components().any(|component| {
        let Component::Normal(name) = component else {
            return false;
        };
        let Some(name) = name.to_str() else {
            return true;
        };
        let name = name.trim_end_matches([' ', '.']).to_ascii_lowercase();
        EXCLUDED_COMPONENTS.contains(&name.as_str())
            || BLOCKED_DIRS.contains(&name.as_str())
            || is_blocked_file(&name)
            || name.starts_with(".env")
            || (name.starts_with("local-api") && name.ends_with(".json"))
            || (cfg!(windows) && is_windows_device_name(&name))
    }) || explicitly_excluded(path, excluded)
}

pub(crate) fn explicitly_excluded(path: &Path, excluded: &[Vec<String>]) -> bool {
    !excluded.is_empty() && {
        let key = path_key(path);
        excluded.iter().any(|rule| key.starts_with(rule))
    }
}

pub(crate) struct Withdrawals {
    removed: Vec<Vec<String>>,
    selected: Vec<Vec<String>>,
}

impl Withdrawals {
    pub(crate) fn new(policy: &RagPolicyConfig) -> io::Result<Self> {
        let removed = path_keys(&policy.withdrawn_roots, true)?;
        let selected = if removed.is_empty() {
            Vec::new()
        } else {
            path_keys(&policy.pc_roots, true)?
        };
        Ok(Self { removed, selected })
    }

    pub(crate) fn active(&self) -> bool {
        !self.removed.is_empty()
    }

    pub(crate) fn contains(&self, target: &Path, registered: Option<&Path>) -> io::Result<bool> {
        if !self.active() {
            return Ok(false);
        }
        let path = path_key(target);
        let registered = registered.map(path_key);
        for root in self.removed.iter().filter(|root| path.starts_with(root)) {
            // An explicit child registration survives a parent withdrawal.
            // An exact withdrawal still wins over the same repo registration.
            if registered.as_ref().is_some_and(|live| {
                live.len() > root.len() && path.starts_with(live)
            }) {
                continue;
            }
            let mut selected = self.selected.iter().filter(|live| live.starts_with(root));
            if selected.clone().any(|live| path.starts_with(live)) {
                continue;
            }
            // Traverse only directories leading to an explicitly reselected child.
            if selected.any(|live| live.starts_with(&path)) {
                match fs::symlink_metadata(target) {
                    Ok(meta) if meta.is_dir() => continue,
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                    _ => {}
                }
            }
            return Ok(true);
        }
        Ok(false)
    }
}

pub(crate) fn exclusion_keys(paths: &[String]) -> io::Result<Vec<Vec<String>>> {
    path_keys(paths, false)
}

fn path_keys(paths: &[String], roots: bool) -> io::Result<Vec<Vec<String>>> {
    let mut keys = Vec::new();
    for value in paths {
        let path = Path::new(value);
        keys.push(path_key(path));
        // A replaced root must not transfer its withdrawal or selection to
        // the destination of a new junction. Keep its lexical key only.
        if roots && let Err(err) = verify_dir_no_reparse(path) {
            if err.kind() == io::ErrorKind::InvalidData {
                continue;
            }
            return Err(err);
        }
        // Include the filesystem's canonical spelling, such as an existing Windows short name.
        match path.canonicalize() {
            Ok(canonical) => {
                let key = path_key(&canonical);
                if keys.last() != Some(&key) {
                    keys.push(key);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok(keys)
}

fn text_file(path: &Path, remaining_bytes: &mut usize) -> Option<String> {
    let limit = MAX_FILE_BYTES.min(*remaining_bytes);
    let raw = match read(path, limit) {
        Ok(raw) => raw,
        Err(_) => {
            // An oversized or growing file may have used the full bounded read.
            *remaining_bytes = remaining_bytes.saturating_sub(limit + 1);
            return None;
        }
    };
    *remaining_bytes -= raw.len();
    if raw.contains(&0)
        || file_header_mime_type(&raw)
            .is_some_and(|mime| !mime.starts_with("text/") && mime != MIME_SVG)
    {
        return None;
    }
    String::from_utf8(raw).ok()
}

pub(crate) fn search(
    visibility: &fw_core::file_policy::FilePolicy,
    policy: &RagPolicyConfig,
    query: &str,
    max_hits: usize,
    timeout: Duration,
) -> Option<Vec<RagHitItem>> {
    let start = Instant::now();
    let terms = extract_query_terms(query);
    if terms.is_empty() || timeout.is_zero() {
        return None;
    }
    let _guard = SCAN.try_lock().ok()?;
    let excluded = exclusion_keys(&policy.excluded_paths).ok()?;
    let withdrawn = Withdrawals::new(policy).ok()?;
    let mut dirs = VecDeque::new();
    let mut visited = BTreeSet::new();
    for value in &policy.pc_roots {
        let path = Path::new(value);
        if start.elapsed() >= timeout {
            break;
        }
        if crate::file_policy::visible_path(path, visibility)
            && !blocked(path, &excluded)
            && verify_dir_no_reparse(path).is_ok()
            && let Ok(root) = path.canonicalize()
            && !blocked(&root, &excluded)
            && !withdrawn.contains(&root, None).ok()?
            && visited.insert(path_key(&root))
        {
            dirs.push_back((root.clone(), root));
        }
    }
    let mut scanned = false;
    let mut hits = Vec::<RagHitItem>::new();
    let mut remaining_entries = MAX_SCAN_ENTRIES;
    let mut remaining_bytes = MAX_SCAN_BYTES;
    'scan: while let Some((dir, root)) = dirs.pop_front() {
        if start.elapsed() >= timeout {
            break;
        }
        if verify_dir_no_reparse(&dir).is_err() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        scanned = true;
        for entry in entries {
            if remaining_entries == 0 || remaining_bytes == 0 || start.elapsed() >= timeout {
                break 'scan;
            }
            remaining_entries -= 1;
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if !crate::file_policy::visible_path(&path, visibility)
                || blocked(&path, &excluded)
                || withdrawn.contains(&path, None).ok()?
            {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_reparse_or_symlink(&meta) {
                continue;
            }
            if meta.is_dir() && visited.insert(path_key(&path)) {
                dirs.push_back((path, root.clone()));
                continue;
            }
            if !meta.is_file() || meta.len() > MAX_FILE_BYTES as u64 {
                continue;
            }
            let Some(text) = text_file(&path, &mut remaining_bytes) else {
                continue;
            };
            let Some(hit) = best_line(&text, &terms, &root, &path) else {
                continue;
            };
            hits.push(hit);
            hits.sort_by(|a, b| {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| a.path_or_id.cmp(&b.path_or_id))
            });
            hits.truncate(max_hits);
        }
    }
    scanned.then_some(hits)
}

fn best_line(text: &str, terms: &[String], root: &Path, path: &Path) -> Option<RagHitItem> {
    let (line, matches) = text
        .lines()
        .map(|line| {
            let folded = line.to_lowercase();
            (
                line,
                terms
                    .iter()
                    .filter(|term| folded.contains(term.as_str()))
                    .count(),
            )
        })
        .max_by_key(|(_, matches)| *matches)?;
    if matches == 0 {
        return None;
    }
    let relative = path.strip_prefix(root).ok()?.to_str()?;
    Some(RagHitItem {
        source: "personal_files".into(),
        path_or_id: path.to_str()?.to_owned(),
        kind: "document".into(),
        score: matches as f64 * crate::rag_sqlite::path_weight(relative, terms),
        snippet: truncate_utf8_bytes(line.trim(), MAX_SNIPPET_BYTES_PER_HIT).to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dynamic_rag::{DynamicRagStage, RagRouteInput};

    struct Fixture(PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn withdrawal_matches_the_canonical_child_under_a_retained_parent() {
        let fixture = crate::rag_indexer::Fixture::new();
        let child = fixture.0.join("dynamic_rag");
        fs::create_dir(&child).unwrap();
        let short = fixture.0.join("DYNAMI~1");
        // On NTFS with 8.3 enabled this uses the real short spelling.
        let alias = if short.exists() { short } else { child.clone() };
        assert_eq!(alias.canonicalize().unwrap(), child.canonicalize().unwrap());
        let replaced = fixture.0.join("replaced");
        let sibling = fixture.0.join("sibling");
        fs::create_dir(&sibling).unwrap();
        let _redirect = crate::storage::tests::RedirectGuard::new(replaced.clone(), &sibling);
        let policy = RagPolicyConfig {
            pc_roots: vec![fixture.0.display().to_string()],
            withdrawn_roots: vec![alias.display().to_string(), replaced.display().to_string()],
            ..Default::default()
        };
        let withdrawn = Withdrawals::new(&policy).unwrap();
        for root in [alias, child, replaced] {
            assert!(withdrawn.contains(&root.join("guide.md"), None).unwrap());
        }
        assert!(!withdrawn.contains(&sibling.join("guide.md"), None).unwrap());
    }

    #[test]
    fn personal_log_remains_retrievable_with_intent_sensitive_weight() {
        let root = Path::new("fixture");
        let score = |name: &str, intent: &str| {
            best_line("router", &["router".into(), intent.into()], root, &root.join(name))
                .unwrap()
                .score
        };
        let normal = score("notes.md", "code");
        assert!(score("CrashRepoterLog.txt", "code") < normal);
        assert_eq!(score("CrashRepoterLog.txt", "logs"), normal);
    }

    #[test]
    fn live_stage_filters_personal_files_and_reads_only_when_enabled() {
        // The Windows OS temp directory is below AppData, which is intentionally excluded.
        let fixture = Fixture(env::current_dir().unwrap().join(format!(
            ".personal-rag-test-{}",
            crate::storage::nonce().unwrap()
        )));
        fs::create_dir(&fixture.0).unwrap();
        let root = &fixture.0;
        let included = "quartzguide eligible text";
        let hidden = "quartzguide excluded text";
        fs::write(root.join("notes.md"), included).unwrap();
        for name in [
            ".env",
            ".ENV.production",
            "cert.PEM",
            "server.key",
            "cert.p12",
            "cert.pfx",
            "id_rsa.pub",
            "id_ed25519-old",
        ] {
            fs::write(root.join(name), hidden).unwrap();
        }
        for name in EXCLUDED_COMPONENTS
            .iter()
            .chain(BLOCKED_DIRS)
            .copied()
            .chain(["private"])
        {
            fs::create_dir(root.join(name)).unwrap();
            fs::write(root.join(name).join("notes.md"), hidden).unwrap();
        }
        fs::create_dir(root.join("private-notes")).unwrap();
        fs::write(root.join("private-notes/notes.md"), included).unwrap();
        fs::write(root.join("image.txt"), b"GIF89aquartzguide").unwrap();
        fs::write(root.join("sample.txt"), b"quartzguide\0data").unwrap();
        let oversized = format!("{hidden}{}", "x".repeat(MAX_FILE_BYTES));
        fs::write(root.join("oversized.md"), oversized).unwrap();

        let mut policy = RagPolicyConfig {
            pc_roots: [root, &root.join("Windows"), &root.join("private")]
                .map(|p| p.to_str().unwrap().to_owned())
                .to_vec(),
            excluded_paths: vec![root.join("private").to_str().unwrap().to_owned()],
            ..RagPolicyConfig::default()
        };
        let prompt = "recall quartzguide";
        let input = RagRouteInput::for_prompt(prompt);
        let disabled = DynamicRagStage::with_static_policy(policy.clone(), None);
        assert_eq!(disabled.execute(&input, prompt).prompt, prompt);
        policy.pc_indexing_enabled = true;
        let mut deny = fw_core::file_policy::FilePolicy {
            blocked_globs: vec!["*".into()],
            ..Default::default()
        };
        assert!(search(&deny, &policy, prompt, 5, Duration::from_secs(1)).is_none());
        deny.mode = fw_core::file_policy::Mode::Specific;
        deny.blocked_globs.clear();
        assert!(search(&deny, &policy, prompt, 5, Duration::from_secs(1)).is_none());
        deny.mode = fw_core::file_policy::Mode::FullAccess;
        deny.blocked_globs.push("*".into());
        assert!(search(&deny, &policy, prompt, 5, Duration::from_secs(1)).is_some());
        // A retained parent must not reopen a withdrawn child. An explicitly
        // selected grandchild and a sibling with the same prefix remain live.
        for child in ["app", "app2", "app/selected"] {
            fs::create_dir(root.join(child)).unwrap();
            fs::write(root.join(child).join("guide.md"), "opalnotes").unwrap();
        }
        policy.withdrawn_roots.push(root.join("app").display().to_string());
        policy.pc_roots.push(root.join("app/selected").display().to_string());
        let hits = search(&deny, &policy, "opalnotes", 5, Duration::from_secs(1)).unwrap();
        assert_eq!(hits.len(), 2);
        for child in ["app2", "app/selected"] {
            let expected = root.join(child).join("guide.md").canonicalize().unwrap();
            assert!(hits.iter().any(|hit| Path::new(&hit.path_or_id) == expected));
        }
        let enabled = DynamicRagStage::with_static_policy(policy, None);
        let result = enabled.execute(&input, prompt);
        assert_eq!(result.trace.rag_status, "ok");
        assert_eq!(result.trace.rag_hits, 2);
        assert!(result.prompt.contains(included));
        assert!(result.prompt.contains("private-notes"));
        assert!(!result.prompt.contains(hidden));
        assert!(!result.prompt.contains("GIF89a"));
    }
}
