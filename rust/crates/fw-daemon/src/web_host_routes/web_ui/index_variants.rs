//! Loading the dashboard index: stitching its partials, then compressing once per generation.
//!
//! A line holding only `<!--#part partials/<name>.html-->` is replaced by that file's bytes.
//! The embedded index and a disk index use the same rules.
use super::*;
use std::borrow::Cow;

const PART_MARKER: &[u8] = b"<!--#part";
const PART_OPEN: &[u8] = b"<!--#part ";
const PART_CLOSE: &[u8] = b"-->";
const PART_DIR: &str = "partials";
const MAX_INDEX_PARTIALS: usize = 64;

fn mentions_part(bytes: &[u8]) -> bool {
    bytes.windows(PART_MARKER.len()).any(|w| w == PART_MARKER)
}

/// The target of a line that is a directive.
fn directive(line: &[u8]) -> Option<&[u8]> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    line.strip_prefix(PART_OPEN)?.strip_suffix(PART_CLOSE)
}

/// The file name of a `partials/<name>.html` target. Every other shape is refused.
fn part_file(target: &[u8]) -> Option<&str> {
    let rel = std::str::from_utf8(target).ok()?.trim();
    match parse_safe_asset_segments(rel)?.as_slice() {
        &[PART_DIR, file] if file.ends_with(".html") => Some(file),
        _ => None,
    }
}

/// `shell` with each directive line replaced by the bytes `read_part` returns. Not recursive.
fn stitch(
    shell: &[u8],
    max_bytes: usize,
    mut read_part: impl FnMut(&str) -> Result<Cow<'static, [u8]>, Response>,
) -> Result<Vec<u8>, Response> {
    let mut out = Vec::with_capacity(shell.len());
    let mut parts = 0;
    for line in shell.split_inclusive(|byte| *byte == b'\n') {
        let bytes = match directive(line) {
            None => Cow::Borrowed(line),
            Some(target) => {
                let file = part_file(target).ok_or_else(|| error(403, "web_ui_forbidden"))?;
                parts += 1;
                if parts > MAX_INDEX_PARTIALS {
                    return Err(error(503, "web_ui_too_large"));
                }
                let part = read_part(file)?;
                if mentions_part(&part) {
                    return Err(error(500, "web_ui_invalid_partial"));
                }
                part
            }
        };
        if out.len().saturating_add(bytes.len()) > max_bytes {
            return Err(error(503, "web_ui_too_large"));
        }
        out.extend_from_slice(&bytes);
    }
    Ok(out)
}

/// The built-in dashboard, stitched once. `None` only if the build's own table is wrong.
pub(super) fn embedded_index_bytes() -> Option<&'static [u8]> {
    static STITCHED: OnceLock<Option<Box<[u8]>>> = OnceLock::new();
    STITCHED
        .get_or_init(|| {
            stitch(embedded_assets::EMBEDDED_WEB_UI_INDEX, usize::MAX, |file| {
                embedded_partials::EMBEDDED_WEB_UI_PARTIALS
                    .iter()
                    .find(|(path, _)| part_file(path.as_bytes()) == Some(file))
                    .map(|(_, bytes)| Cow::Borrowed(*bytes))
                    .ok_or_else(|| error(500, "web_ui_invalid_partial"))
            })
            .ok()
            .map(Vec::into_boxed_slice)
        })
        .as_deref()
}

/// Stitch a disk index with the partials beside it, and stamp them for cache invalidation.
/// A disk index never borrows embedded partials.
pub(super) fn stitch_disk_index(
    cfg: &WebHostConfig,
    index_path: &Path,
    raw: Vec<u8>,
) -> Result<(Vec<u8>, Vec<AssetStamp>), Response> {
    if !mentions_part(&raw) {
        return Ok((raw, Vec::new()));
    }
    let forbidden = || error(403, "web_ui_forbidden");
    let base = index_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    validate_dir_path(base).map_err(|_| forbidden())?;
    let root = fs::canonicalize(base).map_err(|_| forbidden())?;
    let dir = base.join(PART_DIR);
    let mut stamps = Vec::new();
    let stitched = stitch(&raw, cfg.max_web_ui_bytes, |file| {
        let path = dir.join(file);
        // Stamp before reading, so an edit that races the read is noticed next time.
        let stamp = AssetStamp::read(path.clone());
        let (bytes, _) = read_bounded_regular_file(
            &path,
            cfg.max_web_ui_bytes,
            "web_ui_partial_missing",
            "web_ui_forbidden",
            "web_ui_read_failed",
            "web_ui_too_large",
        )?;
        if !fs::canonicalize(&path).is_ok_and(|real| real.starts_with(&root)) {
            return Err(forbidden());
        }
        stamps.push(stamp);
        Ok(Cow::Owned(bytes))
    })?;
    Ok((stitched, stamps))
}

