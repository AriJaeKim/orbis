//! Resolve under trusted roots, validate both names and pin a regular file.
use super::{Response, WebHostConfig, WorkspaceRoots, error};
use crate::{
    file_policy, storage,
    workspace_routes::{is_blocked_file, is_windows_device_name},
};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

const MEDIA_DIRS: [&str; 5] = ["media", "scratch", "reports", "artifacts", "output"];

const USERPROFILE_PREFIX: &str = "%USERPROFILE%";

/// Expand a leading `%USERPROFILE%/` or `%USERPROFILE%\` (any case) to `home`, so links that
/// older redaction rewrote still resolve. `None` means no such prefix; `Some(None)` means the
/// prefix is present but the remainder is unsafe (`..`, a drive, an ADS) or no absolute home is
/// known. The result still passes the allowed-root, policy, reparse and magic-byte checks.
fn expand_userprofile(raw: &str, home: Option<&Path>) -> Option<Option<PathBuf>> {
    let head = raw.get(..USERPROFILE_PREFIX.len())?;
    if !head.eq_ignore_ascii_case(USERPROFILE_PREFIX) {
        return None;
    }
    let rest = &raw[USERPROFILE_PREFIX.len()..];
    let Some(rel) = rest.strip_prefix(['/', '\\']) else {
        return Some(None);
    };
    let rel = rel.replace('\\', "/");
    let home = home.filter(|h| h.is_absolute());
    Some(home.filter(|_| safe_relative(&rel)).map(|h| h.join(rel)))
}

