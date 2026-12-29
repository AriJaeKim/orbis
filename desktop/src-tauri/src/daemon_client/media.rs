//! Private desktop media IPC. The daemon alone resolves paths and persists uploads.
use super::{
    exchange_with_stage_deadline, parse_object_exchange, parse_reply, DaemonClientError,
    DaemonErrorCode, LocalApi, HTTP_OK,
};
use serde::Serialize;
use serde_json::Value;
use std::time::Duration;

// Mirror fw-contract routes. The standalone shell does not link fw-contract.
const ROUTE_ATTACHMENTS: &str = "/v1/attachments";
const ROUTE_MEDIA_LOCAL: &str = "/v1/media/local";
const T3_ATTACHMENT: &str = "/v1/integrations/t3/attachments/{id}";
const MEDIA_DEADLINE: Duration = Duration::from_secs(20);
const MAX_UPLOAD_BYTES: usize = 12 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 15 * 1024 * 1024;
const MAX_RECEIPT_BYTES: usize = 16 * 1024;
const MAX_IMAGE_HEAD_BYTES: usize = 8 * 1024;
// Leave room for the request line, bearer and remaining headers in the daemon's 8 KiB head.
const MAX_TARGET_BYTES: usize = 7 * 1024;
const MAX_PATH_UNITS: usize = 4096;
const MAX_T3_ID_BYTES: usize = 256;
const MAX_DATA_HEADER_BYTES: usize = 256;
const MAX_NAME_BYTES: usize = 1024;
const MAX_BASE64_BYTES: usize = MAX_UPLOAD_BYTES.div_ceil(3) * 4;

/// The status and body of any complete reply, for callers that must read a refusal themselves.
pub(crate) fn exchange_reply(
    api: &LocalApi,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    deadline: Duration,
) -> Result<(u16, Vec<u8>), DaemonClientError> {
    let reply =
        exchange_with_stage_deadline(api, method, path, body, deadline, super::MAX_RESPONSE_BYTES)
            .map_err(|e| e.reason)?;
    let (status, _, bytes) = parse_reply(&reply)?;
    Ok((status, bytes.to_vec()))
}

fn invalid() -> DaemonClientError {
    DaemonClientError::new(DaemonErrorCode::InvalidInput)
}

fn malformed() -> DaemonClientError {
    DaemonClientError::new(DaemonErrorCode::MalformedResponse)
}

#[derive(Serialize)]
struct Upload<'a> {
    data_url: &'a str,
    name: Option<&'a str>,
}

fn upload_body(data_url: &str, name: Option<&str>) -> Result<(Vec<u8>, usize), DaemonClientError> {
    if data_url.len() > MAX_DATA_HEADER_BYTES + 1 + MAX_BASE64_BYTES
        || name.is_some_and(|s| s.len() > MAX_NAME_BYTES)
    {
        return Err(invalid());
    }
    let (header, payload) = data_url.split_once(',').ok_or_else(invalid)?;
    if header.len() > MAX_DATA_HEADER_BYTES
        || !header.is_ascii()
        || header.chars().any(char::is_control)
        || payload.is_empty()
        || payload.len() > MAX_BASE64_BYTES
        || payload.len() % 4 != 0
    {
        return Err(invalid());
    }
    let header = header.to_ascii_lowercase();
    let mime = header
        .strip_prefix("data:")
        .and_then(|s| s.split_once(';'))
        .map(|(mime, _)| mime);
    if !header.ends_with(";base64") || !mime.is_some_and(|m| m == "image/jpg" || attachment_mime(m))
    {
        return Err(invalid());
    }
    // Bound the encoded and decoded lengths without making another copy of the file.
    // The daemon validates the MIME allowlist, base64 padding bits and file signatures.
    let raw = payload.trim_end_matches('=');
    let padding = payload.len() - raw.len();
    if padding > 2
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
    {
        return Err(invalid());
    }
    let size = payload.len() / 4 * 3 - padding;
    if size > MAX_UPLOAD_BYTES {
        return Err(invalid());
    }
    let body = serde_json::to_vec(&Upload { data_url, name }).map_err(|_| invalid())?;
    Ok((body, size))
}

pub(crate) fn upload_attachment(
    api: &LocalApi,
    data_url: &str,
    name: Option<&str>,
) -> Result<Value, DaemonClientError> {
    let (body, size) = upload_body(data_url, name)?;
    let exchange = exchange_with_stage_deadline(
        api,
        "POST",
        ROUTE_ATTACHMENTS,
        Some(&body),
        MEDIA_DEADLINE,
        MAX_RECEIPT_BYTES,
    );
    let receipt = parse_object_exchange(exchange, "POST", true)?;
    checked_receipt(receipt, size)
}

