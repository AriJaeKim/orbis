//! Bounded inspection shared by probes and media responses.
use super::{Response, error, media_resolve::media_io};
use crate::html_render_safety::{MAX_PAGE_BYTES, is_html_document};
use crate::uploads::media_magic::{self, SNIFF_BYTES};
use fw_contract::media::{MediaKind, MediaProbeResponse};
use fw_http_proto::{SCHEMA_VERSION, json_bytes_response};
use std::{fs::File, io::Read, path::Path};

pub(super) struct Media {
    pub file: File,
    pub total: u64,
    pub modified: chrono::DateTime<chrono::Utc>,
    pub etag: String,
    kind: MediaKind,
    refusal: Option<String>,
    pub mime: &'static str,
    pub name: String,
    pub download: bool,
    prefix: Vec<u8>,
}

fn probe_format(ext: &str) -> Option<(&'static str, usize)> {
    let mime = match ext {
        "html" | "htm" => return Some(("text/html", MAX_PAGE_BYTES as usize)),
        "diff" | "patch" => "text/x-diff",
        "markdown" | "mdx" => "text/markdown",
        "tsv" => "text/tab-separated-values",
        "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "java" | "kt" | "swift" | "c"
        | "cc" | "cpp" | "h" | "hpp" | "cs" | "rb" | "sh" | "ps1" | "sql" | "toml" | "css"
        | "rst" | "adoc" => "text/plain",
        "txt" | "md" | "csv" | "json" | "zip" => {
            crate::uploads::ATTACHMENT_MIME_ALLOWLIST
                .iter()
                .find(|(_, suffix)| *suffix == ext)?
                .0
        }
        _ => return None,
    };
    Some((mime, crate::workspace_routes::MAX_WORKSPACE_FILE_BYTES))
}

fn document_prefix(ext: &str, prefix: &[u8], total: u64) -> bool {
    if ext == "zip" {
        return crate::uploads::bytes_match_ext(ext, prefix);
    }
    // A valid UTF-8 character can straddle the sniff boundary.
    let end = match std::str::from_utf8(prefix) {
        Ok(_) => prefix.len(),
        Err(e) if e.error_len().is_none() && total > prefix.len() as u64 => e.valid_up_to(),
        Err(_) => return false,
    };
    !prefix.contains(&0) && crate::uploads::bytes_match_ext("txt", &prefix[..end])
}

