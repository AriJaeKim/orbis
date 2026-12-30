//! The extension selects a candidate. Only a matching signature permits delivery.
use crate::html_render_safety::{
    MIME_GIF, MIME_JPEG, MIME_PDF, MIME_PNG, MIME_SVG, MIME_WEBP, file_header_mime_type,
    image_mime_from_bytes,
};

pub(crate) const SNIFF_BYTES: usize = 8192;
const MIB: usize = 1024 * 1024;
pub(crate) const RASTER_LIMIT: usize = 15 * MIB;
pub(crate) const SVG_LIMIT: usize = 4 * MIB;

pub(crate) fn format(ext: &str) -> Option<(&'static str, usize)> {
    Some(match ext {
        "png" => (MIME_PNG, RASTER_LIMIT),
        "jpeg" | "jpg" => (MIME_JPEG, RASTER_LIMIT),
        "gif" => (MIME_GIF, RASTER_LIMIT),
        "webp" => (MIME_WEBP, RASTER_LIMIT),
        "svg" => (MIME_SVG, SVG_LIMIT),
        "mp4" | "m4v" => ("video/mp4", 64 * MIB),
        "mov" => ("video/quicktime", 64 * MIB),
        "webm" => ("video/webm", 64 * MIB),
        "mp3" => ("audio/mpeg", 32 * MIB),
        "wav" => ("audio/wav", 32 * MIB),
        "ogg" => ("audio/ogg", 32 * MIB),
        "m4a" => ("audio/mp4", 32 * MIB),
        "pdf" => (MIME_PDF, 25 * MIB),
        _ => return None,
    })
}

fn layer_three(bytes: &[u8]) -> bool {
    let [0xff, flags, rates, mode, ..] = bytes else {
        return false;
    };
    // Eleven sync bits, MPEG-1 or MPEG-2, Layer III. Exclude reserved bitrate,
    // sample rate and emphasis values. Bitrate index zero denotes free format.
    matches!(flags & 0xfe, 0xfa | 0xf2) && rates >> 4 != 15 && rates & 12 != 12 && mode & 3 != 2
}

pub(crate) fn matches_mime(mime: &str, bytes: &[u8]) -> bool {
    let b = &bytes[..bytes.len().min(SNIFF_BYTES)];
    let brand = || {
        if b.get(4..8) == Some(b"ftyp") {
            b.get(8..12)
        } else {
            None
        }
    };
    match mime {
        MIME_SVG => file_header_mime_type(b) == Some(MIME_SVG),
        MIME_PDF => b.starts_with(b"%PDF-"),
        "video/mp4" => matches!(
            brand(),
            Some(
                b"isom"
                    | b"iso2"
                    | b"iso3"
                    | b"iso4"
                    | b"iso5"
                    | b"iso6"
                    | b"mp41"
                    | b"mp42"
                    | b"avc1"
                    | b"M4V "
                    | b"MSNV"
                    | b"dash"
            )
        ),
        "video/quicktime" => brand() == Some(b"qt  "),
        "video/webm" => b.starts_with(b"\x1a\x45\xdf\xa3") && b.windows(4).any(|w| w == b"webm"),
        "audio/mpeg" => b.starts_with(b"ID3") || layer_three(b),
        "audio/wav" => b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WAVE"),
        "audio/ogg" => b.starts_with(b"OggS"),
        "audio/mp4" => matches!(brand(), Some(b"M4A " | b"M4B " | b"mp42" | b"isom")),
        _ => image_mime_from_bytes(b) == Some(mime),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_and_container_brands_are_not_interchangeable() {
        for (ext, bytes) in [
            ("svg", b"<?xml version='1.0'?><svg/>".as_slice()),
            ("gif", b"GIF89a"),
            ("webp", b"RIFF1234WEBP"),
            ("mov", b"0000ftypqt  "),
            ("webm", b"\x1a\x45\xdf\xa3\x42\x82\x84webm"),
            ("m4v", b"0000ftypM4V "),
            ("mp4", b"0000ftypiso6"),
            ("mp3", b"ID3"),
            ("mp3", b"\xff\xfb\x90\x00"),
            ("mp3", b"\xff\xf2\x80\x00"),
            ("wav", b"RIFF1234WAVE"),
            ("ogg", b"OggS"),
            ("m4a", b"0000ftypM4B "),
            ("m4a", b"0000ftypmp42"),
            ("m4a", b"0000ftypisom"),
            ("pdf", b"%PDF-1.7"),
        ] {
            let (mime, _) = format(ext).unwrap();
            assert!(matches_mime(mime, bytes), "{ext}");
            assert!(!matches_mime(mime, b"wrong"));
        }
        for bad in [
            b"\xff\xfb\xfc\0",
            b"\xff\xff\x80\0",
            b"\xff\xf3\x8c\0",
            b"\xff\xe3\x80\0",
        ] {
            assert!(!matches_mime("audio/mpeg", bad));
        }
        for bad in [
            b"0000ftypqt  ",
            b"0000ftypM4A ",
            b"0000ftypavif",
            b"0000ftypfake",
        ] {
            assert!(!matches_mime("video/mp4", bad));
        }
        let mut late = b"\x1a\x45\xdf\xa3".to_vec();
        late.resize(SNIFF_BYTES, 0);
        late.extend_from_slice(b"webm");
        assert!(!matches_mime("video/webm", &late));
    }
}
