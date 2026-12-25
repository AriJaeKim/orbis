//! Joins the parts of a dashboard bundle into one response.
//!
//! `assets/bundles/<name>.js` (or `.css`) is either plain source or a list of `//#part`
//! (`/*#part … */`) lines. The parts share one scope, so they only work joined in that order.
use super::*;

const BUNDLES_PREFIX: &str = "bundles/";
const MAX_PARTS: usize = 256;

/// The files `source` lists, relative to `assets/bundles/`, or `None` for plain source.
fn parts<'a>(rel_path: &str, source: &'a [u8]) -> Option<Vec<&'a str>> {
    let name = rel_path.strip_prefix(BUNDLES_PREFIX)?;
    let source = std::str::from_utf8(source).ok()?;
    let (open, close) = match name.rsplit_once('.')?.1 {
        "js" => ("//#part ", ""),
        "css" => ("/*#part ", "*/"),
        _ => return None,
    };
    let listed: Vec<&str> = source
        .lines()
        .filter_map(|line| {
            let part = line.trim_end().strip_prefix(open)?.strip_suffix(close)?;
            Some(part.trim())
        })
        .collect();
    (!listed.is_empty()).then_some(listed)
}

/// Where a listed part is. It must have the extension of its bundle.
fn part_path(assets_dir: &Path, rel_path: &str, part: &str) -> Option<PathBuf> {
    let segments = parse_safe_asset_segments(part)?;
    let mut path = assets_dir.join("bundles");
    path.extend(segments);
    (path.extension() == Path::new(rel_path).extension()).then_some(path)
}

/// Files besides `rel_path` itself that decide what the asset route returns for it.
pub(super) fn part_paths(cfg: &WebHostConfig, assets_dir: &Path, rel_path: &str) -> Vec<PathBuf> {
    if !rel_path.starts_with(BUNDLES_PREFIX) {
        return Vec::new();
    }
    let Some(segments) = parse_safe_asset_segments(rel_path) else {
        return Vec::new();
    };
    let mut path = assets_dir.to_path_buf();
    path.extend(segments);
    let Ok((source, _)) = read(cfg, &path) else {
        return Vec::new();
    };
    parts(rel_path, &source)
        .unwrap_or_default()
        .into_iter()
        .take(MAX_PARTS)
        .filter_map(|part| part_path(assets_dir, rel_path, part))
        .collect()
}

fn read(cfg: &WebHostConfig, path: &Path) -> Result<(Vec<u8>, fs::Metadata), Response> {
    read_bounded_regular_file(
        path,
        cfg.max_web_ui_asset_bytes,
        "web_ui_bundle_part_missing",
        "web_ui_asset_forbidden",
        "web_ui_asset_read_failed",
        "web_ui_asset_too_large",
    )
}

/// The bytes to serve for `rel_path` and the time of its newest file. A missing part is
/// an error. Bytes built into the daemon could belong to another version of the script.
pub(super) fn join(
    cfg: &WebHostConfig,
    assets_dir: &Path,
    rel_path: &str,
    raw: Vec<u8>,
    modified: Option<SystemTime>,
) -> Result<(Vec<u8>, Option<SystemTime>), Response> {
    let Some(listed) = parts(rel_path, &raw) else {
        return Ok((raw, modified));
    };
    if listed.len() > MAX_PARTS {
        return Err(error(503, "web_ui_asset_too_large"));
    }
    let mut body = Vec::new();
    let mut newest = modified;
    for part in listed {
        let path = part_path(assets_dir, rel_path, part)
            .ok_or_else(|| error(403, "web_ui_asset_forbidden"))?;
        let (bytes, metadata) = read(cfg, &path)?;
        if body.len().saturating_add(bytes.len()) > cfg.max_web_ui_asset_bytes {
            return Err(error(503, "web_ui_asset_too_large"));
        }
        body.extend_from_slice(&bytes);
        newest = newest.zip(metadata.modified().ok()).map(|(a, b)| a.max(b));
    }
    Ok((body, newest))
}

#[cfg(test)]
mod tests {
    use super::embedded_bundles::EMBEDDED_WEB_UI_BUNDLES;
    use super::*;
    use std::time::Duration;