pub(super) fn resolve(
    raw: &str,
    roots: Option<&WorkspaceRoots>,
    web: Option<&WebHostConfig>,
    daemon: Option<&Path>,
    policy_dir: Option<&Path>,
    home: Option<&Path>,
) -> Result<(fs::File, PathBuf), Response> {
    let raw = raw.replace('\\', "/");
    if raw.starts_with("//")
        || raw.chars().any(char::is_control)
        || raw
            .split('/')
            .any(|part| part == ".." || reserved_name(part))
    {
        return Err(error(403, "media_denied"));
    }
    let empty = WorkspaceRoots::new();
    let roots = roots.unwrap_or(&empty);
    let uploads = web.and_then(|w| w.uploads_dir.as_deref());
    // Resolve managed upload references through the same ID validator as POST
    // /v1/prompt. The client never needs the host uploads directory.
    let resolved;
    let path = if let Some(expanded) = expand_userprofile(&raw, home) {
        let Some(file) = expanded else {
            return Err(error(403, "media_denied"));
        };
        resolved = file;
        resolved.as_path()
    } else if let Some(id) = raw.strip_prefix("/v1/uploads/") {
        let Some(dir) = uploads else {
            return Err(error(403, "media_denied"));
        };
        resolved = match crate::attachments_routes::resolve_upload_id(dir, id) {
            Ok(file) => file,
            Err(resp) if resp.status == 404 => return Err(error(404, "upload_not_found")),
            Err(resp) if resp.status == 503 => return Err(resp),
            Err(_) => return Err(error(403, "media_denied")),
        };
        resolved.as_path()
    } else if let Some(rest) = raw.strip_prefix("workspace://") {
        let Some((name, rel)) = rest.split_once('/') else {
            return Err(error(403, "media_denied"));
        };
        let Some((_, base)) = roots.resolve_root(name) else {
            return Err(error(403, "media_denied"));
        };
        if !safe_relative(name) || name.trim().is_empty() || !safe_relative(rel) {
            return Err(error(403, "media_denied"));
        }
        resolved = base.join(rel);
        resolved.as_path()
    } else if safe_relative(&raw) {
        if raw.split('/').any(|part| part.ends_with(['.', ' '])) {
            return Err(error(403, "media_denied"));
        }
        let daemon_candidate = daemon.and_then(|dir| {
            let first = raw.split('/').next()?;
            MEDIA_DIRS.contains(&first).then(|| dir.join(&raw))
        });
        if let Some(candidate) = daemon_candidate.filter(|candidate| {
            !matches!(fs::symlink_metadata(candidate), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
                || roots.project_paths().count() != 1
        }) {
            resolved = candidate;
            resolved.as_path()
        } else {
            // A bare relative path is ambiguous in a multi-root workspace.
            let mut projects = roots.project_paths();
            let (Some(base), None) = (projects.next(), projects.next()) else {
                return Err(error(403, "media_denied"));
            };
            resolved = base.join(&raw);
            resolved.as_path()
        }
    } else {
        Path::new(&raw)
    };
    let dirs = daemon
        .into_iter()
        .flat_map(|dir| MEDIA_DIRS.map(|name| dir.join(name)));
    let mut allowed = uploads
        .into_iter()
        .map(Path::to_path_buf)
        .chain(dirs)
        .chain(roots.project_paths().cloned())
        .chain(project_workspaces(policy_dir));
    let (root, brain) =
        match allowed.find(|base| base.parent().is_some() && path_within_root(path, base)) {
            Some(root) => (root, false),
            None => match brain_media_roots(home, path)
                .into_iter()
                .find(|base| path_within_root(path, base))
            {
                Some(root) => (root, true),
                None => return Err(error(403, "media_denied")),
            },
        };
    let file = open_checked(path, &root, brain, roots, policy_dir)?;
    Ok((file, path.to_owned()))
}

// Registered project workspaces are media roots even when config.json lists no
// workspace_roots. open_checked still applies the policy, denylist and reparse checks.
fn project_workspaces(state_dir: Option<&Path>) -> Vec<PathBuf> {
    let Some(rows) = state_dir
        .and_then(|dir| crate::http::projects::read_projects(&dir.join("projects.json")).ok())
    else {
        return Vec::new();
    };
    rows.iter()
        .filter(|row| row["archived"] != true)
        .filter_map(|row| row["workspace"].as_str())
        .filter(|raw| crate::personal_rag::valid_path(raw))
        .map(PathBuf::from)
        .filter(|path| storage::verify_dir_no_reparse(path).is_ok() && path.is_dir())
        .collect()
}

// Derive only the requested instance from the fixed provider prefix. The
// complete directory chain is checked for redirects before opening the file.
fn brain_media_roots(home: Option<&Path>, path: &Path) -> Vec<PathBuf> {
    let Some(home) = home.filter(|h| h.is_absolute()) else {
        return Vec::new();
    };
    let mut candidates = vec![home.join(".gemini/antigravity/brain")];
    let providers = home.join(".t3/userdata/providers/antigravity");
    if path_within_root(path, &providers)
        && let Some(Component::Normal(instance)) =
            path.components().nth(providers.components().count())
        && instance
            .to_str()
            .is_some_and(|s| safe_relative(s) && !s.starts_with('.'))
    {
        candidates.push(providers.join(instance).join("antigravity-acp/brain"));
    }
    candidates
}

pub(super) fn media_io(err: std::io::Error) -> Response {
    match err.kind() {
        std::io::ErrorKind::NotFound => error(404, "media_not_found"),
        std::io::ErrorKind::InvalidData => error(403, "media_denied"),
        _ => error(503, "media_unavailable"),
    }
}

fn reserved_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or_default().trim_end();
    if is_windows_device_name(stem) {
        return true;
    }
    let lower = stem.to_ascii_lowercase();
    matches!(lower.as_str(), "conin$" | "conout$" | "clock$")
        || lower
            .strip_prefix("com")
            .or_else(|| lower.strip_prefix("lpt"))
            .is_some_and(|n| matches!(n, "\u{b9}" | "\u{b2}" | "\u{b3}"))
}

fn safe_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.contains([':', '\\'])
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn path_within_root(path: &Path, base: &Path) -> bool {
    #[cfg(not(windows))]
    {
        path.starts_with(base)
    }
    #[cfg(windows)]
    {
        if path.starts_with(base) {
            return true;
        }
        if path.is_absolute() && base.is_absolute() {
            let mut p_it = path.components();
            for b in base.components() {
                let Some(p) = p_it.next() else {
                    return false;
                };
                if !p.as_os_str().eq_ignore_ascii_case(b.as_os_str()) {
                    return false;
                }
            }
            return true;
        }
        false
    }
}

