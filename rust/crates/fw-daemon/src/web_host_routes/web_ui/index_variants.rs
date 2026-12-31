//! Compressed forms of the dashboard index, built once per file generation.
use super::*;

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
