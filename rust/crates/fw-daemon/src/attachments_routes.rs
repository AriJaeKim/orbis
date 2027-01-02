//! Attachment upload and speech-transcription routes for the web/phone UI.
//!
//! - `POST /v1/attachments`: accepts raw bytes with an allowlisted MIME type or
//!   application/octet-stream with ?filename=..., or a JSON base64 `data_url`
//!   (MIME allowlist + 12 MiB bound), saves it atomically into the configured bounded
//!   `uploads_dir`, and returns an `upload_id` that `POST /v1/prompt` accepts as
//!   `{"attachments":[{"upload_id":"..."}]}` (the saved path is appended to the prompt),
//!   mirroring T3 Code's upload-then-reference attachment flow.
//! - `POST /v1/transcribe`: validates a base64 audio `data_url`
//!   and pipes it to an operator-configured local speech command (`FW_TRANSCRIBE_CMD`,
//!   called as `<cmd> <audio-file>`, transcript on stdout). With no backend configured it
//!   fails closed with `503 transcribe_backend_unconfigured` and never fakes a transcript.
#![forbid(unsafe_code)]

use crate::uploads::{
    ImageAttachmentError, UploadConfig, decode_attachment_data_url, decode_data_url_with_allowlist,
    save_decoded_attachment,
};
use chrono::{DateTime, Utc};
use fw_core::child_wait::{TimeoutPolicy, wait_child_until};
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Response, SCHEMA_VERSION, error, json_response};
use fw_meters::ChildGuard;
use serde::Deserialize;
use serde_json::json;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Canonical versioned attachment upload route.
pub const V1_ATTACHMENTS_PATH: &str = "/v1/attachments";
/// Canonical versioned speech transcription route.
pub const V1_TRANSCRIBE_PATH: &str = "/v1/transcribe";
/// Environment variable naming the local speech-to-text command.
pub const TRANSCRIBE_CMD_ENV: &str = "FW_TRANSCRIBE_CMD";
/// Maximum accepted audio size (12 MiB).
pub const MAX_AUDIO_BYTES: usize = 12 * 1024 * 1024;
/// Maximum time the transcription command may run.
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(90);
const TRANSCRIBE_POLL: Duration = Duration::from_millis(50);
const TRANSCRIBE_PIPE_DRAIN_GRACE: Duration = Duration::from_secs(2);
const TRANSCRIBE_KILL_DRAIN_GRACE: Duration = Duration::from_millis(250);
const TRANSCRIBE_STDOUT_LIMIT_BYTES: u64 = 64 * 1024;
#[cfg(windows)]
const WINDOWS_CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Maximum transcript length returned to the client.
const MAX_TRANSCRIPT_CHARS: usize = 8_000;

const AUDIO_MIME_ALLOWLIST: &[(&str, &str)] = &[
    ("audio/webm", "webm"),
    ("audio/ogg", "ogg"),
    ("audio/mp4", "m4a"),
    ("audio/x-m4a", "m4a"),
    ("audio/mpeg", "mp3"),
    ("audio/wav", "wav"),
    ("audio/x-wav", "wav"),
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadRequest {
    data_url: String,
    #[serde(default)]
    name: Option<String>,
}

/// Resolve a client-supplied `upload_id` (a bare file name previously returned by
/// `/v1/attachments`) to an existing file inside `uploads_dir`.
pub(crate) fn resolve_upload_id(uploads_dir: &Path, id: &str) -> Result<PathBuf, Response> {
    let ok_shape = id.starts_with(crate::uploads::UPLOAD_ID_PREFIX)
        && id.len() <= 96
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && !id.starts_with('.')
        && !id.contains("..");
    if !ok_shape {
        return Err(error(400, "invalid_attachment"));
    }
    if uploads_dir.as_os_str().is_empty() || crate::uploads::has_parent_dir_component(uploads_dir) {
        return Err(error(403, "uploads_forbidden"));
    }
    let path = uploads_dir.join(id);
    // Re-verify the directory chain and the file have no symlinks/reparse points.
    match crate::storage::verify_file_no_reparse(&path) {
        Ok(()) => Ok(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(error(404, "attachment_not_found"))
        }
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            Err(error(403, "uploads_forbidden"))
        }
        Err(_) => Err(error(503, "upload_unavailable")),
    }
}