pub(super) fn inspect(
    mut file: File,
    path: &Path,
    download: bool,
    probe: bool,
) -> Result<Media, Response> {
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let (mime, limit) = media_magic::format(&ext)
        .or_else(|| if probe { probe_format(&ext) } else { None })
        .ok_or_else(|| error(415, "unsupported_media_type"))?;
    let meta = file.metadata().map_err(media_io)?;
    let total = meta.len();
    let modified = chrono::DateTime::<chrono::Utc>::from(meta.modified().map_err(media_io)?);
    let etag = format!(
        r#""{total:x}-{:x}-{:09}""#,
        modified.timestamp(),
        modified.timestamp_subsec_nanos()
    );
    if !probe && total > limit as u64 {
        return Err(error(413, "media_too_large"));
    }
    let mut prefix = vec![0; total.min(SNIFF_BYTES as u64) as usize];
    file.read_exact(&mut prefix).map_err(media_io)?;
    let kind = match mime {
        "image/svg+xml" => MediaKind::Svg,
        "application/pdf" => MediaKind::Pdf,
        "text/html" => MediaKind::Html,
        _ if mime.starts_with("image/") => MediaKind::Image,
        _ if mime.starts_with("video/") => MediaKind::Video,
        _ if mime.starts_with("audio/") => MediaKind::Audio,
        _ => MediaKind::Document,
    };
    let valid = match kind {
        MediaKind::Html => is_html_document(&prefix),
        MediaKind::Document => document_prefix(&ext, &prefix, total),
        _ => media_magic::matches_mime(mime, &prefix),
    };
    if !valid {
        return Err(error(415, "unsupported_media_type"));
    }
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let refusal = if total > limit as u64 {
        Some("media_too_large".into())
    } else if ext == "zip" {
        Some("unsupported_preview".into())
    } else {
        None
    };
    Ok(Media {
        file,
        modified,
        etag,
        kind,
        refusal,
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
        kind: media.kind,
        bytes: media.total,
        filename: media.name.clone(),
        range_supported: media.refusal.is_none()
            && !matches!(media.kind, MediaKind::Document | MediaKind::Html),
        previewable: media.refusal.is_none(),
        etag: Some(media.etag.clone()),
        refusal_reason: media.refusal.clone(),
        width,
        height,
        duration_ms: if media.mime == "audio/wav" {
            wav_duration(&media.prefix, media.total)
        } else {
            None
        },
        page_count: None,
    };
    json_bytes_response(200, serde_json::to_vec(&body).expect("serializable probe"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;
    use std::io::Seek;

    #[test]
    fn probe_is_bounded_and_unknown_measurements_are_omitted() {
        let dir = TempDir::new("media-probe");
        let path = dir.path().join("large.mp3");
        std::fs::write(&path, b"ID3").unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(32 << 20)
            .unwrap();
        let mut media = inspect(File::open(&path).unwrap(), &path, false, true).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&respond(&media).body).unwrap();
        assert_eq!(media.file.stream_position().unwrap(), SNIFF_BYTES as u64);
        assert_eq!(value["bytes"], 32 << 20);
        for key in [
            "width",
            "height",
            "pages",
            "page_count",
            "size_bytes",
            "duration_ms",
            "refusal_reason",
        ] {
            assert!(value.get(key).is_none());
        }
        assert_eq!(
            dimensions("image/png", super::super::tests::PNG),
            Some((1, 1))
        );
        assert_eq!(dimensions("image/gif", b"GIF89a\0\0\x01\0"), None);
    }

    #[test]
    fn probe_only_types_are_never_served_as_local_media() {
        use crate::workspace_routes::WorkspaceRoots;
        let dir = TempDir::new("media-probe-docs");
        let mut roots = WorkspaceRoots::new();
        roots.insert("repo", dir.path().to_owned());
        let request = |route: &str, name: &str| {
            let raw = format!(
                "GET /v1/media/{route}?path=workspace://repo/{name} HTTP/1.1\r\nHost: localhost\r\n\r\n"
            );
            super::super::respond(
                &fw_http_proto::parse_head(raw.as_bytes()).unwrap(),
                Some(&roots),
                None,
                None,
                None,
            )
        };
        for (ext, mime, kind, data) in [
            ("html", "text/html", "html", "<html>hello"),
            ("HTM", "text/html", "html", "<!doctype html>"),
            ("md", "text/markdown", "document", "# heading"),
            ("mdx", "text/markdown", "document", "# title"),
            ("tsv", "text/tab-separated-values", "document", "a\tb"),
            ("rs", "text/plain", "document", "fn main() {}"),
            ("csv", "text/csv", "document", "abc,def"),
            ("json", "application/json", "document", "{}"),
            ("diff", "text/x-diff", "document", "+line"),
            ("txt", "text/plain", "document", "hello"),
        ] {
            let name = format!("sample.{ext}");
            std::fs::write(dir.path().join(&name), data).unwrap();
            assert_eq!(request("local", &name).status, 415);
            let response = request("probe", &name);
            assert_eq!(response.status, 200, "{name}");
            let info: MediaProbeResponse = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(serde_json::to_value(info.kind).unwrap(), kind);
            assert_eq!(info.mime, mime);
            assert_eq!(info.filename, name);
            assert!(!info.range_supported && info.previewable);
        }
        std::fs::write(dir.path().join("fake.htm"), b"not html").unwrap();
        assert_eq!(request("probe", "fake.htm").status, 415);
        std::fs::write(dir.path().join("binary.txt"), b"bad\0data").unwrap();
        assert_eq!(request("probe", "binary.txt").status, 415);
        std::fs::write(dir.path().join("big.md"), vec![b'x'; 200_000]).unwrap();
        let info: MediaProbeResponse =
            serde_json::from_slice(&request("probe", "big.md").body).unwrap();
        assert!(!info.previewable);
        assert_eq!(info.refusal_reason.as_deref(), Some("media_too_large"));
    }
}
