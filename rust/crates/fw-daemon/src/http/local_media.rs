//! Read-only raster thumbnails for authenticated thread views.
use super::{Head, Response, WebHostConfig, base_headers, error};
use crate::{
    file_policy,
    html_render_safety::{MIME_GIF, MIME_JPEG, MIME_PNG, MIME_WEBP, image_mime_from_bytes},
    storage,
    workspace_routes::{WorkspaceRoots, is_blocked_file, percent_decode},
};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

pub(super) const MAX_LOCAL_MEDIA_BYTES: usize = 15 * 1024 * 1024;
pub(super) const MEDIA_CACHE: &str = "private, no-store";
const MEDIA_DIRS: [&str; 5] = ["media", "scratch", "reports", "artifacts", "output"];

const USERPROFILE_PREFIX: &str = "%USERPROFILE%";

pub(super) fn respond(
    head: &Head<'_>,
    roots: Option<&WorkspaceRoots>,
    web: Option<&WebHostConfig>,
    daemon: Option<&Path>,
    policy_dir: Option<&Path>,
) -> Response {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    respond_with_home(head, roots, web, daemon, policy_dir, home.as_deref())
}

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
    let Some(rel) = rest.strip_prefix(['/', '\\']) else { return Some(None) };
    let rel = rel.replace('\\', "/");
    let home = home.filter(|h| h.is_absolute());
    Some(home.filter(|_| safe_relative(&rel)).map(|h| h.join(rel)))
}

