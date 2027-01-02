//! Content versions for dashboard asset URLs.
//!
//! The index names each asset as `assets/<path>?v=<hash>`. A request for the bytes with
//! that hash can be cached forever. Any other version keeps the `no-cache` policy.
use super::*;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

const VERSION_HEX_LEN: usize = 16;
const MAX_VERSION_LEN: usize = 64;
const WEB_UI_VERSIONED_CACHE_CONTROL: &str = "private, max-age=31536000, immutable";

fn version_of(digest: &blake3::Hash) -> String {
    digest.to_hex()[..VERSION_HEX_LEN].to_owned()
}

/// The `v` value of an asset query. Any other parameter is an error.
pub(super) fn requested(query: Option<&str>) -> Result<Option<&str>, Response> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Ok(None);
    };
    query
        .strip_prefix("v=")
        .filter(|v| (1..=MAX_VERSION_LEN).contains(&v.len()))
        .filter(|v| v.bytes().all(|b| b.is_ascii_alphanumeric()))
        .map(Some)
        .ok_or_else(|| error(400, "unknown_query_parameter"))
}

/// Cache policy for bytes with `digest` that were requested as `version`.
pub(super) fn cache_control(
    version: Option<&str>,
    digest: &blake3::Hash,
    unversioned: &'static str,
) -> &'static str {
    if version.is_some_and(|v| v == version_of(digest)) {
        WEB_UI_VERSIONED_CACHE_CONTROL
    } else {
        unversioned
    }
}

/// Size and time of a file the versions depend on. `None` means it was not there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct AssetStamp {
    path: PathBuf,
    seen: Option<(SystemTime, u64)>,
}

impl AssetStamp {
    /// Stamps of the `ui_dir` files behind `rel_path`, bundle parts included. Assets built
    /// into the daemon have none.
    pub(super) fn of_asset(cfg: &WebHostConfig, rel_path: &str) -> Vec<Self> {
        let Some(dir) = cfg.ui_dir.as_deref() else {
            return Vec::new();
        };
        let Some(segments) = parse_safe_asset_segments(rel_path) else {
            return Vec::new();
        };
        let assets_dir = dir.join(WEB_UI_ASSETS_SUBDIR);
        let mut path = assets_dir.clone();
        path.extend(segments);
        let mut stamps = vec![Self::read(path)];
        let parts = bundles::part_paths(cfg, &assets_dir, rel_path);
        stamps.extend(parts.into_iter().map(Self::read));
        stamps
    }

    pub(super) fn read(path: PathBuf) -> Self {
        let seen = fs::symlink_metadata(&path)
            .ok()
            .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
        Self { path, seen }
    }

    /// False when a browser could still hold the old bytes under a version the index repeats.
    pub(super) fn all_current(stamps: &[Self]) -> bool {
        stamps
            .iter()
            .all(|old| *old == Self::read(old.path.clone()))
    }
}

/// Add content versions to the script and stylesheet URLs in `raw`. Returns the files
/// that decided them. The page stays unversioned when the result would pass the size limit.
pub(super) fn add_versions(cfg: &WebHostConfig, raw: &mut Vec<u8>) -> Vec<AssetStamp> {
    let Ok(html) = std::str::from_utf8(raw) else {
        return Vec::new();
    };
    let mut stamps = Vec::new();
    let mut versions: HashMap<&str, Option<String>> = HashMap::new();
    let mut out = String::with_capacity(html.len() + 8 * 1024);
    let mut copied = 0;
    for (end, rel_path) in asset_urls(html) {
        let version = versions.entry(rel_path).or_insert_with(|| {
            stamps.extend(AssetStamp::of_asset(cfg, rel_path));
            served_version(cfg, rel_path)
        });
        if let Some(version) = version {
            out.push_str(&html[copied..end]);
            out.push_str("?v=");
            out.push_str(version);
            copied = end;
        }
    }
    out.push_str(&html[copied..]);
    if out.len() <= cfg.max_web_ui_bytes {
        *raw = out.into_bytes();
    }
    stamps
}

/// Version of the bytes the asset route would serve, or `None` when it has none.
pub(super) fn served_version(cfg: &WebHostConfig, rel_path: &str) -> Option<String> {
    // The manifest hashes the index, so the index cannot name a version of it.
    if rel_path == manifest::MANIFEST_ASSET {
        return None;
    }
    // Bundled bytes cannot change while the process runs, so hash each of them once.
    // The size is kept because each config has its own limit.
    static BUNDLED: LazyLock<Mutex<HashMap<String, (String, usize)>>> =
        LazyLock::new(Default::default);
    let bundled = || BUNDLED.lock().unwrap_or_else(|e| e.into_inner());
    if cfg.ui_dir.is_none()
        && let Some((version, len)) = bundled().get(rel_path).cloned()
    {
        return (cfg.has_web_ui() && len <= cfg.max_web_ui_asset_bytes).then_some(version);
    }
    // Ask the route itself, so the version always describes what it would serve.
    let asset = respond_web_ui_asset(rel_path, None, Some(cfg), None, None);
    let version = (asset.status == 200).then(|| version_of(&blake3::hash(&asset.body)))?;
    if cfg.ui_dir.is_none() {
        bundled().insert(rel_path.to_owned(), (version.clone(), asset.body.len()));
    }
    Some(version)
}