    fn get(cfg: &WebHostConfig, path: &str) -> Response {
        respond_web_ui_asset(path, None, Some(cfg), None, None)
    }

    fn overlay(name: &str, files: &[(&str, &str)]) -> (PathBuf, WebHostConfig) {
        let dir = crate::storage::tests::temp_root(name);
        for (path, text) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let cfg = WebHostConfig::new().with_ui_dir(&dir);
        (dir, cfg)
    }

    #[test]
    fn built_in_bundles_match_the_joined_files_on_disk() {
        let web = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../web");
        let web = fs::canonicalize(web).unwrap();
        let web = PathBuf::from(web.to_str().unwrap().trim_start_matches(r"\\?\"));
        let cfg = WebHostConfig::new().with_ui_dir(&web);
        for (rel_path, content_type, bytes) in EMBEDDED_WEB_UI_BUNDLES {
            let disk = get(&cfg, rel_path);
            assert_eq!(disk.status, 200, "{rel_path}");
            assert_eq!(disk.header("Content-Type"), Some(*content_type));
            assert!(disk.body == *bytes, "{rel_path} differs from its files");
            assert!(parts(rel_path, bytes).is_none(), "{rel_path} still lists parts");
        }
        let on_disk = fs::read_dir(web.join("assets/bundles")).unwrap();
        let files = on_disk.filter(|e| e.as_ref().unwrap().file_type().unwrap().is_file());
        assert_eq!(files.count(), EMBEDDED_WEB_UI_BUNDLES.len());
    }

    #[test]
    fn a_changed_part_changes_the_version_and_the_modified_time() {
        let (dir, cfg) = overlay("fw-bundle-change", &[
            ("index.html", "<html><script src=\"/assets/bundles/app.js\"></script></html>"),
            ("assets/bundles/app.js", "// list\r\n//#part app/01.js\r\n//#part app/02.js\r\n"),
            ("assets/bundles/app/01.js", "(() => {\n"),
            ("assets/bundles/app/02.js", "})();\n"),
        ]);
        let page = || respond_web_ui_index(None, Some(&cfg)).body;
        let before = page();
        assert!(before.windows(3).any(|w| w == b"?v="));
        assert_eq!(page(), before);
        assert_eq!(cfg.index_cache_stats(), (1, 1));
        let old = get(&cfg, "bundles/app.js");
        assert_eq!(old.body, b"(() => {\n})();\n");

        let part = dir.join("assets/bundles/app/02.js");
        fs::write(&part, "run();})();\n").unwrap();
        let later = SystemTime::now() + Duration::from_secs(5);
        let file = OpenOptions::new().write(true).open(&part).unwrap();
        file.set_modified(later).unwrap();
        assert_ne!(page(), before);
        let new = get(&cfg, "bundles/app.js");
        assert_eq!(new.body, b"(() => {\nrun();})();\n");
        assert_ne!(new.header("Last-Modified"), old.header("Last-Modified"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_unsafe_and_oversized_parts_are_errors() {
        let (dir, cfg) = overlay("fw-bundle-errors", &[
            ("assets/bundles/gone.js", "//#part gone/01.js\n"),
            ("assets/bundles/up.js", "//#part ../../index.html\n"),
            ("assets/bundles/kind.js", "//#part kind/01.css\n"),
            ("assets/bundles/kind/01.css", "a{}"),
            ("assets/bundles/big.css", "/*#part big/01.css*/\n/*#part big/01.css */\n"),
            ("assets/bundles/big/01.css", &"a{}\n".repeat(20)),
            ("assets/plain.js", "//#part bundles/kind/01.js\n"),
        ]);
        assert_eq!(get(&cfg, "bundles/gone.js").status, 404);
        assert_eq!(get(&cfg, "bundles/up.js").status, 403);
        assert_eq!(get(&cfg, "bundles/kind.js").status, 403);
        assert_eq!(get(&cfg, "bundles/big.css").body.len(), 160);
        let small = cfg.clone().with_max_web_ui_asset_bytes(100);
        assert_eq!(get(&small, "bundles/big.css").status, 503);
        // Only files under bundles/ can list parts.
        assert_eq!(get(&cfg, "plain.js").body, b"//#part bundles/kind/01.js\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
