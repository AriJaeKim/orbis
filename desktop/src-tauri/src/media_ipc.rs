//! Typed media commands. The bearer token stays on this side of the IPC boundary.
use crate::daemon_client::media::{self, stream};
use crate::daemon_client::{DaemonClientError, DaemonErrorCode};
use fw_contract::media::{HtmlPreviewPrepareResponse, MediaProbeResponse};
use std::ffi::OsStr;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use tauri::Manager;

const MAX_STEM_CHARS: usize = 100;
const MAX_COLLISIONS: u32 = 100;
const MAX_EXTERNAL_URL_BYTES: usize = 8 * 1024;
/// Enough of a PDF to check its header before the whole file is read.
const PDF_PROBE_RANGE: &str = "bytes=0-1023";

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

/// The shell binary in the Windows folder, so the search path cannot supply another one.
/// Without it nothing opens.
#[cfg(any(windows, test))]
fn explorer_path(system_root: Option<std::ffi::OsString>) -> std::io::Result<std::path::PathBuf> {
    system_root
        .map(std::path::PathBuf::from)
        .filter(|root| root.is_absolute())
        .map(|root| root.join("explorer.exe"))
        .filter(|path| path.is_file())
        .ok_or_else(|| std::io::ErrorKind::NotFound.into())
}

/// Hand a saved PDF or a checked web address to the system's default handler. No command shell
/// parses it.
fn open_with_system(target: &OsStr) -> std::io::Result<()> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new(explorer_path(std::env::var_os("SystemRoot"))?);
        // Neither a Windows file name nor `external_url` can hold a quote: this is one argument.
        let mut quoted = std::ffi::OsString::from("\"");
        quoted.push(target);
        quoted.push("\"");
        command.raw_arg(quoted);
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
        command.arg(target);
        command
    };
    command.spawn().map(drop)
}

/// A normalized `http` or `https` address without credentials, or nothing.
fn external_url(raw: &str) -> Option<String> {
    if raw.len() > MAX_EXTERNAL_URL_BYTES
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let url = tauri::Url::parse(raw).ok()?;
    let web = matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none();
    // Keep the address one quoted argument on Windows.
    let url = url.as_str().replace('"', "%22").replace('\\', "%5C");
    web.then_some(url)
}

/// Open a web link in the default browser. The WebView itself never navigates.
#[tauri::command]
pub async fn open_external_url(url: String) -> Result<(), DaemonClientError> {
    let url = external_url(&url).ok_or_else(|| failed(DaemonErrorCode::InvalidInput))?;
    tauri::async_runtime::spawn_blocking(move || open_with_system(OsStr::new(&url)))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| failed(DaemonErrorCode::Unconfigured))
}

/// Check a PDF by a bounded Range read, the same `206` reply `orbis-media://` streams.
fn probe_pdf(
    fetch: impl FnOnce(&str) -> Result<stream::MediaReply, DaemonClientError>,
) -> Result<(), DaemonClientError> {
    let reply = fetch(PDF_PROBE_RANGE)?;
    if reply.status != 206 {
        return Err(DaemonClientError::from_http_error(reply.status, &[]));
    }
    let pdf = reply
        .header("content-type")
        .is_some_and(|mime| crate::media_protocol::essence(mime) == "application/pdf");
    (pdf && reply.header("content-range").is_some() && reply.body.starts_with(b"%PDF-"))
        .then_some(())
        .ok_or_else(|| failed(DaemonErrorCode::InvalidInput))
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
        let open = open == Some(true);
        if open {
            probe_pdf(|range| stream::fetch(api, "GET", &target, Some(range), None))?;
        }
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
        if open && !openable_pdf(&name, &reply.body) {
            return Err(failed(DaemonErrorCode::InvalidInput));
        }
        let saved = save_new(&dir, &name, &reply.body)
            .map_err(|_| failed(DaemonErrorCode::Unconfigured))?;
        if open {
            open_with_system(dir.join(&saved).as_os_str())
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
    fn media_ipc_opens_only_plain_web_addresses() {
        for (raw, url) in [
            ("https://example.com", "https://example.com/"),
            (
                "HTTP://Example.com:8080/a?b=1&c=2#d",
                "http://example.com:8080/a?b=1&c=2#d",
            ),
            (
                "https://example.com/a\"&calc?q=\"\\",
                "https://example.com/a%22&calc?q=%22%5C",
            ),
        ] {
            assert_eq!(external_url(raw).as_deref(), Some(url));
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_EXTERNAL_URL_BYTES));
        for bad in [
            "javascript:alert(1)",
            "data:text/html,x",
            "vbscript:x",
            "file:///C:/Windows/win.ini",
            "blob:https://example.com/1",
            "orbis-media://localhost/local?path=a",
            "https://user:pass@example.com/",
            "https://user@example.com/",
            "https://",
            "https://a.example/ b",
            "java\nscript:alert(1)",
            "https://a.example/\u{0}",
            "C:\\Windows\\win.ini",
            "/select,C:\\",
            "",
            &long,
        ] {
            assert_eq!(external_url(bad), None, "{bad}");
        }
    }

    #[test]
    fn media_ipc_pins_the_windows_shell_binary() {
        let root = std::env::temp_dir().join(format!("orbis-explorer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir(&root).unwrap();
        let shell = root.join("explorer.exe");
        assert!(explorer_path(Some(root.clone().into())).is_err());
        std::fs::write(&shell, b"").unwrap();
        assert_eq!(explorer_path(Some(root.clone().into())).unwrap(), shell);
        std::fs::remove_dir_all(&root).unwrap();
        for unset in [None, Some("".into()), Some("relative".into())] {
            assert!(explorer_path(unset).is_err());
        }
    }

    #[test]
    fn media_ipc_probes_a_pdf_with_a_bounded_range() {
        let probe = |status: u16, head: &str, body: &str| {
            let length = body.len();
            let wire =
                format!("HTTP/1.1 {status} X\r\n{head}Content-Length: {length}\r\n\r\n{body}");
            probe_pdf(|range| {
                assert_eq!(range, "bytes=0-1023");
                stream::parse_media_reply("GET", wire.into_bytes())
            })
        };
        let pdf = "Content-Type: application/pdf\r\nContent-Range: bytes 0-7/9000\r\n";
        assert!(probe(206, pdf, "%PDF-1.7").is_ok());
        assert!(probe(206, pdf, "MZ").is_err());
        assert!(probe(206, "Content-Type: application/pdf\r\n", "%PDF-1.7").is_err());
        let image = "Content-Type: image/png\r\nContent-Range: bytes 0-7/9000\r\n";
        assert!(probe(206, image, "%PDF-1.7").is_err());
        assert!(probe(404, "", "{}").is_err());
    }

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
