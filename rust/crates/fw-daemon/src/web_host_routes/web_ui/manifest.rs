//! `GET /assets/manifest.json`: content hashes of the dashboard this daemon serves now.
//!
//! The Android app compares them with the copy packed in its APK and loads a file locally
//! only when both hashes are equal. Hashes describe the served bytes, so an `index.html`
//! overlay or a file in `ui_dir` changes them. The list covers the assets shipped with the
//! daemon. A file that exists only in an overlay is not named, and no disk path is returned.
use super::*;
use sha2::{Digest, Sha256};

/// Reserved name below `/assets/`. A file with this name in `ui_dir` is never served.
pub(super) const MANIFEST_ASSET: &str = "manifest.json";
const MANIFEST_SCHEMA_VERSION: u32 = 1;

#[derive(Serialize)]
struct WebManifest<'a> {
    schema_version: u32,
    index_sha256: &'a str,
    assets: &'a BTreeMap<String, String>,
    bundle_hash: String,
}

/// Encoded manifest with everything that decided it.
#[derive(Debug)]
pub(in super::super) struct CachedManifest {
    index_etag: String,
    ui_dir: Option<PathBuf>,
    max_asset_bytes: usize,
    stamps: Vec<AssetStamp>,
    body: Vec<u8>,
}

impl CachedManifest {
    fn is_current(&self, cfg: &WebHostConfig, index: &CachedWebUiIndex) -> bool {
        self.index_etag == index.etag
            && self.ui_dir == cfg.ui_dir
            && self.max_asset_bytes == cfg.max_web_ui_asset_bytes
            && AssetStamp::all_current(&self.stamps)
    }
}

/// SHA-256 over `/ <index_sha256>` and one `<path> <hash>` line per asset in path order.
fn bundle_hash(index_sha256: &str, assets: &BTreeMap<String, String>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("{WEB_UI_INDEX_PATH} {index_sha256}\n"));
    for (path, hash) in assets {
        hasher.update(format!("{path} {hash}\n"));
    }
    hex::encode(hasher.finalize())
}

fn build(cfg: &WebHostConfig, index: &CachedWebUiIndex) -> CachedManifest {
    let mut stamps = Vec::new();
    let mut assets = BTreeMap::new();
    for (rel_path, _, _) in embedded_assets() {
        // Stamp first: a write between the two reads then expires this entry.
        stamps.extend(AssetStamp::of_asset(cfg, rel_path));
        if let Some(version) = asset_versions::served_version(cfg, rel_path) {
            assets.insert(format!("{WEB_UI_ASSETS_PREFIX}{rel_path}"), version);
        }
    }
    let index_sha256 = hex::encode(Sha256::digest(&index.raw_bytes));
    let manifest = WebManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        index_sha256: &index_sha256,
        assets: &assets,
        bundle_hash: bundle_hash(&index_sha256, &assets),
    };
    CachedManifest {
        index_etag: index.etag.clone(),
        ui_dir: cfg.ui_dir.clone(),
        max_asset_bytes: cfg.max_web_ui_asset_bytes,
        stamps,
        body: serde_json::to_vec(&manifest).expect("serializable manifest"),
    }
}

fn current(cfg: &WebHostConfig) -> Result<Arc<CachedManifest>, Response> {
    let index = load_web_ui_index(cfg)?;
    let cache = || cfg.index_cache.lock().unwrap_or_else(|e| e.into_inner());
    let cached = cache().manifest.clone();
    if let Some(hit) = cached.filter(|m| m.is_current(cfg, &index)) {
        return Ok(hit);
    }
    let fresh = Arc::new(build(cfg, &index));
    cache().manifest = Some(Arc::clone(&fresh));
    Ok(fresh)
}