fn respond_with_home(
    head: &Head<'_>,
    roots: Option<&WorkspaceRoots>,
    web: Option<&WebHostConfig>,
    daemon: Option<&Path>,
    policy_dir: Option<&Path>,
    home: Option<&Path>,
) -> Response {
    let Some(raw) = head
        .query
        .and_then(|q| q.strip_prefix("path="))
        .filter(|q| !q.contains('&'))
        .and_then(|q| percent_decode(q).ok())
    else {
        return error(400, "invalid_request");
    };
    let raw = raw.replace('\\', "/");
    let empty = WorkspaceRoots::new();
    let roots = roots.unwrap_or(&empty);
    let uploads = web.and_then(|w| w.uploads_dir.as_deref());
    // Resolve managed upload references through the same ID validator as POST
    // /v1/prompt. The client never needs the host uploads directory.
    let resolved;
    let path = if let Some(expanded) = expand_userprofile(&raw, home) {
        let Some(file) = expanded else { return error(403, "media_denied") };
        resolved = file;
        resolved.as_path()
    } else if let Some(id) = raw.strip_prefix("/v1/uploads/") {
        let Some(dir) = uploads else { return error(403, "media_denied") };
        resolved = match crate::attachments_routes::resolve_upload_id(dir, id) {
            Ok(file) => file,
            Err(resp) if resp.status == 404 => return error(404, "upload_not_found"),
            Err(resp) if resp.status == 503 => return resp,
            Err(_) => return error(403, "media_denied"),
        };
        resolved.as_path()
    } else if let Some(rest) = raw.strip_prefix("workspace://") {
        let Some((name, rel)) = rest.split_once('/') else { return error(403, "media_denied") };
        let Some((_, base)) = roots.resolve_root(name) else { return error(403, "media_denied") };
        if name.trim().is_empty() || !safe_relative(rel) {
            return error(403, "media_denied");
        }
        resolved = base.join(rel);
        resolved.as_path()
    } else if safe_relative(&raw) {
        let daemon_candidate = daemon.and_then(|dir| {
            let first = raw.split('/').next()?;
            MEDIA_DIRS
                .contains(&first)
                .then(|| dir.join(&raw))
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
                return error(403, "media_denied");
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
    let (root, brain) = match allowed.find(|base| base.parent().is_some() && path_within_root(path, base)) {
        Some(root) => (root, false),
        None => match brain_media_roots(home, path).into_iter().find(|base| path_within_root(path, base)) {
            Some(root) => (root, true),
            None => return error(403, "media_denied"),
        },
    };
    let (mime, body) = match read_image(path, &root, brain, roots, policy_dir) {
        Ok(image) => image,
        Err(response) => return response,
    };
    let mut headers = base_headers(MEDIA_CACHE);
    headers.push(("Content-Type", mime.into()));
    headers.push(("Content-Length", body.len().to_string()));
    headers.push(("Cross-Origin-Resource-Policy", "same-origin".into()));
    Response {
        status: 200,
        headers,
        body,
    }
}

// Registered project workspaces are media roots even when config.json lists no
// workspace_roots. read_image still applies the policy, denylist and reparse checks.
fn project_workspaces(state_dir: Option<&Path>) -> Vec<PathBuf> {
    let Some(rows) = state_dir.and_then(|dir| super::projects::read_projects(&dir.join("projects.json")).ok())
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
    let Some(home) = home.filter(|h| h.is_absolute()) else { return Vec::new() };
    let mut candidates = vec![home.join(".gemini/antigravity/brain")];
    let providers = home.join(".t3/userdata/providers/antigravity");
    if path_within_root(path, &providers)
        && let Some(Component::Normal(instance)) = path.components().nth(providers.components().count())
        && instance.to_str().is_some_and(|s| safe_relative(s) && !s.starts_with('.'))
    {
        candidates.push(providers.join(instance).join("antigravity-acp/brain"));
    }
    candidates
}

fn media_io(err: std::io::Error) -> Response {
    match err.kind() {
        std::io::ErrorKind::NotFound => error(404, "media_not_found"),
        std::io::ErrorKind::InvalidData => error(403, "media_denied"),
        _ => error(503, "media_unavailable"),
    }
}

fn safe_relative(path: &str) -> bool {
    !path.is_empty() && !path.contains([':', '\\'])
        && Path::new(path).components().all(|part| matches!(part, Component::Normal(_)))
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

fn read_image(
    path: &Path,
    root: &Path,
    brain: bool,
    roots: &WorkspaceRoots,
    policy_dir: Option<&Path>,
) -> Result<(&'static str, Vec<u8>), Response> {
    let denied = || error(403, "media_denied");
    storage::verify_local_path(path, false).map_err(media_io)?;
    let mime = match path.extension().and_then(|s| s.to_str()).ok_or_else(denied)?.to_ascii_lowercase().as_str() {
        "png" => MIME_PNG,
        "jpg" | "jpeg" => MIME_JPEG,
        "gif" => MIME_GIF,
        "webp" => MIME_WEBP,
        _ => return Err(denied()),
    };
    // A brain root sits under a dot folder on purpose; only the segments below it are checked.
    let checked = if brain { path.strip_prefix(root).map_err(|_| denied())? } else { path };
    for part in checked.components() {
        if let Component::Normal(name) = part {
            let name = name.to_str().ok_or_else(denied)?;
            let lower = name.to_ascii_lowercase();
            if name.contains(':')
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
    let policy = file_policy::load(policy_dir).map_err(|_| error(503, "media_policy_unavailable"))?;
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
    let file = storage::open_local_file(&target).map_err(media_io)?;
    if !file_policy::visible_path(&target, &policy) {
        return Err(denied());
    }
    let len = file.metadata().map_err(media_io)?.len();
    if len > MAX_LOCAL_MEDIA_BYTES as u64 {
        return Err(error(413, "media_too_large"));
    }
    let bytes = storage::read_bounded(file, MAX_LOCAL_MEDIA_BYTES)
        .map_err(|_| error(503, "media_unavailable"))?;
    if bytes.len() as u64 != len {
        return Err(error(503, "media_unavailable"));
    }
    if image_mime_from_bytes(&bytes) != Some(mime) {
        if bytes.len() < 12 {
            return Err(error(503, "media_unavailable"));
        }
        return Err(error(415, "unsupported_media_type"));
    }
    Ok((mime, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{BearerToken, Snapshot, route_with_workspace_roots_and_web_host};
    use crate::storage::tests::{RedirectGuard, TempDir};
    use chrono::Utc;
    use serde_json::json;

    const TOKEN: &str = "media-test-private-token-0123456789";
    // One transparent pixel, including the PNG header and chunks.
    const PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4,
        0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 248, 15, 0, 1, 5,
        1, 1, 39, 24, 227, 102, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    // JPEG magic bytes (SOI + JFIF APP0 marker); the server checks the signature only.
    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0, 0xFF, 0xD9];

    fn request(
        path: &Path,
        roots: &WorkspaceRoots,
        web: &WebHostConfig,
        token: Option<&BearerToken>,
        auth: &str,
    ) -> Response {
        let encoded = path
            .to_str()
            .unwrap()
            .replace('\\', "/")
            .replace(' ', "%20");
        let raw =
            format!("GET /v1/media/local?path={encoded} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n");
        let empty = json!({});
        route_with_workspace_roots_and_web_host(
            raw.as_bytes(),
            &Snapshot {
                status: &empty,
                providers: &empty,
            },
            Some(roots),
            Some(web),
            token,
            Utc::now(),
        )
    }

    #[test]
    fn local_media_requires_auth_and_an_authorized_root() {
        let dir = TempDir::new("fw-media");
        let path = dir.path().join("small preview.PNG");
        fs::write(&path, PNG).unwrap();
        let token = BearerToken::new(TOKEN).unwrap();
        let auth = format!("Authorization: Bearer {TOKEN}\r\n");
        let web = WebHostConfig::new().with_web_ui_index_path("index.html");
        let mut roots = WorkspaceRoots::new();
        assert_eq!(
            request(&path, &roots, &web, Some(&token), &auth).status,
            403
        );
        roots.insert("repo", dir.path().to_owned());
        assert_eq!(request(&path, &roots, &web, None, "").status, 401);
        assert_eq!(request(&path, &roots, &web, Some(&token), "").status, 401);
        let cookie = format!("Cookie: fw_session={}\r\n", token.legacy_browser_cookie());
        for header in [cookie, auth] {
            let response = request(&path, &roots, &web, Some(&token), &header);
            assert_eq!(response.status, 200);
            assert_eq!(response.body, PNG);
            assert_eq!(response.header("Content-Type"), Some(MIME_PNG));
            assert_eq!(response.header("X-Content-Type-Options"), Some("nosniff"));
            assert_eq!(
                response.header("Cache-Control"),
                Some("private, no-store")
            );
        }
        let web = web.with_uploads_dir(dir.path());
        assert_eq!(
            request(
                &path,
                &WorkspaceRoots::new(),
                &web,
                Some(&token),
                &format!("Authorization: Bearer {TOKEN}\r\n")
            )
            .status,
            200
        );
    }

    #[test]
    fn inline_photos_resolve_uploads_and_workspace_references_only_within_their_roots() {
        let dir = TempDir::new("fw-inline");
        let uploads = dir.path().join("uploads");
        let project = dir.path().join("project");
        fs::create_dir(&uploads).unwrap();
        fs::create_dir(&project).unwrap();
        fs::write(uploads.join("att-one.png"), PNG).unwrap();
        fs::write(uploads.join("other.png"), PNG).unwrap();
        fs::write(project.join("demo image.png"), PNG).unwrap();
        let web = WebHostConfig::new().with_uploads_dir(&uploads);
        let token = BearerToken::new(TOKEN).unwrap();
        let auth = format!("Authorization: Bearer {TOKEN}\r\n");
        let mut roots = WorkspaceRoots::new();
        roots.insert("repo", project);
        let get = |path: &str, roots: &WorkspaceRoots, header: &str| {
            request(Path::new(path), roots, &web, Some(&token), header)
        };
        for path in ["/v1/uploads/att-one.png", "workspace://repo/demo image.png", "demo image.png"] {
            assert_eq!(get(path, &roots, "").status, 401);
            assert_eq!(get(path, &roots, &auth).body, PNG, "{path}");
        }
        let missing = get("/v1/uploads/att-missing.png", &roots, &auth);
        assert_eq!(missing.status, 404);
        assert!(String::from_utf8_lossy(&missing.body).contains("upload_not_found"));
        roots.insert("another", uploads);
        for path in [
            "demo image.png", "/v1/uploads/other.png", "/v1/uploads/../project/demo image.png",
            "workspace://absent/demo image.png", "workspace://repo/../uploads/att-one.png",
            "workspace://repo//v1/uploads/att-one.png", "workspace:///demo image.png",
        ] {
            assert_eq!(get(path, &roots, &auth).status, 403, "{path}");
        }
    }

    #[test]
    fn daemon_media_dir_relative_paths_resolve_even_with_multiple_workspace_roots() {
        let dir = TempDir::new("fw-daemon-media");
        let daemon = dir.path().join("daemon");
        let output = daemon.join("output");
        let repo_a = dir.path().join("repo-a");
        let repo_b = dir.path().join("repo-b");
        fs::create_dir_all(&output).unwrap();
        fs::create_dir(&repo_a).unwrap();
        fs::create_dir(&repo_b).unwrap();
        fs::write(output.join("chart.png"), PNG).unwrap();
        let mut roots = WorkspaceRoots::new();
        roots.insert("a", repo_a);
        roots.insert("b", repo_b);
        let raw = "GET /v1/media/local?path=output%2Fchart.png HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        let head = super::super::head::parse_head(raw.as_bytes()).unwrap();
        let resp = respond(&head, Some(&roots), None, Some(&daemon), None);
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, PNG);
        let raw = raw.replace("%2F", "%5C");
        let head = super::super::head::parse_head(raw.as_bytes()).unwrap();
        assert_eq!(respond(&head, Some(&roots), None, Some(&daemon), None).body, PNG);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _lock = fs::File::options().write(true).share_mode(0).open(output.join("chart.png")).unwrap();
            assert_eq!(respond(&head, Some(&roots), None, Some(&daemon), None).status, 503);
        }
    }

    #[test]
    fn local_media_denies_traversal_aliases_private_files_and_spoofed_content() {
        let dir = TempDir::new("fw-media");
        let root = dir.path().join("repo");
        let outside = dir.path().join("outside.png");
        fs::create_dir(&root).unwrap();
        fs::write(&outside, PNG).unwrap();
        let _link = RedirectGuard::new(root.join("link"), dir.path());
        fs::hard_link(&outside, root.join("copy.png")).unwrap();
        for name in [".git", ".ssh", "vault", "safe"] {
            fs::create_dir(root.join(name)).unwrap();
            fs::write(root.join(name).join("image.png"), PNG).unwrap();
        }
        for name in ["image.svg", "key.txt", "fake.jpg", "token.png"] {
            fs::write(root.join(name), PNG).unwrap();
        }
        fs::write(root.join("fake.png"), b"<svg onload='alert(1)'/>").unwrap();
        let large = root.join("large.png");
        fs::write(&large, PNG).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(large)
            .unwrap()
            .set_len(MAX_LOCAL_MEDIA_BYTES as u64 + 1)
            .unwrap();
        let mut roots = WorkspaceRoots::new();
        roots.insert("repo", root.clone());
        roots.add_protected_dir("vault");
        let token = BearerToken::new(TOKEN).unwrap();
        let auth = format!("Authorization: Bearer {TOKEN}\r\n");
        let web = WebHostConfig::new();
        for name in [
            "../outside.png",
            "safe/%2e%2e/safe/image.png",
            "link/outside.png",
            "copy.png",
            ".git/image.png",
            ".ssh/image.png",
            "vault/image.png",
            "token.png",
            "key.txt",
            "image.svg",

            "safe/image.png&path=other.png",
            "safe/image.png%00",
        ] {
            let response = request(&root.join(name), &roots, &web, Some(&token), &auth);
            assert!(
                matches!(response.status, 400 | 403),
                "{name}: {}",
                response.status
            );
        }
        for (name, status) in [("fake.jpg", 415), ("fake.png", 415), ("large.png", 413), ("gone.png", 404)] {
            assert_eq!(request(&root.join(name), &roots, &web, Some(&token), &auth).status, status);
        }
        let valid = root.join("safe/image.png");
        let ads = root.join("safe/image.png:stream.png");
        fs::write(&ads, PNG).unwrap();
        assert_eq!(request(&ads, &roots, &web, Some(&token), &auth).status, 403);
        assert_eq!(
            request(
                Path::new("//server/share/image.png"),
                &roots,
                &web,
                Some(&token),
                &auth,
            )
            .status,
            403
        );
        assert!(read_image(&valid, &root, false, &roots, None).is_ok());
        fs::write(dir.path().join("file-policy.json"), b"{}invalid").unwrap();
        assert_eq!(read_image(&valid, &root, false, &roots, Some(dir.path())).unwrap_err().status, 503);
    }

    #[test]
    fn generated_images_in_workspace_output_and_daemon_artifacts_are_allowed() {
        let dir = TempDir::new("fw-gen-media");
        let project = dir.path().join("project");
        let imagegen = project.join("output").join("imagegen");
        let daemon = dir.path().join("daemon");
        let artifacts = daemon.join("artifacts");
        fs::create_dir_all(&imagegen).unwrap();
        fs::create_dir_all(&artifacts).unwrap();
        let gen_img = imagegen.join("chart.png");
        let art_img = artifacts.join("render.png");
        fs::write(&gen_img, PNG).unwrap();
        fs::write(&art_img, PNG).unwrap();

        let token = BearerToken::new(TOKEN).unwrap();
        let auth = format!("Authorization: Bearer {TOKEN}\r\n");
        let web = WebHostConfig::new();
        let mut roots = WorkspaceRoots::new();
        roots.insert("repo", project);

        // Relative output/imagegen path in single-root workspace
        let rel_resp = request(Path::new("output/imagegen/chart.png"), &roots, &web, Some(&token), &auth);
        assert_eq!(rel_resp.status, 200);
        assert_eq!(rel_resp.body, PNG);

        // Absolute path to workspace output/imagegen
        let abs_resp = request(&gen_img, &roots, &web, Some(&token), &auth);
        assert_eq!(abs_resp.status, 200);
        assert_eq!(abs_resp.body, PNG);

        // Daemon artifacts directory via respond()
        let encoded = art_img.to_str().unwrap().replace('\\', "/");
        let raw_art = format!("GET /v1/media/local?path={encoded} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        let head = super::super::head::parse_head(raw_art.as_bytes()).unwrap();
        let art_resp = respond(&head, Some(&roots), Some(&web), Some(&daemon), None);
        assert_eq!(art_resp.status, 200);
        assert_eq!(art_resp.body, PNG);
    }

    #[test]
    fn local_media_allows_registered_project_workspaces_without_workspace_roots() {
        let dir = TempDir::new("fw-project-media");
        let state = dir.path().join("state");
        let project = dir.path().join("project");
        let archived = dir.path().join("archived");
        let outside = dir.path().join("outside");
        for path in [&state, &project, &archived, &outside, &project.join(".git"), &project.join("docs")] {
            fs::create_dir_all(path).unwrap();
        }
        for path in [
            project.join("docs/shot.png"), project.join(".git/shot.png"),
            archived.join("shot.png"), outside.join("shot.png"), project.join("token.png"),
        ] {
            fs::write(path, PNG).unwrap();
        }
        fs::write(project.join("docs/fake.png"), b"<svg/>").unwrap();
        let row = |id: &str, path: &Path, archived: bool| json!({
            "id": id, "name": id, "workspace": path.to_str().unwrap(), "archived": archived,
        });
        fs::write(
            state.join("projects.json"),
            json!([row("demo", &project, false), row("old", &archived, true)]).to_string(),
        )
        .unwrap();
        let get = |path: &Path, state: Option<&Path>| {
            let encoded = path.to_str().unwrap().replace('\\', "/").replace(' ', "%20");
            let raw = format!("GET /v1/media/local?path={encoded} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            let head = super::super::head::parse_head(raw.as_bytes()).unwrap();
            respond(&head, Some(&WorkspaceRoots::new()), None, None, state)
        };
        let shot = project.join("docs/shot.png");
        assert_eq!(get(&shot, None).status, 403, "no registry, no root");
        let ok = get(&shot, Some(&state));
        assert_eq!(ok.status, 200);
        assert_eq!(ok.body, PNG);
        for denied in [
            project.join(".git/shot.png"), project.join("token.png"),
            archived.join("shot.png"), outside.join("shot.png"), project.join("docs/../../outside/shot.png"),
        ] {
            assert_eq!(get(&denied, Some(&state)).status, 403, "{}", denied.display());
        }
        fs::write(state.join("file-policy.json"), b"{}invalid").unwrap();
        assert_eq!(get(&shot, Some(&state)).status, 503, "invalid file policy fails closed");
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
            let encoded = raw.replace('\\', "%5C").replace('%', "%25").replace("%255C", "%5C");
            let line = format!("GET /v1/media/local?path={encoded} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            let head = super::super::head::parse_head(line.as_bytes()).unwrap();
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
        assert_eq!(get("%USERPROFILE%/Documents/Yura/missing.png", Some(&home)).status, 404);
        assert_eq!(get("%USERPROFILE%/Documents/Yura/shot.png", None).status, 403);
        assert_eq!(
            get("%USERPROFILE%/Documents/Yura/shot.png", Some(Path::new("relative"))).status,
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
            let line = format!("GET /v1/media/local?path={raw} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            let head = super::super::head::parse_head(line.as_bytes()).unwrap();
            respond_with_home(&head, Some(&roots), None, None, None, Some(&home))
        };
        let ok = get(&t3_brain.join("conv1").join("cat.jpg"));
        assert_eq!(ok.status, 200);
        assert_eq!(ok.body, JPEG);
        let partial = gem_brain.join("conv2/partial.png");
        fs::write(&partial, &PNG[..4]).unwrap();
        assert_eq!(get(&partial).status, 503);
        fs::write(&partial, PNG).unwrap();
        let ok = get(&partial);
        assert_eq!(ok.status, 200);
        assert_eq!(ok.body, PNG);
        assert_eq!(get(&t3_brain.join("conv1/notes.png")).status, 415);
        for denied in [
            t3.join("statev2.sqlite"),
            t3.join("secret.png"),
            t3_brain.join("conv1").join("..").join("..").join("..").join("..").join("..").join("secret.png"),
            gem_brain.join("conv2").join("cat.txt"),
        ] {
            assert_eq!(get(&denied).status, 403, "{}", denied.display());
        }
        assert!(brain_media_roots(None, &t3).is_empty());
        assert!(brain_media_roots(Some(Path::new("relative")), &t3).is_empty());
    }
}