fn parse_body(query: Option<&str>, body: &[u8], cap: usize) -> Result<UploadRequest, Response> {
    if query.is_some_and(|q| !q.is_empty()) {
        return Err(error(400, "unknown_query_parameter"));
    }
    if body.is_empty() {
        return Err(error(400, "empty_body"));
    }
    if body.len() > cap {
        return Err(error(413, "payload_too_large"));
    }
    let value = parse_strict(
        body,
        Limits {
            max_bytes: cap,
            ..Limits::default()
        },
    )
    .map_err(|_| error(400, "invalid_json"))?;
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

fn map_attachment_err(err: ImageAttachmentError) -> Response {
    match err {
        ImageAttachmentError::UnsupportedMime(crate::uploads::MIME_MISMATCH) =>
            error(415, "unsupported_media_type"),
        ImageAttachmentError::TooLarge => error(413, "payload_too_large"),
        ImageAttachmentError::UnsafePath(_) => error(403, "uploads_forbidden"),
        ImageAttachmentError::Io(_) => error(500, "upload_write_failed"),
        _ => error(400, "invalid_attachment"),
    }
}

fn clean_display_name(raw: Option<&str>) -> String {
    raw.unwrap_or("")
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\'))
        .take(120)
        .collect()
}

/// Handle `POST /{v1,api}/attachments` (`transcribe == false`) or `/transcribe`.
pub fn respond(
    transcribe: bool,
    content_type: Option<&str>,
    query: Option<&str>,
    body: &[u8],
    config: Option<&dyn UploadConfig>,
    now: DateTime<Utc>,
) -> Response {
    let Some(dir) = config.and_then(UploadConfig::uploads_dir) else {
        return error(503, "uploads_unavailable");
    };
    let mime = content_type
        .unwrap_or("application/json")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    if !transcribe && (query.is_some() || !mime.eq_ignore_ascii_case("application/json")) {
        return respond_binary(dir, mime, query, body, now);
    }
    let cap = crate::uploads::MAX_PROMPT_WITH_IMAGES_BODY_BYTES;
    let req = match parse_body(query, body, cap) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    if transcribe {
        respond_transcribe(dir, &req.data_url, now)
    } else {
        respond_upload(dir, &req, now)
    }
}

fn respond_upload(dir: &Path, req: &UploadRequest, now: DateTime<Utc>) -> Response {
    let (ext, bytes) = match decode_attachment_data_url(&req.data_url) {
        Ok(v) => v,
        Err(e) => return map_attachment_err(e),
    };
    save_upload(dir, ext, &bytes, req.name.as_deref(), now)
}

fn respond_binary(
    dir: &Path,
    mime: &str,
    query: Option<&str>,
    bytes: &[u8],
    now: DateTime<Utc>,
) -> Response {
    use crate::uploads::{ATTACHMENT_MIME_ALLOWLIST, MAX_PROMPT_ATTACHMENT_BYTES, bytes_match_ext};
    if bytes.is_empty() {
        return error(400, "empty_body");
    }
    let name = match query {
        None => None,
        Some(q) => {
            let Some(raw) = q
                .strip_prefix("filename=")
                .filter(|s| !s.is_empty() && !s.contains('&'))
            else {
                return error(400, "invalid_query");
            };
            match fw_http_proto::decode_query_component(raw) {
                Ok(name) => Some(name),
                Err(code) => return error(400, code),
            }
        }
    };
    // Only an allowlisted extension can reach the generated storage path.
    let suffix = name
        .as_deref()
        .and_then(|n| n.rsplit_once('.'))
        .map(|(_, ext)| ext);
    let Some(&(_, ext)) = ATTACHMENT_MIME_ALLOWLIST.iter().find(|(kind, ext)| {
        if mime.eq_ignore_ascii_case("application/octet-stream") {
            suffix.is_some_and(|s| {
                s.eq_ignore_ascii_case(ext) || (*ext == "jpg" && s.eq_ignore_ascii_case("jpeg"))
            })
        } else {
            mime.eq_ignore_ascii_case(kind)
        }
    }) else {
        return error(400, "invalid_attachment");
    };
    if let Some((mime, limit)) = crate::uploads::media_magic::format(ext) {
        if bytes.len() > limit {
            return error(413, "payload_too_large");
        }
        if !crate::uploads::media_magic::matches_mime(mime, bytes) {
            return error(415, "unsupported_media_type");
        }
    } else if bytes.len() > MAX_PROMPT_ATTACHMENT_BYTES {
        return error(413, "payload_too_large");
    } else if !bytes_match_ext(ext, bytes) {
        return error(400, "invalid_attachment");
    }
    save_upload(dir, ext, bytes, name.as_deref(), now)
}

fn save_upload(
    dir: &Path,
    ext: &str,
    bytes: &[u8],
    name: Option<&str>,
    now: DateTime<Utc>,
) -> Response {
    let size = bytes.len();
    let saved = match save_decoded_attachment(dir, ext, bytes, now) {
        Ok(p) => p,
        Err(e) => return map_attachment_err(e),
    };
    let id = saved
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "upload_id": id,
            "name": clean_display_name(name),
            "mime": mime_for_ext(ext),
            "bytes": size,
        }),
    )
}

