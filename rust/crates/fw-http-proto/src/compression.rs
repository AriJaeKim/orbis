//! `Accept-Encoding` negotiation and gzip/zstd body compression.

use std::io::{self, Write};
use std::sync::Mutex;
use zstd::bulk::Compressor;

pub const MIN_COMPRESS_BYTES: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Coding {
    Gzip,
    Zstd,
}

impl Coding {
    pub fn name(self) -> &'static str {
        match self {
            Self::Gzip => "gzip",
            Self::Zstd => "zstd",
        }
    }

    pub fn compress(self, bytes: &[u8]) -> io::Result<Vec<u8>> {
        match self {
            Self::Gzip => gzip_with_level(bytes, flate2::Compression::fast()),
            Self::Zstd => zstd_compress(bytes),
        }
    }
}

// RFC 9110 section 12.4.2: integer thousandths, no exponent or extra digits.
pub fn parse_qvalue(param: &str) -> u16 {
    let Some((key, value)) = param.trim().split_once('=') else {
        return 0;
    };
    if !key.trim().eq_ignore_ascii_case("q") {
        return 0;
    }
    let value = value.trim();
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return 0;
    }
    match whole {
        "1" if fraction.bytes().all(|b| b == b'0') => 1000,
        "0" => fraction
            .bytes()
            .zip([100, 10, 1])
            .map(|(b, weight)| u16::from(b - b'0') * weight)
            .sum(),
        _ => 0,
    }
}

pub fn negotiate(header: Option<&str>, len: usize) -> Option<Coding> {
    if len < MIN_COMPRESS_BYTES {
        return None;
    }
    let (mut gzip, mut zstd, mut identity, mut wildcard) = (None, None, None, None);
    for item in header?.split(',') {
        let mut parts = item.splitn(2, ';');
        let slot = match parts.next()?.trim() {
            "*" => &mut wildcard,
            name if name.eq_ignore_ascii_case("gzip") => &mut gzip,
            name if name.eq_ignore_ascii_case("zstd") => &mut zstd,
            name if name.eq_ignore_ascii_case("identity") => &mut identity,
            _ => continue,
        };
        let q = parts.next().map_or(1000, parse_qvalue);
        // Preserve explicit exclusions even across repeated header fields.
        *slot = Some(slot.unwrap_or(q).min(q));
    }
    let gzip = gzip.or(wildcard).unwrap_or(0);
    let zstd = zstd.or(wildcard).unwrap_or(0);
    if gzip.max(zstd) == 0 || identity.unwrap_or(0) > gzip.max(zstd) {
        None
    } else if zstd >= gzip {
        Some(Coding::Zstd)
    } else {
        Some(Coding::Gzip)
    }
}

/// Exposed for the hot_paths benchmark.
#[doc(hidden)]
pub fn zstd_compress(input: &[u8]) -> io::Result<Vec<u8>> {
    zstd_with_level(input, DEFAULT_ZSTD_LEVEL)
}

const DEFAULT_ZSTD_LEVEL: i32 = 3;
const MAX_ZSTD_POOL_SIZE: usize = 4;
static ZSTD_POOL: Mutex<Vec<Compressor<'static>>> = Mutex::new(Vec::new());

fn recycle(pool: &Mutex<Vec<Compressor<'static>>>, compressor: Compressor<'static>) {
    let mut idle = pool.lock().unwrap_or_else(|e| e.into_inner());
    if idle.len() < MAX_ZSTD_POOL_SIZE {
        idle.push(compressor);
    }
}

pub fn zstd_with_level(input: &[u8], level: i32) -> io::Result<Vec<u8>> {
    // Keep large, one-off index compression contexts out of the response pool.
    if level != DEFAULT_ZSTD_LEVEL {
        return zstd::bulk::compress(input, level);
    }
    let idle = ZSTD_POOL.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let mut compressor = match idle {
        Some(c) => c,
        None => Compressor::new(level)?,
    };
    let bytes = compressor.compress(input)?;
    recycle(&ZSTD_POOL, compressor);
    Ok(bytes)
}

/// Exposed for the hot_paths benchmark.
#[doc(hidden)]
pub fn gzip_compress(input: &[u8]) -> io::Result<Vec<u8>> {
    gzip_with_level(input, flate2::Compression::default())
}

pub fn gzip_with_level(input: &[u8], level: flate2::Compression) -> io::Result<Vec<u8>> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), level);
    encoder.write_all(input)?;
    encoder.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zstd_frames_are_independent_across_reuse_and_level_changes() {
        let binary: Vec<u8> = (0..=255).cycle().take(65536).collect();
        for (input, level) in [
            (binary.as_slice(), 3),
            (&[][..], 3),
            (b"index", 11),
            (b"next", 3),
        ] {
            let frame = zstd_with_level(input, level).unwrap();
            assert_eq!(frame, zstd::bulk::compress(input, level).unwrap());
            assert_eq!(zstd::bulk::decompress(&frame, input.len()).unwrap(), input);
        }
    }

    #[test]
    fn excess_idle_compressors_are_dropped() {
        let pool = Mutex::new(Vec::new());
        for _ in 0..MAX_ZSTD_POOL_SIZE + 2 {
            recycle(&pool, Compressor::new(DEFAULT_ZSTD_LEVEL).unwrap());
        }
        assert_eq!(pool.into_inner().unwrap().len(), MAX_ZSTD_POOL_SIZE);
    }
}