pub(super) fn open_checked(
    path: &Path,
    root: &Path,
    brain: bool,
    roots: &WorkspaceRoots,
    policy_dir: Option<&Path>,
) -> Result<fs::File, Response> {
    let denied = || error(403, "media_denied");
    storage::verify_local_path(path, false).map_err(media_io)?;
    // A brain root sits under a dot folder on purpose; only the segments below it are checked.
    let checked = if brain {
        path.strip_prefix(root).map_err(|_| denied())?
    } else {
        path
    };
    for part in checked.components() {
        if let Component::Normal(name) = part {
            let name = name.to_str().ok_or_else(denied)?;
            let lower = name.to_ascii_lowercase();
            if name.contains(':')
                || name.ends_with(['.', ' '])
                || reserved_name(name)
                || name.chars().any(char::is_control)
                || roots.is_blocked_segment(name)
                || is_blocked_file(name)
                || matches!(
                    lower.as_str(),
                    ".ssh"
                        | ".aws"
                        | ".gnupg"
                        | ".azure"
                        | ".kube"
                        | ".config"
                        | ".codex"
                        | ".claude"
                        | ".gemini"
                )
            {
                return Err(denied());
            }
        }
    }
    let policy =
        file_policy::load(policy_dir).map_err(|_| error(503, "media_policy_unavailable"))?;
    if !file_policy::visible_path(path, &policy) {
        return Err(denied());
    }
    storage::verify_file_no_reparse(path).map_err(media_io)?;
    let root = fs::canonicalize(root).map_err(media_io)?;
    let target = fs::canonicalize(path).map_err(media_io)?;
    let relative = target.strip_prefix(&root).map_err(|_| denied())?;
    if relative.iter().any(|part| {
        part.to_str()
            .is_none_or(|s| s.starts_with('.') || roots.is_blocked_segment(s) || is_blocked_file(s))
    }) {
        return Err(denied());
    }
    storage::verify_file_no_reparse(&target).map_err(media_io)?;
    if target.extension().is_none_or(|ext| {
        !path
            .extension()
            .is_some_and(|raw| ext.eq_ignore_ascii_case(raw))
    }) {
        return Err(denied());
    }
    let file = storage::open_local_file(&target).map_err(media_io)?;
    if !file_policy::visible_path(&target, &policy) {
        return Err(denied());
    }
    Ok(file)
}

