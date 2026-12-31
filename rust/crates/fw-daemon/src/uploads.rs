//! Base64 data-URL attachment decoding, validation and bounded upload storage.

#[path = "media_magic.rs"]
pub(crate) mod media_magic;

pub(crate) use crate::ports::paths::has_parent_dir_component;
use crate::{
    html_render_safety::{
        MIME_PDF, MIME_SQLITE, MIME_ZIP,
        file_header_mime_type, image_mime_from_bytes,
    },
    storage::{atomic, ensure_dir_no_reparse, nonce, verify_parent_no_reparse},
};
use chrono::{DateTime, Utc};
use std::{
    fmt, io,
    path::{Path, PathBuf},
};

pub trait UploadConfig {
    fn uploads_dir(&self) -> Option<&Path>;
}

/// Upper bound on `POST /v1/prompt` request bodies when `uploads_dir` is configured (24 MiB).
pub const MAX_PROMPT_WITH_IMAGES_BODY_BYTES: usize = 24 * 1024 * 1024;
/// Upper bound on each decoded base64 attachment (12 MiB).
pub const MAX_PROMPT_ATTACHMENT_BYTES: usize = 12 * 1024 * 1024;
/// Upper bound on each decoded base64 image attachment (6 MiB) for legacy image-only helpers.
pub const MAX_PROMPT_IMAGE_BYTES: usize = 6 * 1024 * 1024;