pub(super) fn load_web_ui_index(cfg: &WebHostConfig) -> Result<Arc<CachedWebUiIndex>, Response> {
    // An explicit overlay must pass the disk checks, even when it disappears.
    if cfg.ui_dir.is_some() || cfg.web_ui_index_path.is_some() {
        return load_or_cache_web_ui_index(cfg, &resolve_web_ui_index_path(cfg)?);
    }
    if !cfg.has_web_ui() {
        return Err(error(404, "not_found"));
    }
    load_embedded_index(cfg)
}

pub(super) fn load_embedded_index(cfg: &WebHostConfig) -> Result<Arc<CachedWebUiIndex>, Response> {
    let bytes = embedded_index_bytes().ok_or_else(|| error(500, "web_ui_invalid_partial"))?;
    if bytes.len() > cfg.max_web_ui_bytes {
        return Err(error(503, "web_ui_too_large"));
    }
    // An empty cache key cannot match a validated regular file. Never open it.
    let key = Path::new("");
    let mtime = SystemTime::UNIX_EPOCH;
    let len = bytes.len() as u64;
    if let Some(hit) = cached_index(cfg, key, mtime, len) {
        return Ok(hit);
    }
    prepare_web_ui_index(cfg, key, bytes.to_vec(), len, Some(mtime), Vec::new())
}

/// The index is compressed once per generation, so it can afford more than the level 3
/// used per response. That level left it larger than gzip.
const INDEX_ZSTD_LEVEL: i32 = 11;

impl CachedWebUiIndex {
    /// Bytes and entity tag for `coding`. A concurrent caller waits for the first compression.
    pub(super) fn encoded(&self, coding: Coding) -> Option<&(Vec<u8>, String)> {
        let slot = match coding {
            Coding::Gzip => &self.gzip,
            Coding::Zstd => &self.zstd,
        };
        slot.get_or_init(|| {
            let bytes = match coding {
                Coding::Gzip => gzip_compress(&self.raw_bytes),
                Coding::Zstd => zstd_with_level(&self.raw_bytes, INDEX_ZSTD_LEVEL),
            }
            .ok()?;
            let tag = etag(&bytes);
            Some((bytes, tag))
        })
        .as_ref()
    }
}

impl WebHostConfig {
    /// Load and compress the index before the first browser asks. Run on a background thread.
    pub(crate) fn prewarm_index(&self) {
        if self.has_web_ui()
            && let Ok(index) = load_web_ui_index(self)
        {
            for coding in [Coding::Zstd, Coding::Gzip] {
                index.encoded(coding);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prewarmed_index_serves_identical_bytes_and_revalidates() {
        let cfg = WebHostConfig::new();
        let cfg = WebHostConfig { demo_mode: true, ..cfg };
        cfg.prewarm_index();
        assert_eq!(cfg.index_cache_stats(), (0, 1));
        let index = load_web_ui_index(&cfg).unwrap();
        assert!(index.gzip.get().is_some() && index.zstd.get().is_some());
        let get = |coding: Option<&str>, tag: Option<&str>| {
            respond_web_ui_index_with_token(None, Some(&cfg), None, coding, tag, false)
        };
        let plain = get(None, None);
        let gzip = get(Some("gzip"), None);
        assert_eq!(gzip.header("Content-Encoding"), Some("gzip"));
        assert_eq!(gzip.body, gzip_compress(&plain.body).unwrap());
        let mut decoded = Vec::new();
        flate2::read::GzDecoder::new(gzip.body.as_slice())
            .read_to_end(&mut decoded)
            .unwrap();
        assert!(decoded == plain.body, "gzip must decode to the identity bytes");
        let zstd = get(Some("zstd"), None);
        assert_eq!(zstd.header("Content-Encoding"), Some("zstd"));
        assert!(zstd.body.len() < gzip.body.len(), "zstd {} gzip {}", zstd.body.len(), gzip.body.len());
        assert!(zstd::bulk::decompress(&zstd.body, plain.body.len()).unwrap() == plain.body);
        let revalidated = get(Some("gzip"), gzip.header("ETag"));
        assert_eq!((revalidated.status, revalidated.body.len()), (304, 0));
        // The same generation was used throughout: nothing was loaded or compressed again.
        assert_eq!(cfg.index_cache_stats().1, 1);
        assert_eq!(get(Some("gzip"), plain.header("ETag")).status, 200);
    }

    #[test]
    fn prewarm_without_a_dashboard_loads_nothing() {
        let cfg = WebHostConfig::new();
        cfg.prewarm_index();
        assert_eq!(cfg.index_cache_stats(), (0, 0));
    }
}