pub(super) fn respond(
    query: Option<&str>,
    cfg: &WebHostConfig,
    accept_encoding: Option<&str>,
    if_none_match: Option<&str>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let manifest = match current(cfg) {
        Ok(manifest) => manifest,
        Err(resp) => return resp,
    };
    let raw = manifest.body.as_slice();
    let variant = asset_cache::representation(raw, negotiate(accept_encoding, raw.len()));
    let (body, coding, tag) = variant.parts(raw);
    let mut headers = vec![
        ("Cache-Control", WEB_UI_INDEX_CACHE_CONTROL.into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
        ("Vary", "Accept-Encoding".into()),
        ("ETag", tag.clone()),
    ];
    if if_none_match.is_some_and(|h| none_match(h, &tag)) {
        return Response { status: 304, headers, body: Vec::new() };
    }
    headers.push(("Content-Type", WEB_UI_CONTENT_TYPE_JSON.into()));
    headers.push(("Content-Length", body.len().to_string()));
    if let Some(coding) = coding {
        headers.push(("Content-Encoding", coding.name().into()));
    }
    Response { status: 200, headers, body: body.to_vec() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fetch(cfg: &WebHostConfig) -> Value {
        let resp = respond_web_ui_asset(MANIFEST_ASSET, None, Some(cfg), None, None);
        assert_eq!(resp.status, 200);
        assert_eq!(resp.header("Content-Type"), Some(WEB_UI_CONTENT_TYPE_JSON));
        assert_eq!(resp.header("Cache-Control"), Some("no-cache"));
        serde_json::from_slice(&resp.body).unwrap()
    }

    fn embedded() -> WebHostConfig {
        let mut cfg = WebHostConfig::new();
        cfg.bundled_web_ui = true;
        cfg
    }

    fn version(bytes: &[u8]) -> String {
        blake3::hash(bytes).to_hex()[..16].to_owned()
    }

    #[test]
    fn hashes_match_the_served_index_and_every_bundled_asset() {
        let cfg = embedded();
        let manifest = fetch(&cfg);
        assert_eq!(manifest["schema_version"], MANIFEST_SCHEMA_VERSION);
        let page = respond_web_ui_index(None, Some(&cfg));
        let index_sha256 = hex::encode(Sha256::digest(&page.body));
        assert_eq!(manifest["index_sha256"], index_sha256);
        // The Android app checks the page tag of `HEAD /` against this hash.
        assert_eq!(page.header("ETag"), Some(format!("\"{}\"", &index_sha256[..32]).as_str()));
        let assets: BTreeMap<String, String> =
            serde_json::from_value(manifest["assets"].clone()).unwrap();
        assert_eq!(assets.len(), embedded_assets().count());
        for (rel_path, _, bytes) in embedded_assets() {
            assert_eq!(assets[&format!("/assets/{rel_path}")], version(bytes), "{rel_path}");
        }
        assert_eq!(manifest["bundle_hash"], bundle_hash(&index_sha256, &assets));
    }

    #[test]
    fn overlay_and_asset_changes_update_the_manifest_without_naming_disk_files() {
        let dir = crate::storage::tests::temp_root("fw-web-manifest");
        let assets = dir.join(WEB_UI_ASSETS_SUBDIR);
        fs::create_dir_all(&assets).unwrap();
        let index = dir.join(WEB_UI_INDEX_FILENAME);
        // An index may name the manifest itself. Versioning it must not recurse.
        fs::write(&index, r#"<html><link rel="manifest" href="/assets/manifest.json"></html>"#).unwrap();
        fs::write(assets.join("peer_nodes.js"), b"one").unwrap();
        fs::write(assets.join("private_overlay.js"), b"secret").unwrap();
        fs::write(assets.join(MANIFEST_ASSET), b"{\"mine\":1}").unwrap();
        let cfg = WebHostConfig::new().with_ui_dir(&dir);
        let first = fetch(&cfg);
        assert_eq!(first["assets"]["/assets/peer_nodes.js"], version(b"one"));
        // A file missing from the directory falls back to the bundled bytes.
        let bundled = fetch(&embedded());
        let other = "/assets/boot_requests.js";
        assert_eq!(first["assets"][other], bundled["assets"][other]);
        assert_ne!(first["index_sha256"], bundled["index_sha256"]);
        let text = first.to_string();
        for leak in ["private_overlay", "manifest.json", "fw-web-manifest", "\\\\", ":\\"] {
            assert!(!text.contains(leak), "{leak}");
        }
        assert_eq!(fetch(&cfg), first);

        fs::write(assets.join("peer_nodes.js"), b"three").unwrap();
        let second = fetch(&cfg);
        assert_eq!(second["assets"]["/assets/peer_nodes.js"], version(b"three"));
        assert_eq!(second["index_sha256"], first["index_sha256"]);
        assert_ne!(second["bundle_hash"], first["bundle_hash"]);

        fs::write(&index, "<html>upgraded</html>").unwrap();
        let third = fetch(&cfg);
        assert_eq!(third["index_sha256"], hex::encode(Sha256::digest(b"<html>upgraded</html>")));
        assert_eq!(third["assets"], second["assets"]);
        fs::remove_file(assets.join("peer_nodes.js")).unwrap();
        assert_eq!(fetch(&cfg)["assets"], bundled["assets"]);

        let single = WebHostConfig::new().with_web_ui_index_path(&index);
        let overlay = fetch(&single);
        assert_eq!(overlay["index_sha256"], third["index_sha256"]);
        assert_eq!(overlay["assets"], bundled["assets"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_changed_bundle_part_updates_the_manifest() {
        let dir = crate::storage::tests::temp_root("fw-web-manifest-bundle");
        fs::create_dir_all(dir.join("assets/bundles/tour")).unwrap();
        // This page does not name the bundle, so only the manifest watches its parts.
        fs::write(dir.join(WEB_UI_INDEX_FILENAME), "<html></html>").unwrap();
        fs::write(dir.join("assets/bundles/tour.js"), "//#part tour/01.js\n").unwrap();
        fs::write(dir.join("assets/bundles/tour/01.js"), "one").unwrap();
        let cfg = WebHostConfig::new().with_ui_dir(&dir);
        let first = fetch(&cfg);
        assert_eq!(first["assets"]["/assets/bundles/tour.js"], version(b"one"));
        assert_eq!(first["assets"].get("/assets/bundles/tour/01.js"), None);
        fs::write(dir.join("assets/bundles/tour/01.js"), "three").unwrap();
        assert_eq!(fetch(&cfg)["assets"]["/assets/bundles/tour.js"], version(b"three"));
        // A bundle with a missing part is not served, so it is not listed.
        fs::remove_file(dir.join("assets/bundles/tour/01.js")).unwrap();
        assert_eq!(fetch(&cfg)["assets"].get("/assets/bundles/tour.js"), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_revalidates_compresses_and_rejects_queries() {
        let cfg = embedded();
        let get = |query, coding, tag| respond_web_ui_asset(MANIFEST_ASSET, query, Some(&cfg), coding, tag);
        let plain = get(None, None, None);
        let gzip = get(None, Some("gzip"), None);
        assert_eq!(gzip.header("Content-Encoding"), Some("gzip"));
        assert!(gzip.body.len() < plain.body.len());
        let again = get(None, None, plain.header("ETag"));
        assert_eq!((again.status, again.body.len()), (304, 0));
        assert_eq!(get(Some("v=1"), None, None).status, 400);
        assert_eq!(get(Some("path=c"), None, None).status, 400);
        let disabled = WebHostConfig::new();
        assert_eq!(respond_web_ui_asset(MANIFEST_ASSET, None, Some(&disabled), None, None).status, 404);
        // An asset the daemon refuses to serve is not listed.
        let dir = crate::storage::tests::temp_root("fw-web-manifest-limit");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(WEB_UI_INDEX_FILENAME), "<html></html>").unwrap();
        let limited = WebHostConfig::new().with_ui_dir(&dir).with_max_web_ui_asset_bytes(1);
        assert_eq!(fetch(&limited)["assets"], json!({}));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The bundled hashes are shared by the process, but each config has its own limit.
    #[test]
    fn cached_bundled_hashes_respect_each_config() {
        let name = "peer_nodes.js";
        let warm = embedded();
        assert_ne!(fetch(&warm)["assets"], json!({}));
        assert!(asset_versions::served_version(&warm, name).is_some());

        let limited = embedded().with_max_web_ui_asset_bytes(1);
        assert!(limited.ui_dir.is_none());
        assert_eq!(respond_web_ui_asset(name, None, Some(&limited), None, None).status, 503);
        assert_eq!(fetch(&limited)["assets"], json!({}));
        let page = respond_web_ui_index(None, Some(&limited));
        assert!(!String::from_utf8(page.body).unwrap().contains("peer_nodes.js?v="));

        let len = respond_web_ui_asset(name, None, Some(&warm), None, None).body.len();
        let exact = embedded().with_max_web_ui_asset_bytes(len);
        assert!(asset_versions::served_version(&exact, name).is_some());
        assert_eq!(asset_versions::served_version(&WebHostConfig::new(), name), None);
    }

    /// The APK builder reproduces the served index and hashes. Both sides check this fixture.
    #[test]
    fn apk_builder_fixture_matches_the_daemon() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/fixtures/web_shell");
        let expected_bytes = fs::read(root.join("expected-manifest.json")).unwrap();
        let expected: Value = serde_json::from_slice(&expected_bytes).unwrap();
        // The fixture stays outside the served directory rules: copy it to a plain one.
        let dir = crate::storage::tests::temp_root("fw-web-manifest-parity");
        for name in [
            "index.html",
            "assets/peer_nodes.js",
            "assets/styles/projects-overhaul.css",
            "assets/bundles/tour.js",
            "assets/bundles/tour/01.js",
            "assets/bundles/tour/02.js",
            "assets/bundles/dashboard.css",
            "assets/bundles/dashboard/01.css",
            "assets/bundles/dashboard/02.css",
        ] {
            fs::create_dir_all(dir.join(name).parent().unwrap()).unwrap();
            fs::copy(root.join("web").join(name), dir.join(name)).unwrap();
        }
        let manifest = fetch(&WebHostConfig::new().with_ui_dir(&dir));
        assert_eq!(manifest["index_sha256"], expected["index_sha256"]);
        let assets: BTreeMap<String, String> =
            serde_json::from_value(expected["assets"].clone()).unwrap();
        assert_eq!(assets.len(), 4);
        for (path, hash) in &assets {
            assert_eq!(manifest["assets"][path], *hash, "{path}");
        }
        let index_sha256 = expected["index_sha256"].as_str().unwrap();
        let same = WebManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            index_sha256,
            assets: &assets,
            bundle_hash: bundle_hash(index_sha256, &assets),
        };
        assert!(serde_json::to_vec(&same).unwrap() == expected_bytes, "the manifest bytes differ");
        let _ = fs::remove_dir_all(&dir);
    }
}