/// Errors produced when validating, decoding, or saving base64 attachments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageAttachmentError {
    InvalidDataUrl(&'static str),
    UnsupportedMime(&'static str),
    InvalidBase64(&'static str),
    Empty,
    TooLarge,
    UnsafePath(&'static str),
    Io(String),
}

/// Alias for [`ImageAttachmentError`] covering photos, videos, and document attachments.
pub type AttachmentError = ImageAttachmentError;

impl fmt::Display for ImageAttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDataUrl(msg)
            | Self::UnsupportedMime(msg)
            | Self::InvalidBase64(msg)
            | Self::UnsafePath(msg) => f.write_str(msg),
            Self::Empty => f.write_str("attachment payload must not be empty"),
            Self::TooLarge => f.write_str("attachment exceeds size limit"),
            Self::Io(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ImageAttachmentError {}

pub(crate) fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub(crate) fn base64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub(crate) fn decode_base64_bounded(
    encoded: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, ImageAttachmentError> {
    if encoded.is_empty() {
        return Err(ImageAttachmentError::Empty);
    }
    if !encoded.is_ascii() || !encoded.len().is_multiple_of(4) {
        return Err(ImageAttachmentError::InvalidBase64(
            "base64 payload must be ASCII with length multiple of 4",
        ));
    }
    let bytes = encoded.as_bytes();
    let pad = if bytes.ends_with(b"==") {
        2usize
    } else if bytes.ends_with(b"=") {
        1usize
    } else {
        0usize
    };
    let decoded_len = (bytes.len() / 4) * 3 - pad;
    if decoded_len == 0 {
        return Err(ImageAttachmentError::Empty);
    }
    if decoded_len > max_bytes {
        return Err(ImageAttachmentError::TooLarge);
    }

    let mut out = Vec::with_capacity(decoded_len);
    let (chunks, _) = bytes.as_chunks::<4>();
    let num_chunks = chunks.len();
    for (idx, chunk) in chunks.iter().enumerate() {
        let is_last = idx + 1 == num_chunks;
        let v0 = base64_val(chunk[0]).ok_or(ImageAttachmentError::InvalidBase64(
            "invalid base64 character",
        ))?;
        let v1 = base64_val(chunk[1]).ok_or(ImageAttachmentError::InvalidBase64(
            "invalid base64 character",
        ))?;
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' || (v1 & 0x0f) != 0 {
                return Err(ImageAttachmentError::InvalidBase64(
                    "invalid base64 padding",
                ));
            }
            out.push((v0 << 2) | (v1 >> 4));
        } else if chunk[3] == b'=' {
            if !is_last {
                return Err(ImageAttachmentError::InvalidBase64(
                    "invalid base64 padding",
                ));
            }
            let v2 = base64_val(chunk[2]).ok_or(ImageAttachmentError::InvalidBase64(
                "invalid base64 character",
            ))?;
            if (v2 & 0x03) != 0 {
                return Err(ImageAttachmentError::InvalidBase64(
                    "invalid base64 padding",
                ));
            }
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
        } else {
            let v2 = base64_val(chunk[2]).ok_or(ImageAttachmentError::InvalidBase64(
                "invalid base64 character",
            ))?;
            let v3 = base64_val(chunk[3]).ok_or(ImageAttachmentError::InvalidBase64(
                "invalid base64 character",
            ))?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
            out.push((v2 << 6) | v3);
        }
    }
    Ok(out)
}

pub(crate) const IMAGE_MIME_ALLOWLIST: &[(&str, &str)] = &[
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/jpg", "jpg"),
    ("image/webp", "webp"),
    ("image/gif", "gif"),
];

pub(crate) const ATTACHMENT_MIME_ALLOWLIST: &[(&str, &str)] = &[
    // Photos
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/jpg", "jpg"),
    ("image/webp", "webp"),
    ("image/gif", "gif"),
    ("image/svg+xml", "svg"),
    ("audio/mpeg", "mp3"),
    ("audio/mp3", "mp3"),
    ("audio/wav", "wav"),
    ("audio/x-wav", "wav"),
    ("audio/ogg", "ogg"),
    ("audio/ogg", "oga"),
    ("audio/ogg", "opus"),
    ("audio/mp4", "m4a"),
    ("audio/m4a", "m4a"),
    ("audio/x-m4a", "m4a"),
    // Videos
    ("video/x-m4v", "m4v"),
    ("video/mp4", "mp4"),
    ("video/webm", "webm"),
    ("video/quicktime", "mov"),
    // Files / Documents
    ("application/pdf", "pdf"),
    ("text/plain", "txt"),
    ("text/markdown", "md"),
    ("application/json", "json"),
    ("text/csv", "csv"),
    ("application/zip", "zip"),
];

pub(crate) fn is_safe_data_url_param(param: &str) -> bool {
    let Some((key, val)) = param.split_once('=') else {
        return false;
    };
    matches!(key, "charset" | "codecs")
        && !val.is_empty()
        && val
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b','))
}

pub(crate) fn parse_base64_data_url_header(
    header: &str,
    allowlist: &[(&'static str, &'static str)],
) -> Result<&'static str, ImageAttachmentError> {
    let lower = header.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("data:") else {
        return Err(ImageAttachmentError::UnsupportedMime(
            "unsupported or non-base64 attachment data URL",
        ));
    };
    let mut parts = rest.split(';');
    let Some(mime) = parts.next() else {
        return Err(ImageAttachmentError::UnsupportedMime(
            "unsupported or non-base64 attachment data URL",
        ));
    };
    let params: Vec<&str> = parts.collect();
    if params.last().map(|s| s.trim()) != Some("base64") {
        return Err(ImageAttachmentError::UnsupportedMime(
            "unsupported or non-base64 attachment data URL",
        ));
    }
    if !params[..params.len() - 1]
        .iter()
        .all(|p| is_safe_data_url_param(p.trim()))
    {
        return Err(ImageAttachmentError::UnsupportedMime(
            "unsupported or non-base64 attachment data URL",
        ));
    }
    allowlist
        .iter()
        .find_map(|(allowed_mime, ext)| (*allowed_mime == mime).then_some(*ext))
        .ok_or(ImageAttachmentError::UnsupportedMime(
            "unsupported or non-base64 attachment data URL",
        ))
}

pub(crate) const MIME_MISMATCH: &str = "attachment bytes do not match declared MIME type";

pub(crate) fn decode_data_url_with_allowlist(
    data_url: &str,
    allowlist: &[(&'static str, &'static str)],
    max_bytes: usize,
) -> Result<(&'static str, Vec<u8>), ImageAttachmentError> {
    let Some((header, payload)) = data_url.split_once(',') else {
        return Err(ImageAttachmentError::InvalidDataUrl(
            "missing data URL comma separator",
        ));
    };
    let ext = parse_base64_data_url_header(header, allowlist)?;
    let limit = media_magic::format(ext).map_or(max_bytes, |(_, cap)| cap.min(max_bytes));
    let decoded = decode_base64_bounded(payload, limit)?;
    if !bytes_match_ext(ext, &decoded) {
        return Err(ImageAttachmentError::UnsupportedMime(MIME_MISMATCH));
    }
    Ok((ext, decoded))
}