/// End offset and path below `assets/` of each local script and link URL without a query.
///
/// Module URLs are left alone. A module that others import by its plain name would
/// otherwise load twice, once per URL.
fn asset_urls(html: &str) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    for (open, attribute) in [("<script", "src=\""), ("<link", "href=\"")] {
        for (start, _) in html.match_indices(open) {
            let Some(len) = html[start..].find('>') else {
                continue;
            };
            let tag = &html[start..start + len];
            if !tag[open.len()..].starts_with(|c: char| c.is_ascii_whitespace())
                || tag.contains("module")
            {
                continue;
            }
            let Some(at) = tag
                .match_indices(attribute)
                .map(|(at, _)| at)
                .find(|at| tag.as_bytes()[at - 1].is_ascii_whitespace())
            else {
                continue;
            };
            let from = at + attribute.len();
            let Some(url_len) = tag[from..].find('"') else {
                continue;
            };
            let url = &tag[from..from + url_len];
            let local = url
                .strip_prefix("./")
                .or_else(|| url.strip_prefix('/'))
                .unwrap_or(url);
            if let Some(rel_path) = local.strip_prefix("assets/")
                && !rel_path.contains(['?', '#'])
            {
                found.push((start + from + url_len, rel_path));
            }
        }
    }
    found.sort_unstable();
    found.dedup_by_key(|(end, _)| *end);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(cfg: &WebHostConfig, path: &str, query: Option<&str>, tag: Option<&str>) -> Response {
        respond_web_ui_asset(path, query, Some(cfg), None, tag)
    }

    fn page(cfg: &WebHostConfig) -> String {
        let page = respond_web_ui_index(None, Some(cfg));
        assert_eq!(page.status, 200);
        String::from_utf8(page.body).unwrap()
    }

    fn version_in(html: &str, name: &str) -> String {
        let (_, rest) = html.split_once(&format!("assets/{name}?v=")).unwrap();
        rest.split('"').next().unwrap().to_owned()
    }

    #[test]
    fn matching_version_is_immutable_and_any_other_revalidates() {
        let mut cfg = WebHostConfig::new();
        cfg.demo_mode = true;
        let name = "peer_nodes.js";
        let plain = get(&cfg, name, None, None);
        assert_eq!(plain.header("Cache-Control"), Some("no-cache"));
        let query = format!("v={}", version_in(&page(&cfg), name));
        let hit = get(&cfg, name, Some(&query), None);
        assert_eq!((hit.status, &hit.body), (200, &plain.body));
        assert_eq!(
            hit.header("Cache-Control"),
            Some(WEB_UI_VERSIONED_CACHE_CONTROL)
        );
        let revalidated = get(&cfg, name, Some(&query), hit.header("ETag"));
        assert_eq!(revalidated.status, 304);
        assert_eq!(
            revalidated.header("Cache-Control"),
            Some(WEB_UI_VERSIONED_CACHE_CONTROL)
        );
        // The version names the content, not one encoding of it.
        let zstd = respond_web_ui_asset(name, Some(&query), Some(&cfg), Some("zstd"), None);
        assert_eq!(zstd.header("Content-Encoding"), Some("zstd"));
        assert_eq!(
            zstd.header("Cache-Control"),
            Some(WEB_UI_VERSIONED_CACHE_CONTROL)
        );

        for stale in ["v=0000000000000000", "v=1", &query[..query.len() - 1]] {
            let miss = get(&cfg, name, Some(stale), None);
            assert_eq!((miss.status, &miss.body), (200, &plain.body), "{stale}");
            assert_eq!(miss.header("Cache-Control"), Some("no-cache"), "{stale}");
            assert_eq!(miss.header("ETag"), plain.header("ETag"));
        }
        for bad in [
            "x=1",
            "v=",
            "v",
            "v=a&v=b",
            "v=a%20",
            &format!("v={}", "a".repeat(65)),
        ] {
            assert_eq!(get(&cfg, name, Some(bad), None).status, 400, "{bad}");
        }
    }

    #[test]
    fn only_plain_local_script_and_link_urls_get_a_version() {
        let dir = crate::storage::tests::temp_root("fw-asset-versions");
        let assets = dir.join(WEB_UI_ASSETS_SUBDIR);
        fs::create_dir_all(assets.join("styles")).unwrap();
        fs::write(assets.join("app.js"), b"one").unwrap();
        fs::write(assets.join("styles/app.css"), b"two").unwrap();
        let (js, css) = (
            version_of(&blake3::hash(b"one")),
            version_of(&blake3::hash(b"two")),
        );
        let kept = concat!(
            "<script type=\"module\" src=\"/assets/app.js\"></script>",
            "<link rel=\"modulepreload\" href=\"/assets/app.js\">",
            "<script src=\"/assets/app.js?v=mine\"></script><script src=\"/assets/gone.js\"></script>",
            "<script src=\"https://example.test/assets/app.js\"></script>",
            "<script data-src=\"/assets/app.js\"></script><script src=\"/auth_gate.js\"></script>",
            "<script>import(\"./assets/app.js\")</script>",
        );
        fs::write(dir.join(WEB_UI_INDEX_FILENAME), format!(
            "<html>é<script defer src=\"/assets/app.js\"></script><script src=\"assets/app.js\"></script>\
             <link rel=\"stylesheet\"\n  href=\"./assets/styles/app.css\">{kept}</html>"
        )).unwrap();
        let html = page(&WebHostConfig::new().with_ui_dir(&dir));
        assert!(html.contains(&format!(
            "<script defer src=\"/assets/app.js?v={js}\"></script>"
        )));
        assert!(html.contains(&format!("<script src=\"assets/app.js?v={js}\"></script>")));
        assert!(html.contains(&format!("\n  href=\"./assets/styles/app.css?v={css}\">")));
        assert!(html.contains(kept));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_url_reached_from_two_tag_openings_is_listed_once() {
        let html = "<script <script src=\"/assets/app.js\"></script>";
        let end = html.find("app.js").unwrap() + "app.js".len();
        assert_eq!(asset_urls(html), [(end, "app.js")]);
    }

    #[test]
    fn asset_change_on_disk_gives_the_unchanged_index_a_new_version() {
        let dir = crate::storage::tests::temp_root("fw-asset-versions-change");
        let assets = dir.join(WEB_UI_ASSETS_SUBDIR);
        fs::create_dir_all(&assets).unwrap();
        fs::write(assets.join("app.js"), b"old").unwrap();
        fs::write(
            dir.join(WEB_UI_INDEX_FILENAME),
            b"<html><script src=\"/assets/app.js\"></script></html>",
        )
        .unwrap();
        let cfg = WebHostConfig::new().with_ui_dir(&dir);
        let old = version_in(&page(&cfg), "app.js");
        assert_eq!(version_in(&page(&cfg), "app.js"), old);
        assert_eq!(cfg.index_cache_stats(), (1, 1));

        fs::write(assets.join("app.js"), b"newer").unwrap();
        let stale = get(&cfg, "app.js", Some(&format!("v={old}")), None);
        assert_eq!(
            (stale.body.as_slice(), stale.header("Cache-Control")),
            (b"newer".as_slice(), Some("no-cache"))
        );
        let new = version_in(&page(&cfg), "app.js");
        assert_ne!(new, old);
        let fresh = get(&cfg, "app.js", Some(&format!("v={new}")), None);
        assert_eq!(
            fresh.header("Cache-Control"),
            Some(WEB_UI_VERSIONED_CACHE_CONTROL)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_bundled_asset_the_page_loads_is_versioned() {
        let mut cfg = WebHostConfig::new();
        cfg.demo_mode = true;
        let html = page(&cfg);
        assert!(html.matches("?v=").count() > 100);
        assert_eq!(
            asset_urls(&html),
            Vec::new(),
            "missing from EMBEDDED_WEB_UI_ASSETS"
        );
    }

    #[test]
    fn page_at_the_size_limit_is_served_without_versions() {
        let dir = crate::storage::tests::temp_root("fw-asset-versions-limit");
        fs::create_dir_all(dir.join(WEB_UI_ASSETS_SUBDIR)).unwrap();
        fs::write(dir.join(WEB_UI_ASSETS_SUBDIR).join("app.js"), b"one").unwrap();
        let index = "<html><script src=\"/assets/app.js\"></script></html>";
        fs::write(dir.join(WEB_UI_INDEX_FILENAME), index).unwrap();
        let cfg = WebHostConfig::new()
            .with_ui_dir(&dir)
            .with_max_web_ui_bytes(index.len());
        assert_eq!(page(&cfg), index);
        let _ = fs::remove_dir_all(&dir);
    }
}