pub(in crate::http) fn open_html(
    raw: &str,
    roots: Option<&WorkspaceRoots>,
    daemon: Option<&Path>,
    policy_dir: Option<&Path>,
) -> Result<fs::File, Response> {
    let (file, path) = resolve(raw, roots, None, daemon, policy_dir, None)?;
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"))
    {
        return Err(error(415, "unsupported_media_type"));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::super::{
        respond_with_home,
        tests::{JPEG, PNG},
    };
    use super::*;
    use crate::storage::tests::TempDir;

    #[test]
    fn html_prepare_opens_only_allowlisted_daemon_artifacts() {
        let dir = TempDir::new("html-artifact");
        fs::create_dir(dir.path().join("artifacts")).unwrap();
        fs::write(dir.path().join("artifacts/demo.html"), "<html>artifact").unwrap();
        fs::write(dir.path().join("private.html"), "<html>private").unwrap();
        let send = |path: &str| {
            let input = serde_json::json!({"path":path}).to_string();
            crate::preview_routes::html_prepare::respond(None, input.as_bytes(), |raw| {
                open_html(raw, None, Some(dir.path()), None)
            })
        };
        let response = send("artifacts/demo.html");
        assert_eq!(response.status, 200);
        let value: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(value["source"], "<html>artifact");
        assert_eq!(send("private.html").status, 403);
        assert_eq!(send("artifacts/../private.html").status, 403);
    }

    #[test]
    fn reserved_names_and_controls_are_denied_before_file_lookup() {
        let dir = TempDir::new("media-reserved");
        let mut roots = WorkspaceRoots::new();
        roots.insert("repo", dir.path().to_owned());
        for bad in [
            "aux.png",
            "CON .mp3",
            "COM1.jpg",
            "LPT\u{b9}.jpg",
            "foo.mp3:bar",
            "x\n.png",
            "//host/share/test.mp3",
            "workspace://repo/../file.svg",
            "CONOUT$.wav",
        ] {
            assert_eq!(
                resolve(bad, Some(&roots), None, None, None, None)
                    .unwrap_err()
                    .status,
                403,
                "{bad:?}"
            );
        }
    }

    /// Older chat messages carry `%USERPROFILE%/...` links. They expand to the home folder and
    /// then face the same root, traversal and content checks as an absolute path.
    #[test]
    fn userprofile_prefix_expands_to_home_inside_allowed_roots_only() {
        let dir = TempDir::new("fw-userprofile-media");
        let home = dir.path().join("home");
        let project = home.join("Documents").join("Yura");
        let outside = home.join("Pictures");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(project.join("shot.png"), PNG).unwrap();
        fs::write(outside.join("shot.png"), PNG).unwrap();
        let mut roots = WorkspaceRoots::new();
        roots.insert("yura", project);
        let get = |raw: &str, home: Option<&Path>| {
            let encoded = raw
                .replace('\\', "%5C")
                .replace('%', "%25")
                .replace("%255C", "%5C");
            let line =
                format!("GET /v1/media/local?path={encoded} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            let head = crate::http::head::parse_head(line.as_bytes()).unwrap();
            respond_with_home(&head, Some(&roots), None, None, None, home)
        };
        for raw in [
            "%USERPROFILE%/Documents/Yura/shot.png",
            "%userprofile%\\Documents\\Yura\\shot.png",
        ] {
            let ok = get(raw, Some(&home));
            assert_eq!(ok.status, 200, "{raw}");
            assert_eq!(ok.body, PNG, "{raw}");
        }
        for raw in [
            "%USERPROFILE%/Pictures/shot.png",
            "%USERPROFILE%/Documents/Yura/../../Pictures/shot.png",
            "%USERPROFILE%\\Documents\\Yura\\..\\..\\Pictures\\shot.png",
            "%USERPROFILE%Documents/Yura/shot.png",
            "%USERPROFILE%/C:/Documents/Yura/shot.png",
        ] {
            assert_eq!(get(raw, Some(&home)).status, 403, "{raw}");
        }
        assert_eq!(
            get("%USERPROFILE%/Documents/Yura/missing.png", Some(&home)).status,
            404
        );
        assert_eq!(
            get("%USERPROFILE%/Documents/Yura/shot.png", None).status,
            403
        );
        assert_eq!(
            get(
                "%USERPROFILE%/Documents/Yura/shot.png",
                Some(Path::new("relative"))
            )
            .status,
            403
        );
    }

    /// Antigravity image-generator output under `brain/<conv>/` is served; anything else
    /// under `.t3` or `.gemini` stays denied.
    #[test]
    fn brain_generated_images_are_allowed_and_nothing_else_under_dot_folders() {
        let dir = TempDir::new("fw-brain-media");
        let home = dir.path().join("home");
        let t3 = home.join(".t3").join("userdata");
        let t3_brain = t3
            .join("providers")
            .join("antigravity")
            .join("abc123")
            .join("antigravity-acp")
            .join("brain");
        let gem_brain = home.join(".gemini").join("antigravity").join("brain");
        let providers = t3.join("providers/antigravity");
        for i in 0..70 {
            fs::create_dir_all(providers.join(format!("aaa{i:03}"))).unwrap();
        }
        fs::create_dir_all(t3_brain.join("conv1")).unwrap();
        fs::create_dir_all(gem_brain.join("conv2")).unwrap();
        fs::write(t3_brain.join("conv1").join("cat.jpg"), JPEG).unwrap();
        fs::write(t3_brain.join("conv1").join("notes.png"), b"not an image").unwrap();
        fs::write(t3.join("statev2.sqlite"), b"SQLite format 3").unwrap();
        fs::write(t3.join("secret.png"), PNG).unwrap();
        fs::write(gem_brain.join("conv2").join("cat.txt"), b"x").unwrap();
        let roots = WorkspaceRoots::new();
        let get = |path: &Path| {
            let raw = path.to_string_lossy().replace('\\', "/");
            let line =
                format!("GET /v1/media/local?path={raw} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            let head = crate::http::head::parse_head(line.as_bytes()).unwrap();
            respond_with_home(&head, Some(&roots), None, None, None, Some(&home))
        };
        let ok = get(&t3_brain.join("conv1").join("cat.jpg"));
        assert_eq!(ok.status, 200);
        assert_eq!(ok.body, JPEG);
        let partial = gem_brain.join("conv2/partial.png");
        fs::write(&partial, &PNG[..4]).unwrap();
        assert_eq!(get(&partial).status, 415);
        fs::write(&partial, PNG).unwrap();
        let ok = get(&partial);
        assert_eq!(ok.status, 200);
        assert_eq!(ok.body, PNG);
        assert_eq!(get(&t3_brain.join("conv1/notes.png")).status, 415);
        assert_eq!(get(&gem_brain.join("conv2/cat.txt")).status, 415);
        for denied in [
            t3.join("statev2.sqlite"),
            t3.join("secret.png"),
            t3_brain
                .join("conv1")
                .join("..")
                .join("..")
                .join("..")
                .join("..")
                .join("..")
                .join("secret.png"),
        ] {
            assert_eq!(get(&denied).status, 403, "{}", denied.display());
        }
        assert!(brain_media_roots(None, &t3).is_empty());
        assert!(brain_media_roots(Some(Path::new("relative")), &t3).is_empty());
    }
}
