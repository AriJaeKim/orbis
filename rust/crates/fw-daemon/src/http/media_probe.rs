//! Bounded inspection shared by probes and media responses.
use super::{Response, error, media_resolve::media_io};
use crate::uploads::media_magic::{self, SNIFF_BYTES};
use fw_contract::media::MediaProbeResponse;
use fw_http_proto::{SCHEMA_VERSION, json_bytes_response};
use std::{fs::File, io::Read, path::Path};

pub(super) struct Media {
    pub file: File,
    pub total: u64,
    pub mime: &'static str,
    pub name: String,
    pub download: bool,
    prefix: Vec<u8>,
}

pub(super) fn inspect(mut file: File, path: &Path, download: bool) -> Result<Media, Response> {
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let (mime, limit) = media_magic::format(&ext).ok_or_else(|| error(415, "unsupported_media_type"))?;
    let total = file.metadata().map_err(media_io)?.len();
    if total > limit as u64 {
        return Err(error(413, "media_too_large"));
    }
    let mut prefix = vec![0; (total as usize).min(SNIFF_BYTES)];
    file.read_exact(&mut prefix).map_err(media_io)?;
    if !media_magic::matches_mime(mime, &prefix) {
        return Err(error(415, "unsupported_media_type"));
    }
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    Ok(Media {
        file,
        total,
        mime,
        name,
        download,
        prefix,
    })
}

fn le16(b: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?).into())
}

fn be16(b: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?).into())
}

fn jpeg(mut b: &[u8]) -> Option<(u32, u32)> {
    b = b.get(2..)?;
    while let Some((&0xff, rest)) = b.split_first() {
        let (&marker, payload) = rest.split_first()?;
        match marker {
            0xff => b = rest,
            0xda | 0xd9 => break,
            0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => {
                if be16(payload, 0)? < 8 {
                    return None;
                }
                return Some((be16(payload, 5)?, be16(payload, 3)?));
            }
            _ => b = payload.get(be16(payload, 0)? as usize..)?,
        }
    }
    None
}

fn dimensions(mime: &str, b: &[u8]) -> Option<(u32, u32)> {
    let be32 = |at| Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?));
    let le24 = |at| Some(le16(b, at)? | (u32::from(*b.get(at + 2)?) << 16));
    let (w, h) = match mime {
        "image/png" if b.get(12..16)? == b"IHDR" => (be32(16)?, be32(20)?),
        "image/gif" => (le16(b, 6)?, le16(b, 8)?),
        "image/jpeg" => jpeg(b)?,
        "image/webp" => match b.get(12..16)? {
            b"VP8X" => (le24(24)? + 1, le24(27)? + 1),
            b"VP8 " if b.get(23..26)? == b"\x9d\x01\x2a" => {
                (le16(b, 26)? & 0x3fff, le16(b, 28)? & 0x3fff)
            }
            b"VP8L" if *b.get(20)? == 0x2f => {
                ((le16(b, 21)? & 0x3fff) + 1, ((le24(22)? >> 6) & 0x3fff) + 1)
            }
            _ => return None,
        },
        _ => return None,
    };
    (w > 0 && h > 0).then_some((w, h))
}

// Standard PCM layout only. Never infer duration from a compressed file's size.
fn wav_duration(b: &[u8], total: u64) -> Option<u64> {
    if b.get(12..16)? != b"fmt " || le16(b, 20)? != 1 || b.get(36..40)? != b"data" {
        return None;
    }
    let le32 = |at| Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as u64);
    let size = le32(40)?;
    if size + 44 > total {
        return None;
    }
    (size * 1000).checked_div(le32(28)?).filter(|ms| *ms > 0)
}

pub(super) fn respond(media: &Media) -> Response {
    let (width, height) = dimensions(media.mime, &media.prefix).unzip();
    let body = MediaProbeResponse {
        ok: true,
        schema_version: SCHEMA_VERSION,
        mime: media.mime.into(),
        size_bytes: media.total,
        width,
        height,
        duration_ms: if media.mime == "audio/wav" {
            wav_duration(&media.prefix, media.total)
        } else {
            None
        },
        pages: None,
    };
    json_bytes_response(200, serde_json::to_vec(&body).expect("serializable probe"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;
    use std::io::Seek;

    #[test]
    fn probe_is_bounded_and_unknown_fields_are_null() {
        let dir = TempDir::new("media-probe");
        let path = dir.path().join("large.mp3");
        std::fs::write(&path, b"ID3").unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(32 << 20)
            .unwrap();
        let mut media = inspect(File::open(&path).unwrap(), &path, false).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&respond(&media).body).unwrap();
        assert_eq!(media.file.stream_position().unwrap(), SNIFF_BYTES as u64);
        assert_eq!(value["size_bytes"], 32 << 20);
        for key in ["width", "height", "pages", "duration_ms"] {
            assert!(value.get(key).unwrap().is_null());
        }
        assert_eq!(
            dimensions("image/png", super::super::tests::PNG),
            Some((1, 1))
        );
        assert_eq!(dimensions("image/gif", b"GIF89a\0\0\x01\0"), None);
    }
}
