//! Authenticated local media, shared by socket and in-process callers.
use super::{Head, Response, WebHostConfig, error};
use crate::workspace_routes::{WorkspaceRoots, percent_decode};
use std::path::{Path, PathBuf};

#[path = "media_probe.rs"]
mod media_probe;
#[path = "media_resolve.rs"]
mod media_resolve;
#[path = "media_stream.rs"]
mod media_stream;

pub(super) use media_resolve::open_html;
pub(super) use media_stream::serve;
pub(super) const MAX_LOCAL_MEDIA_BYTES: usize = crate::uploads::media_magic::RASTER_LIMIT;
pub(super) const MEDIA_CACHE: &str = "private, no-store";

fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

pub(super) fn respond(
    head: &Head<'_>,
    roots: Option<&WorkspaceRoots>,
    web: Option<&WebHostConfig>,
    daemon: Option<&Path>,
    policy_dir: Option<&Path>,
) -> Response {
    respond_with_home(head, roots, web, daemon, policy_dir, home_dir().as_deref())
}

fn respond_with_home(
    head: &Head<'_>,
    roots: Option<&WorkspaceRoots>,
    web: Option<&WebHostConfig>,
    daemon: Option<&Path>,
    policy_dir: Option<&Path>,
    home: Option<&Path>,
) -> Response {
    let media = match inspect(head, roots, web, daemon, policy_dir, home) {
        Ok(media) => media,
        Err(resp) => return resp,
    };
    if head.path == fw_contract::media::ROUTE_MEDIA_PROBE {
        return media_probe::respond(&media);
    }
    media_stream::buffered(head, media)
}

fn inspect(
    head: &Head<'_>,
    roots: Option<&WorkspaceRoots>,
    web: Option<&WebHostConfig>,
    daemon: Option<&Path>,
    policy_dir: Option<&Path>,
    home: Option<&Path>,
) -> Result<media_probe::Media, Response> {
    let mut path = None;
    let mut download = false;
    for param in head.query.unwrap_or_default().split('&') {
        match param {
            "download=1" if !download && head.path == fw_contract::ROUTE_MEDIA_LOCAL => {
                download = true;
            }
            _ if path.is_none() && param.starts_with("path=") => {
                path = Some(percent_decode(&param[5..]).map_err(|_| error(400, "invalid_request"))?);
            }
            _ => return Err(error(400, "invalid_request")),
        }
    }
    let raw = path
        .filter(|p| !p.is_empty())
        .ok_or_else(|| error(400, "invalid_request"))?;
    let (file, path) = media_resolve::resolve(&raw, roots, web, daemon, policy_dir, home)?;
    media_probe::inspect(file, &path, download, head.path == fw_contract::media::ROUTE_MEDIA_PROBE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::media_resolve::open_checked;
    use crate::html_render_safety::MIME_PNG;
    use std::fs;
    use crate::http::{BearerToken, Snapshot, route_with_workspace_roots_and_web_host};
    use crate::storage::tests::{RedirectGuard, TempDir};
    use chrono::Utc;
    use serde_json::json;

    const TOKEN: &str = "media-test-private-token-0123456789";
    // One transparent pixel, including the PNG header and chunks.
    pub(super) const PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4,
        0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 248, 15, 0, 1, 5,
        1, 1, 39, 24, 227, 102, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    // JPEG magic bytes (SOI + JFIF APP0 marker); the server checks the signature only.
    pub(super) const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0, 0xFF, 0xD9];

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
                status: &empty.clone().into(),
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
        for (name, status) in [
            ("key.txt", 415),
            ("image.svg", 415),
            ("fake.jpg", 415),
            ("fake.png", 415),
            ("large.png", 413),
            ("gone.png", 404),
        ] {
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
        assert!(open_checked(&valid, &root, false, &roots, None).is_ok());
        fs::write(dir.path().join("file-policy.json"), b"{}invalid").unwrap();
        assert_eq!(open_checked(&valid, &root, false, &roots, Some(dir.path())).unwrap_err().status, 503);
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

}
