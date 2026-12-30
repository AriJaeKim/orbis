//! Typed media commands. The bearer token stays on this side of the IPC boundary.
use crate::daemon_client::media::{self, stream};
use crate::daemon_client::{DaemonClientError, DaemonErrorCode};
use fw_contract::media::{HtmlPreviewPrepareResponse, MediaProbeResponse};
use std::io::Write;
use std::path::Path;
use std::process::Command;
use tauri::Manager;

const MAX_STEM_CHARS: usize = 100;
const MAX_COLLISIONS: u32 = 100;

fn failed(code: DaemonErrorCode) -> DaemonClientError {
    DaemonClientError::new(code)
}

#[tauri::command]
pub async fn daemon_probe_media(value: String) -> Result<MediaProbeResponse, DaemonClientError> {
    crate::blocking_daemon(move |api| media::probe_media(api, &value)).await
}

#[tauri::command]
pub async fn daemon_prepare_html_preview(
    html: Option<String>,
    path: Option<String>,
    title: Option<String>,
) -> Result<HtmlPreviewPrepareResponse, DaemonClientError> {
    crate::blocking_daemon(move |api| {
        media::prepare_html_preview(api, html.as_deref(), path.as_deref(), title.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn daemon_read_workspace_file(
    value: String,
) -> Result<serde_json::Value, DaemonClientError> {
    crate::blocking_daemon(move |api| media::workspace_file(api, &value)).await
}

fn extension_for(mime: &str) -> Option<&'static str> {
    Some(match crate::media_protocol::essence(mime).as_str() {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "audio/mpeg" => "mp3",
        "audio/wav" => "wav",
        "audio/ogg" => "ogg",
        "audio/mp4" => "m4a",
        "application/pdf" => "pdf",
        _ => return None,
    })
}

/// The saved name comes from the source reference and the sniffed type, never from page text:
/// the extension is always the daemon's verified media type.
fn file_name(value: &str, mime: &str) -> Option<String> {
    let extension = extension_for(mime)?;
    let base = value.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = base.rsplit_once('.').map_or(base, |(stem, _)| stem);
    let mut stem: String = stem
        .chars()
        .filter(|c| !c.is_control() && !"<>:\"/\\|?*".contains(*c))
        .take(MAX_STEM_CHARS)
        .collect();
    stem = stem.trim_matches([' ', '.']).to_owned();
    if stem.is_empty() {
        stem = "download".into();
    }
    let device = stem
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (device.len() == 4
            && (device.starts_with("COM") || device.starts_with("LPT"))
            && device.ends_with(|c: char| c.is_ascii_digit()))
    {
        stem.insert(0, '_');
    }
    Some(format!("{stem}.{extension}"))
}

/// Write without ever replacing a file the user already has.
fn save_new(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<String> {
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    for attempt in 0..MAX_COLLISIONS {
        let candidate = match attempt {
            0 => name.to_owned(),
            n => format!("{stem} ({n}).{extension}"),
        };
        let path = dir.join(&candidate);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                if let Err(error) = file.write_all(bytes) {
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                    return Err(error);
                }
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

/// Hand a saved PDF to the system's default viewer. No shell parses the path.
fn open_with_system(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("explorer.exe");
        // Windows file names cannot contain a quote, so this stays one argument.
        command.raw_arg(format!("\"{}\"", path.display()));
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let mut command = Command::new(opener);
        command.arg(path);
        command
    };
    command.spawn().map(drop)
}

/// Only a PDF, by both the verified type and its own header, may be opened.
fn openable_pdf(name: &str, bytes: &[u8]) -> bool {
    name.ends_with(".pdf") && bytes.starts_with(b"%PDF-")
}

/// Save one daemon-verified media file to the Downloads folder and return its name.
#[tauri::command]
pub async fn daemon_download_media(
    app: tauri::AppHandle,
    kind: String,
    value: String,
    open: Option<bool>,
) -> Result<String, DaemonClientError> {
    let dir = app
        .path()
        .download_dir()
        .map_err(|_| failed(DaemonErrorCode::Unconfigured))?;
    crate::blocking_daemon(move |api| {
        let mut target = media::media_target(&kind, &value)?;
        if kind == "local" {
            target.push_str("&download=1");
        }
        let reply = stream::fetch(api, "GET", &target, None, None)?;
        if reply.status != 200 {
            return Err(DaemonClientError::from_http_error(reply.status, &[]));
        }
        let name = reply
            .header("content-type")
            .and_then(|mime| file_name(&value, mime))
            .ok_or_else(|| failed(DaemonErrorCode::MalformedResponse))?;
        let open = open == Some(true);
        if open && !openable_pdf(&name, &reply.body) {
            return Err(failed(DaemonErrorCode::InvalidInput));
        }
        let saved = save_new(&dir, &name, &reply.body)
            .map_err(|_| failed(DaemonErrorCode::Unconfigured))?;
        if open {
            open_with_system(&dir.join(&saved))
                .map_err(|_| failed(DaemonErrorCode::Unconfigured))?;
        }
        Ok(saved)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_ipc_names_follow_the_verified_type_and_never_escape_or_overwrite() {
        let name = |value, mime| file_name(value, mime).unwrap();
        assert_eq!(name("C:\\work\\chart.exe", "image/png"), "chart.png");
        assert_eq!(
            name("workspace://demo/a<b>:c?.mp3", "audio/mpeg"),
            "abc.mp3"
        );
        assert_eq!(name("../..", "video/mp4"), "download.mp4");
        assert_eq!(name("img-abc", "image/webp"), "img-abc.webp");
        assert_eq!(name("con.pdf", "application/pdf"), "_con.pdf");
        assert_eq!(name("LPT1.x.svg", "image/svg+xml"), "_LPT1.x.svg");
        assert!(file_name("a.html", "text/html").is_none());
        assert_eq!(name("a", "Application/PDF; charset=binary"), "a.pdf");
        assert!(openable_pdf("a.pdf", b"%PDF-1.7"));
        assert!(!openable_pdf("a.pdf", b"MZ"));
        assert!(!openable_pdf("a.png", b"%PDF-1.7"));

        let dir = std::env::temp_dir().join(format!("orbis-media-ipc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(save_new(&dir, "a.png", b"one").unwrap(), "a.png");
        assert_eq!(save_new(&dir, "a.png", b"two").unwrap(), "a (1).png");
        assert_eq!(std::fs::read(dir.join("a.png")).unwrap(), b"one");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