/// Content sniffing: confirm decoded bytes plausibly match the declared type (by extension).
pub(crate) fn bytes_match_ext(ext: &str, b: &[u8]) -> bool {
    if let Some((mime, limit)) = media_magic::format(ext) {
        return b.len() <= limit && media_magic::matches_mime(mime, b);
    }
    match ext {
        "zip" => file_header_mime_type(b) == Some(MIME_ZIP),
        "txt" | "md" | "csv" | "json" => {
            std::str::from_utf8(b).is_ok()
                && image_mime_from_bytes(b).is_none()
                && !matches!(
                    file_header_mime_type(b),
                    Some(MIME_PDF | MIME_SQLITE | MIME_ZIP)
                )
        }
        _ => false,
    }
}

/// Maximum aggregate bytes retained in the uploads directory.
pub(crate) const MAX_UPLOADS_DIR_BYTES: u64 = 128 * 1024 * 1024;
/// Only unreferenced uploads older than this are eligible for eviction.
pub(crate) const UPLOAD_TTL_SECS: u64 = 24 * 60 * 60;
/// Prefix of every daemon-issued upload id / file name.
pub(crate) const UPLOAD_ID_PREFIX: &str = "att-";

/// Writers count every byte even when thread history is unavailable.
pub(crate) fn scan_uploads(
    dir: &Path,
    mut visit: impl FnMut(&str, &std::fs::Metadata),
) -> io::Result<u64> {
    let mut total = 0u64;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(UPLOAD_ID_PREFIX) {
            continue;
        }
        // Windows supplies size and mtime with the directory listing.
        // No per-file stat or symlink following. Fail closed on incomplete scans.
        let meta = entry.metadata()?;
        if !meta.is_file() {
            continue;
        }
        if let Some(id) = name.to_str() {
            visit(id, &meta);
        }
        total = total.saturating_add(meta.len());
    }
    Ok(total)
}

// Serialize measurement through commit. Reuse headroom within a prompt only:
// resizing a file between requests need not change the directory mtime.
pub(crate) static UPLOAD_WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) struct UploadBatch<'a> {
    dir: &'a Path,
    used: u64,
    _guard: std::sync::MutexGuard<'static, ()>,
}

pub(crate) fn save_decoded_attachment(
    uploads_dir: &Path,
    ext: &str,
    bytes: &[u8],
    now: DateTime<Utc>,
) -> Result<PathBuf, ImageAttachmentError> {
    UploadBatch::begin(uploads_dir)?.save_decoded_attachment(ext, bytes, now)
}

impl<'a> UploadBatch<'a> {
    pub(crate) fn begin(uploads_dir: &'a Path) -> Result<Self, ImageAttachmentError> {
        if uploads_dir.as_os_str().is_empty() || has_parent_dir_component(uploads_dir) {
            return Err(ImageAttachmentError::UnsafePath(
                "uploads_dir must not be empty or contain parent traversal",
            ));
        }
        ensure_dir_no_reparse(uploads_dir).map_err(|e| {
            if e.kind() == io::ErrorKind::InvalidData {
                ImageAttachmentError::UnsafePath("uploads_dir contains symlink or reparse point")
            } else {
                ImageAttachmentError::Io(e.to_string())
            }
        })?;
        let guard = UPLOAD_WRITER.lock().unwrap_or_else(|e| e.into_inner());
        let used = scan_uploads(uploads_dir, |_, _| {})
            .map_err(|e| ImageAttachmentError::Io(e.to_string()))?;
        Ok(Self {
            dir: uploads_dir,
            used,
            _guard: guard,
        })
    }