fn mime_for_ext(ext: &str) -> &'static str {
    if let Some((mime, _)) = crate::uploads::media_magic::format(ext) {
        return mime;
    }
    match ext {
        "txt" => "text/plain",
        "md" => "text/markdown",
        "json" => "application/json",
        "csv" => "text/csv",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

struct TempAudioGuard(PathBuf);

impl TempAudioGuard {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempAudioGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn with_temp_audio_guard<T>(path: PathBuf, f: impl FnOnce(&Path) -> T) -> T {
    let guard = TempAudioGuard(path);
    f(guard.path())
}

fn respond_transcribe(dir: &Path, data_url: &str, now: DateTime<Utc>) -> Response {
    // Fail closed before touching the disk when no backend is configured.
    let cmd = std::env::var(TRANSCRIBE_CMD_ENV)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    let Some(cmd) = cmd else {
        return json_response(
            503,
            &json!({
                "ok": false,
                "schema_version": SCHEMA_VERSION,
                "error": "transcribe_backend_unconfigured",
                "message": format!(
                    "No speech-to-text backend is configured. Set {TRANSCRIBE_CMD_ENV} to a local command \
                     that takes an audio file path and prints the transcript, or use browser dictation."
                ),
            }),
        );
    };
    let (ext, bytes) =
        match decode_data_url_with_allowlist(data_url, AUDIO_MIME_ALLOWLIST, MAX_AUDIO_BYTES) {
            Ok(v) => v,
            Err(e) => return map_attachment_err(e),
        };
    let saved = match save_decoded_attachment(dir, ext, &bytes, now) {
        Ok(p) => p,
        Err(e) => return map_attachment_err(e),
    };
    let result = with_temp_audio_guard(saved, |path| run_transcriber(&cmd, path));
    match result {
        Ok(text) => json_response(
            200,
            &json!({"ok": true, "schema_version": SCHEMA_VERSION, "text": text}),
        ),
        Err(code) => json_response(
            502,
            &json!({
                "ok": false,
                "schema_version": SCHEMA_VERSION,
                "error": code,
                "message": "The configured speech-to-text command failed or timed out.",
            }),
        ),
    }
}

fn run_transcriber(cmd: &str, audio: &Path) -> Result<String, &'static str> {
    let mut command = fw_core::child_env::command(cmd, fw_core::child_env::Child::Operator);
    command.arg(audio);
    run_transcriber_command(command, TRANSCRIBE_TIMEOUT)
}

fn run_transcriber_command(mut command: Command, timeout: Duration) -> Result<String, &'static str> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(WINDOWS_CREATE_NO_WINDOW);
    }
    let mut guard =
        ChildGuard::spawn_in_tree(&mut command).map_err(|_| "transcribe_spawn_failed")?;
    let mut stdout = guard
        .child_mut()
        .stdout
        .take()
        .ok_or("transcribe_spawn_failed")?;
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(1);
    // Detached reader: an escaped descendant holding stdout open cannot block the daemon.
    if std::thread::Builder::new()
        .name("fw-transcribe-stdout".into())
        .spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut stdout)
                .take(TRANSCRIBE_STDOUT_LIMIT_BYTES)
                .read_to_end(&mut buf);
            let _ = tx.send(buf);
        })
        .is_err()
    {
        guard.kill_and_wait();
        return Err("transcribe_spawn_failed");
    }
    let start = Instant::now();
    let deadline = start + timeout;
    let status = match wait_child_until(
        &mut guard,
        deadline,
        TRANSCRIBE_POLL,
        TimeoutPolicy::KillAndWait,
    ) {
        Ok(Some(status)) => status,
        _ => {
            guard.kill_and_wait();
            drop(guard);
            let _ = rx.recv_timeout(TRANSCRIBE_KILL_DRAIN_GRACE);
            return Err("transcribe_timeout");
        }
    };
    // Kill any surviving descendants still holding stdout open before draining the pipe.
    guard.kill_and_wait();
    drop(guard);
    if !status.success() {
        return Err("transcribe_failed");
    }
    let remaining = timeout.saturating_sub(start.elapsed());
    let drain_grace = remaining.min(TRANSCRIBE_PIPE_DRAIN_GRACE);
    let Ok(out) = rx.recv_timeout(drain_grace) else {
        return Err("transcribe_timeout");
    };
    let text: String = String::from_utf8_lossy(&out)
        .trim()
        .chars()
        .take(MAX_TRANSCRIPT_CHARS)
        .collect();
    Ok(text)
}

#[cfg(test)]
mod tests;