fn valid_upload_id(id: &str) -> bool {
    id.starts_with("att-")
        && (5..=96).contains(&id.len())
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn attachment_mime(mime: &str) -> bool {
    matches!(
        mime,
        "image/png"
            | "image/jpeg"
            | "image/gif"
            | "image/webp"
            | "video/mp4"
            | "video/webm"
            | "video/quicktime"
            | "application/pdf"
            | "text/plain"
            | "text/markdown"
            | "application/json"
            | "text/csv"
            | "application/zip"
    )
}

fn checked_receipt(
    mut receipt: serde_json::Map<String, Value>,
    size: usize,
) -> Result<Value, DaemonClientError> {
    let field = |key: &str| {
        receipt
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(malformed)
    };
    let id = field("upload_id")?;
    let name = field("name")?;
    let mime = field("mime")?;
    if receipt.get("ok").and_then(Value::as_bool) != Some(true)
        || receipt.get("bytes").and_then(Value::as_u64) != Some(size as u64)
        || !valid_upload_id(id)
        || name.chars().count() > 120
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'))
        || !attachment_mime(mime)
    {
        return Err(malformed());
    }
    receipt.retain(|key, _| {
        matches!(
            key.as_str(),
            "ok" | "schema_version" | "upload_id" | "name" | "mime" | "bytes"
        )
    });
    Ok(Value::Object(receipt))
}

// Mirror daemonMedia.ts for callers invoking IPC directly. Never open the path here.
fn valid_local_path(value: &str) -> bool {
    if value.len() > MAX_TARGET_BYTES
        || value.encode_utf16().count() > MAX_PATH_UNITS
        || value
            .chars()
            .any(|c| c.is_control() || matches!(c, '?' | '#'))
        || value
            .as_bytes()
            .windows(3)
            .any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit())
    {
        return false;
    }
    let path = value.replace('\\', "/");
    let lower = path.to_ascii_lowercase();
    if !matches!(
        lower.rsplit_once('.'),
        Some((_, "png" | "jpg" | "jpeg" | "gif" | "webp"))
    ) || path.split('/').any(|part| part == "..")
    {
        return false;
    }
    if let Some(id) = path.strip_prefix("/v1/uploads/") {
        return valid_upload_id(id);
    }
    if lower.starts_with("/v1/") || lower.starts_with("/api/") {
        return false;
    }
    let rest = if let Some(workspace) = path.strip_prefix("workspace://") {
        let Some((root, rel)) = workspace.split_once('/') else {
            return false;
        };
        if root.is_empty() || root.contains(':') {
            return false;
        }
        rel
    } else if matches!(path.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', b'/', ..]) {
        &path[3..]
    } else {
        path.strip_prefix('/').unwrap_or(&path)
    };
    !rest.starts_with('/') && !rest.contains(':')
}

fn image_target(kind: &str, value: &str) -> Result<String, DaemonClientError> {
    match kind {
        "t3" if value.len() <= MAX_T3_ID_BYTES
            && value
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) =>
        {
            Ok(T3_ATTACHMENT.replace("{id}", value))
        }
        "local" if valid_local_path(value) => {
            let mut url = tauri::Url::parse("http://127.0.0.1/").map_err(|_| invalid())?;
            url.query_pairs_mut().append_pair("path", value);
            let query = url.query().ok_or_else(invalid)?.replace('+', "%20");
            let target = format!("{ROUTE_MEDIA_LOCAL}?{query}");
            if target.len() > MAX_TARGET_BYTES {
                return Err(invalid());
            }
            Ok(target)
        }
        _ => Err(invalid()),
    }
}

pub(crate) fn read_image(
    api: &LocalApi,
    kind: &str,
    value: &str,
) -> Result<String, DaemonClientError> {
    let target = image_target(kind, value)?;
    let reply = exchange_with_stage_deadline(
        api,
        "GET",
        &target,
        None,
        MEDIA_DEADLINE,
        MAX_IMAGE_BYTES + MAX_IMAGE_HEAD_BYTES,
    )
    .map_err(|err| DaemonClientError::from(err.reason))?;
    image_reply(&reply)
}

fn image_reply(reply: &[u8]) -> Result<String, DaemonClientError> {
    let (status, head, bytes) = parse_reply(reply)?;
    if head.len() + super::HEAD_END.len() > MAX_IMAGE_HEAD_BYTES || bytes.len() > MAX_IMAGE_BYTES {
        return Err(DaemonClientError::new(DaemonErrorCode::ResponseTooLarge));
    }
    if status != HTTP_OK {
        return Err(DaemonClientError::from_http_error(status, &[]));
    }
    let mut content_type = None;
    let mut has_length = false;
    for line in head.split("\r\n").skip(1) {
        let (key, value) = line.split_once(':').ok_or_else(malformed)?;
        match key.trim().to_ascii_lowercase().as_str() {
            "content-type" if content_type.is_none() => content_type = Some(value.trim()),
            "content-length" if !has_length => has_length = true,
            "content-type" | "content-length" | "content-encoding" => return Err(malformed()),
            _ => {}
        }
    }
    // Both daemon routes send an exact Content-Length, checked by parse_reply.
    let mime = match bytes {
        [0x89, b'P', b'N', b'G', 13, 10, 26, 10, ..] => "image/png",
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => "image/gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        _ => return Err(malformed()),
    };
    if !has_length || !content_type.is_some_and(|t| t.eq_ignore_ascii_case(mime)) {
        return Err(malformed());
    }
    Ok(raster_data_url(mime, bytes))
}

// Same standard padded alphabet as the daemon export encoder, which is private to fw-daemon.
fn raster_data_url(mime: &str, bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut url = format!("data:{mime};base64,");
    url.reserve(bytes.len().div_ceil(3) * 4);
    for block in bytes.chunks(3) {
        let a = block[0];
        let b = block.get(1).copied().unwrap_or_default();
        let c = block.get(2).copied().unwrap_or_default();
        url.push(TABLE[(a >> 2) as usize] as char);
        url.push(TABLE[((a & 3) << 4 | b >> 4) as usize] as char);
        url.push(if block.len() > 1 {
            TABLE[((b & 15) << 2 | c >> 6) as usize] as char
        } else {
            '='
        });
        url.push(if block.len() > 2 {
            TABLE[(c & 63) as usize] as char
        } else {
            '='
        });
    }
    url
}

#[cfg(test)]
mod tests;