    pub(crate) fn save_decoded_attachment(
        &mut self,
        ext: &str,
        bytes: &[u8],
        now: DateTime<Utc>,
    ) -> Result<PathBuf, ImageAttachmentError> {
        let uploads_dir = self.dir;
        let next = self.used.saturating_add(bytes.len() as u64);
        if next > MAX_UPLOADS_DIR_BYTES {
            return Err(ImageAttachmentError::TooLarge);
        }
        let rand_hex = nonce().map_err(|e| ImageAttachmentError::Io(e.to_string()))?;
        let ts = now.format("%Y%m%dT%H%M%SZ");
        let filename = format!("{UPLOAD_ID_PREFIX}{ts}_{}.{ext}", &rand_hex[..16]);
        let dest = uploads_dir.join(filename);
        verify_parent_no_reparse(&dest)
            .map_err(|_| ImageAttachmentError::UnsafePath("uploads_dir parent check failed"))?;
        atomic(&dest, bytes, None).map_err(|e| ImageAttachmentError::Io(e.to_string()))?;
        self.used = next;
        Ok(dest)
    }
}

/// Validate an allowlisted base64 image `data_url` (`png`, `jpeg`/`jpg`, `webp`, `gif`)
/// and decode its bytes up to [`MAX_PROMPT_IMAGE_BYTES`] (6 MiB) using pure-std Rust.
pub fn decode_image_data_url(
    data_url: &str,
) -> Result<(&'static str, Vec<u8>), ImageAttachmentError> {
    decode_data_url_with_allowlist(data_url, IMAGE_MIME_ALLOWLIST, MAX_PROMPT_IMAGE_BYTES)
}

/// Validate an allowlisted base64 photo, video, or document `data_url`
/// and decode its bytes up to [`MAX_PROMPT_ATTACHMENT_BYTES`] (12 MiB) using pure-std Rust.
pub fn decode_attachment_data_url(
    data_url: &str,
) -> Result<(&'static str, Vec<u8>), ImageAttachmentError> {
    decode_data_url_with_allowlist(
        data_url,
        ATTACHMENT_MIME_ALLOWLIST,
        MAX_PROMPT_ATTACHMENT_BYTES,
    )
}

/// Validate, decode, and atomically persist a base64 image `data_url` under
/// `<uploads_dir>/<ts>_<nonce>.<ext>`, rejecting path traversal and symlink/reparse points.
pub fn save_image_attachment(
    uploads_dir: &Path,
    data_url: &str,
    now: DateTime<Utc>,
) -> Result<PathBuf, ImageAttachmentError> {
    let (ext, bytes) = decode_image_data_url(data_url)?;
    save_decoded_attachment(uploads_dir, ext, &bytes, now)
}

/// Validate, decode, and atomically persist a base64 photo, video, or document `data_url` under
/// `<uploads_dir>/<ts>_<nonce>.<ext>`, rejecting path traversal and symlink/reparse points.
pub fn save_attachment(
    uploads_dir: &Path,
    data_url: &str,
    now: DateTime<Utc>,
) -> Result<PathBuf, ImageAttachmentError> {
    let (ext, bytes) = decode_attachment_data_url(data_url)?;
    save_decoded_attachment(uploads_dir, ext, &bytes, now)
}

pub(crate) fn cleanup_saved_uploads(paths: &[PathBuf]) {
    for path in paths {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachments_batch_charges_each_write_and_rechecks_external_growth() {
        let dir = crate::storage::tests::temp_root("attachments-quota");
        let existing = std::fs::File::create(dir.join("att-existing.txt")).unwrap();
        existing.set_len(MAX_UPLOADS_DIR_BYTES - 2).unwrap();
        let now = Utc::now();
        {
            let mut batch = UploadBatch::begin(&dir).unwrap();
            batch.save_decoded_attachment("txt", b"a", now).unwrap();
            batch.save_decoded_attachment("txt", b"b", now).unwrap();
            assert_eq!(
                batch.save_decoded_attachment("txt", b"c", now),
                Err(ImageAttachmentError::TooLarge)
            );
        }
        existing.set_len(0).unwrap();
        save_decoded_attachment(&dir, "txt", b"x", now).unwrap();
        existing.set_len(MAX_UPLOADS_DIR_BYTES).unwrap();
        assert_eq!(
            save_decoded_attachment(&dir, "txt", b"y", now),
            Err(ImageAttachmentError::TooLarge)
        );
        drop(existing);
        let _ = std::fs::remove_dir_all(dir);
    }
}
