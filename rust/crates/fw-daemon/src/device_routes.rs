//! Mobile device discovery, screenshot capture, and allowlisted input action routes.
//!
//! - `GET /v1/devices`: discovers connected Android (`adb devices -l`) and iOS
//!   (`xcrun simctl list devices booted -j` on macOS; graceful empty list elsewhere)
//!   devices using direct argv execution with bounded timeouts.
//! - `POST /v1/devices/{id}/screenshot`: captures a PNG screenshot
//!   (`adb -s <id> exec-out screencap -p` or `xcrun simctl io <id> screenshot`) into
//!   the daemon's bounded uploads/temp directory and returns its `path`, `url`, and `upload_id`.
//! - `POST /v1/devices/{id}/action`: executes strictly validated, allowlisted actions
//!   (`tap`, `text`, `keyevent`, `open_url`) with zero shell interpolation.
#![forbid(unsafe_code)]

use crate::{
    http::{Response, SCHEMA_VERSION, error, json_response},
    storage::ensure_dir_no_reparse,
    web_host_routes::{
        ImageAttachmentError, WebHostConfig, has_parent_dir_component, save_decoded_attachment,
    },
};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

/// Collection route for connected Android/iOS device discovery.
pub const DEVICES_PATH: &str = "/v1/devices";
/// Prefix for device-scoped item routes (`/v1/devices/{id}/...`).
pub const DEVICES_ITEM_PREFIX: &str = "/v1/devices/";
/// Suffix for capturing a PNG screenshot of a device.
pub const DEVICE_SCREENSHOT_SUFFIX: &str = "/screenshot";
/// Suffix for sending an allowlisted input/navigation action to a device.
pub const DEVICE_ACTION_SUFFIX: &str = "/action";
/// Upper bound on JSON request bodies sent to `/v1/devices/{id}/*`.
pub const MAX_DEVICE_BODY_BYTES: usize = 16 * 1024;
/// Maximum concurrent device subprocess handlers spawned by the HTTP server.
pub const MAX_CONCURRENT_DEVICE_OPS: usize = 4;

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);
const ACTION_TIMEOUT: Duration = Duration::from_secs(10);
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_TEXT_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_PNG_BYTES: usize = 16 * 1024 * 1024;
const MAX_DEVICE_ID_LEN: usize = 128;
const MAX_TEXT_LEN: usize = 512;
const MAX_KEYEVENT_LEN: usize = 64;
const MAX_URL_LEN: usize = 2048;
const MAX_COORD: i32 = 16_384;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Target mobile platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DevicePlatform {
    Android,
    Ios,
}

impl DevicePlatform {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Android => "android",
            Self::Ios => "ios",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "android" => Some(Self::Android),
            "ios" => Some(Self::Ios),
            _ => None,
        }
    }
}

/// Discovered Android or iOS device metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub platform: DevicePlatform,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport_id: Option<String>,
}

/// Result of discovering devices across Android and iOS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceDiscovery {
    pub devices: Vec<DeviceInfo>,
    pub adb_available: bool,
    pub simctl_available: bool,
}

/// Validated, allowlisted device action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidatedAction {
    Tap { x: i32, y: i32 },
    Text { text: String },
    Keyevent { keyevent: String },
    OpenUrl { url: String },
}

impl ValidatedAction {
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Tap { .. } => "tap",
            Self::Text { .. } => "text",
            Self::Keyevent { .. } => "keyevent",
            Self::OpenUrl { .. } => "open_url",
        }
    }
}

/// Error returned by a [`DeviceBackend`] operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceBackendError {
    ToolUnavailable(&'static str),
    UnsupportedPlatform(&'static str),
    UnsupportedAction(&'static str),
    Timeout,
    CommandFailed(&'static str),
    InvalidScreenshot,
}

/// Injectable device execution backend for offline testing and live system execution.
pub trait DeviceBackend: Send + Sync {
    fn discover(&self) -> DeviceDiscovery;
    fn screenshot(
        &self,
        device_id: &str,
        platform: DevicePlatform,
    ) -> Result<Vec<u8>, DeviceBackendError>;
    fn perform_action(
        &self,
        device_id: &str,
        platform: DevicePlatform,
        action: &ValidatedAction,
    ) -> Result<(), DeviceBackendError>;
}

/// Production backend invoking `adb` and (on macOS) `xcrun simctl` directly with bounded timeouts.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemDeviceBackend;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScreenshotBody {
    #[serde(default)]
    platform: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionBody {
    pub action: String,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub keyevent: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

/// Validate a device identifier (`adb` serial or iOS simulator UDID / `booted`).
///
/// Rejects empty values, leading `-` (CLI flag injection), path traversal, whitespace,
/// control characters, and shell metacharacters.
pub fn validate_device_id(id: &str) -> Result<(), &'static str> {
    if id.is_empty() || id.len() > MAX_DEVICE_ID_LEN {
        return Err("invalid_device_id");
    }
    if id.starts_with('-') || id.contains("..") {
        return Err("invalid_device_id");
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
    {
        return Err("invalid_device_id");
    }
    Ok(())
}

/// Infer platform when caller does not specify one explicitly.
pub fn infer_platform(device_id: &str, explicit: Option<&str>) -> Result<DevicePlatform, &'static str> {
    if let Some(raw) = explicit {
        return DevicePlatform::parse(raw).ok_or("invalid_platform");
    }
    if device_id.eq_ignore_ascii_case("booted") || is_uuid_like(device_id) {
        return Ok(DevicePlatform::Ios);
    }
    Ok(DevicePlatform::Android)
}

fn is_uuid_like(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

/// Validate an allowlisted device action payload before any command is constructed.
pub fn validate_action_body(body: &ActionBody) -> Result<ValidatedAction, &'static str> {
    match body.action.as_str() {
        "tap" => {
            if body.text.is_some() || body.keyevent.is_some() || body.url.is_some() {
                return Err("unexpected_action_argument");
            }
            let (Some(x), Some(y)) = (body.x, body.y) else {
                return Err("missing_tap_coordinates");
            };
            if !(0..=MAX_COORD).contains(&x) || !(0..=MAX_COORD).contains(&y) {
                return Err("invalid_tap_coordinates");
            }
            Ok(ValidatedAction::Tap { x, y })
        }
        "text" => {
            if body.x.is_some()
                || body.y.is_some()
                || body.keyevent.is_some()
                || body.url.is_some()
            {
                return Err("unexpected_action_argument");
            }
            let Some(ref raw) = body.text else {
                return Err("missing_text");
            };
            validate_device_text(raw)?;
            Ok(ValidatedAction::Text { text: raw.clone() })
        }
        "keyevent" => {
            if body.x.is_some()
                || body.y.is_some()
                || body.text.is_some()
                || body.url.is_some()
            {
                return Err("unexpected_action_argument");
            }
            let Some(ref raw) = body.keyevent else {
                return Err("missing_keyevent");
            };
            let normalized = validate_keyevent(raw)?;
            Ok(ValidatedAction::Keyevent {
                keyevent: normalized,
            })
        }
        "open_url" => {
            if body.x.is_some()
                || body.y.is_some()
                || body.text.is_some()
                || body.keyevent.is_some()
            {
                return Err("unexpected_action_argument");
            }
            let Some(ref raw) = body.url else {
                return Err("missing_url");
            };
            let normalized = validate_action_url(raw)?;
            Ok(ValidatedAction::OpenUrl { url: normalized })
        }
        _ => Err("invalid_device_action"),
    }
}

/// Strict allowlist for `input text` strings passed to `adb shell` (no shell metacharacters).
pub fn validate_device_text(raw: &str) -> Result<(), &'static str> {
    if raw.is_empty() || raw.len() > MAX_TEXT_LEN {
        return Err("invalid_text");
    }
    let valid = raw.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b' ' | b'.' | b',' | b'_' | b'-' | b':' | b'@' | b'/' | b'+' | b'=' | b'?'
            )
    });
    if !valid {
        return Err("invalid_text");
    }
    Ok(())
}

/// Escape validated text spaces for `adb shell input text` (`%s`) without introducing shell quotes.
pub fn encode_adb_input_text(validated_text: &str) -> String {
    validated_text.replace(' ', "%s")
}

/// Validate an Android keyevent code (`0..=999` or `KEYCODE_[A-Z0-9_]{1,48}`).
pub fn validate_keyevent(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_KEYEVENT_LEN {
        return Err("invalid_keyevent");
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let code = trimmed.parse::<u16>().map_err(|_| "invalid_keyevent")?;
        if code > 999 {
            return Err("invalid_keyevent");
        }
        return Ok(code.to_string());
    }
    let upper = trimmed.to_ascii_uppercase();
    if let Some(suffix) = upper.strip_prefix("KEYCODE_")
        && !suffix.is_empty()
        && suffix.len() <= 48
        && suffix
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        return Ok(upper);
    }
    Err("invalid_keyevent")
}

/// Strictly validate an `http://` or `https://` URL for `open_url` with zero shell metacharacters.
pub fn validate_action_url(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LEN {
        return Err("invalid_url");
    }
    let rest = if let Some(after) = trimmed.strip_prefix("http://") {
        after
    } else if let Some(after) = trimmed.strip_prefix("https://") {
        after
    } else {
        return Err("invalid_url");
    };
    // Reject whitespace, control chars, and any shell metacharacters because `adb shell am start`
    // evaluates its device-side argument string through Android's shell.
    if trimmed.bytes().any(|b| {
        !b.is_ascii_graphic()
            || matches!(
                b,
                b';' | b'|'
                    | b'&'
                    | b'$'
                    | b'`'
                    | b'\''
                    | b'"'
                    | b'<'
                    | b'>'
                    | b'('
                    | b')'
                    | b'\\'
                    | b'{'
                    | b'}'
                    | b'*'
                    | b'!'
                    | b'^'
            )
    }) {
        return Err("invalid_url");
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err("invalid_url");
    }
    let (host, port_opt) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((h, tail)) = after_bracket.split_once(']') else {
            return Err("invalid_url");
        };
        if h.is_empty() || !h.bytes().all(|b| b.is_ascii_hexdigit() || b == b':') {
            return Err("invalid_url");
        }
        let port = if tail.is_empty() {
            None
        } else {
            Some(tail.strip_prefix(':').ok_or("invalid_url")?)
        };
        (h, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        (h, Some(p))
    } else {
        (authority, None)
    };
    if host.is_empty()
        || host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
    {
        return Err("invalid_url");
    }
    if let Some(p) = port_opt {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid_url");
        }
        let parsed = p.parse::<u16>().map_err(|_| "invalid_url")?;
        if parsed == 0 {
            return Err("invalid_url");
        }
    }
    Ok(trimmed.to_owned())
}

/// Parse `adb devices -l` stdout into structured [`DeviceInfo`] entries.
pub fn parse_adb_devices_output(stdout: &str) -> Vec<DeviceInfo> {
    let mut devices = Vec::new();
    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with("List of devices")
            || line.starts_with('*')
        {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(serial) = parts.next() else {
            continue;
        };
        let Some(state) = parts.next() else {
            continue;
        };
        if validate_device_id(serial).is_err() {
            continue;
        }
        let mut model: Option<String> = None;
        let mut device_name: Option<String> = None;
        let mut transport_id: Option<String> = None;
        for token in parts {
            if let Some((k, v)) = token.split_once(':') {
                if v.is_empty() {
                    continue;
                }
                match k {
                    "model" => model = Some(v.to_owned()),
                    "device" => device_name = Some(v.to_owned()),
                    "transport_id" => transport_id = Some(v.to_owned()),
                    _ => {}
                }
            }
        }
        devices.push(DeviceInfo {
            id: serial.to_owned(),
            platform: DevicePlatform::Android,
            state: state.to_owned(),
            model,
            name: device_name,
            transport_id,
        });
    }
    devices
}

/// Parse `xcrun simctl list devices booted -j` JSON output into structured [`DeviceInfo`] entries.
pub fn parse_simctl_devices_output(stdout: &str) -> Vec<DeviceInfo> {
    let Ok(val) = parse_strict(stdout.as_bytes(), Limits::default()) else {
        return Vec::new();
    };
    let Some(runtime_map) = val.get("devices").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let mut devices = Vec::new();
    for (runtime, list) in runtime_map {
        let Some(items) = list.as_array() else {
            continue;
        };
        let runtime_label = runtime
            .rsplit('.')
            .next()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        for item in items {
            let Some(obj) = item.as_object() else {
                continue;
            };
            if obj.get("isAvailable").and_then(|v| v.as_bool()) == Some(false) {
                continue;
            }
            let Some(udid) = obj.get("udid").and_then(|v| v.as_str()) else {
                continue;
            };
            let state = obj.get("state").and_then(|v| v.as_str()).unwrap_or("");
            if !state.eq_ignore_ascii_case("booted") {
                continue;
            }
            if validate_device_id(udid).is_err() {
                continue;
            }
            let name = obj
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            devices.push(DeviceInfo {
                id: udid.to_owned(),
                platform: DevicePlatform::Ios,
                state: "booted".to_owned(),
                model: runtime_label.clone(),
                name,
                transport_id: None,
            });
        }
    }
    devices
}

enum BoundedCmdError {
    NotFound,
    SpawnFailed,
    Timeout,
    NonZeroExit,
}

fn run_bounded_command(
    program: &str,
    args: &[String],
    timeout: Duration,
    max_stdout: usize,
) -> Result<Vec<u8>, BoundedCmdError> {
    let mut command = fw_core::child_env::command(program, fw_core::child_env::Child::Tool);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(BoundedCmdError::NotFound);
        }
        Err(_) => return Err(BoundedCmdError::SpawnFailed),
    };
    let mut stdout = child.stdout.take().ok_or(BoundedCmdError::SpawnFailed)?;
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    // Detached reader prevents a lingering descendant holding stdout open from stalling the daemon.
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout)
            .take((max_stdout as u64).saturating_add(1))
            .read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(BoundedCmdError::NonZeroExit);
                }
                let remaining = timeout.saturating_sub(start.elapsed());
                let Ok(out) = rx.recv_timeout(remaining.max(Duration::from_millis(50))) else {
                    return Err(BoundedCmdError::Timeout);
                };
                if out.len() > max_stdout {
                    return Err(BoundedCmdError::NonZeroExit);
                }
                return Ok(out);
            }
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(BoundedCmdError::Timeout);
            }
        }
    }
}

/// Build the exact argv list for an Android `adb` action (never passed through a local shell).
pub fn build_adb_action_args(device_id: &str, action: &ValidatedAction) -> Vec<String> {
    let mut args = vec!["-s".to_owned(), device_id.to_owned(), "shell".to_owned()];
    match action {
        ValidatedAction::Tap { x, y } => {
            args.extend([
                "input".to_owned(),
                "tap".to_owned(),
                x.to_string(),
                y.to_string(),
            ]);
        }
        ValidatedAction::Text { text } => {
            args.extend([
                "input".to_owned(),
                "text".to_owned(),
                encode_adb_input_text(text),
            ]);
        }
        ValidatedAction::Keyevent { keyevent } => {
            args.extend([
                "input".to_owned(),
                "keyevent".to_owned(),
                keyevent.clone(),
            ]);
        }
        ValidatedAction::OpenUrl { url } => {
            args.extend([
                "am".to_owned(),
                "start".to_owned(),
                "-a".to_owned(),
                "android.intent.action.VIEW".to_owned(),
                "-d".to_owned(),
                url.clone(),
            ]);
        }
    }
    args
}

impl DeviceBackend for SystemDeviceBackend {
    fn discover(&self) -> DeviceDiscovery {
        let mut devices = Vec::new();
        let adb_args = vec!["devices".to_owned(), "-l".to_owned()];
        let adb_available = match run_bounded_command(
            "adb",
            &adb_args,
            DISCOVERY_TIMEOUT,
            MAX_TEXT_OUTPUT_BYTES,
        ) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                devices.extend(parse_adb_devices_output(&text));
                true
            }
            Err(BoundedCmdError::NotFound) => false,
            Err(_) => true,
        };

        #[cfg(target_os = "macos")]
        let simctl_available = {
            let sim_args = vec![
                "simctl".to_owned(),
                "list".to_owned(),
                "devices".to_owned(),
                "booted".to_owned(),
                "-j".to_owned(),
            ];
            match run_bounded_command(
                "xcrun",
                &sim_args,
                DISCOVERY_TIMEOUT,
                MAX_TEXT_OUTPUT_BYTES,
            ) {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes);
                    devices.extend(parse_simctl_devices_output(&text));
                    true
                }
                Err(BoundedCmdError::NotFound) => false,
                Err(_) => true,
            }
        };

        #[cfg(not(target_os = "macos"))]
        let simctl_available = false;

        DeviceDiscovery {
            devices,
            adb_available,
            simctl_available,
        }
    }

    fn screenshot(
        &self,
        device_id: &str,
        platform: DevicePlatform,
    ) -> Result<Vec<u8>, DeviceBackendError> {
        match platform {
            DevicePlatform::Android => {
                let args = vec![
                    "-s".to_owned(),
                    device_id.to_owned(),
                    "exec-out".to_owned(),
                    "screencap".to_owned(),
                    "-p".to_owned(),
                ];
                let bytes = run_bounded_command("adb", &args, SCREENSHOT_TIMEOUT, MAX_PNG_BYTES)
                    .map_err(|e| match e {
                        BoundedCmdError::NotFound => {
                            DeviceBackendError::ToolUnavailable("adb_not_found")
                        }
                        BoundedCmdError::Timeout => DeviceBackendError::Timeout,
                        _ => DeviceBackendError::CommandFailed("adb_screenshot_failed"),
                    })?;
                if !is_valid_png(&bytes) {
                    return Err(DeviceBackendError::InvalidScreenshot);
                }
                Ok(bytes)
            }
            DevicePlatform::Ios => {
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = device_id;
                    Err(DeviceBackendError::UnsupportedPlatform(
                        "ios_unsupported_on_platform",
                    ))
                }
                #[cfg(target_os = "macos")]
                {
                    let tag = crate::storage::nonce().map_err(|_| {
                        DeviceBackendError::CommandFailed("ios_screenshot_tmp_failed")
                    })?;
                    let tmp_path =
                        std::env::temp_dir().join(format!("fw-ios-cap-{}.png", &tag[..16]));
                    let args = vec![
                        "simctl".to_owned(),
                        "io".to_owned(),
                        device_id.to_owned(),
                        "screenshot".to_owned(),
                        "--type=png".to_owned(),
                        tmp_path.to_string_lossy().into_owned(),
                    ];
                    let res = run_bounded_command(
                        "xcrun",
                        &args,
                        SCREENSHOT_TIMEOUT,
                        MAX_TEXT_OUTPUT_BYTES,
                    );
                    let read_result = match res {
                        Ok(_) => crate::storage::read(&tmp_path, MAX_PNG_BYTES)
                            .map_err(|_| DeviceBackendError::InvalidScreenshot),
                        Err(BoundedCmdError::NotFound) => {
                            Err(DeviceBackendError::ToolUnavailable("simctl_not_found"))
                        }
                        Err(BoundedCmdError::Timeout) => Err(DeviceBackendError::Timeout),
                        Err(_) => {
                            Err(DeviceBackendError::CommandFailed("simctl_screenshot_failed"))
                        }
                    };
                    let _ = crate::storage::remove_if_present(&tmp_path);
                    let bytes = read_result?;
                    if !is_valid_png(&bytes) {
                        return Err(DeviceBackendError::InvalidScreenshot);
                    }
                    Ok(bytes)
                }
            }
        }
    }

    fn perform_action(
        &self,
        device_id: &str,
        platform: DevicePlatform,
        action: &ValidatedAction,
    ) -> Result<(), DeviceBackendError> {
        match platform {
            DevicePlatform::Android => {
                let args = build_adb_action_args(device_id, action);
                run_bounded_command("adb", &args, ACTION_TIMEOUT, MAX_TEXT_OUTPUT_BYTES).map_err(
                    |e| match e {
                        BoundedCmdError::NotFound => {
                            DeviceBackendError::ToolUnavailable("adb_not_found")
                        }
                        BoundedCmdError::Timeout => DeviceBackendError::Timeout,
                        _ => DeviceBackendError::CommandFailed("adb_action_failed"),
                    },
                )?;
                Ok(())
            }
            DevicePlatform::Ios => {
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = (device_id, action);
                    Err(DeviceBackendError::UnsupportedPlatform(
                        "ios_unsupported_on_platform",
                    ))
                }
                #[cfg(target_os = "macos")]
                {
                    match action {
                        ValidatedAction::OpenUrl { url } => {
                            let args = vec![
                                "simctl".to_owned(),
                                "openurl".to_owned(),
                                device_id.to_owned(),
                                url.clone(),
                            ];
                            run_bounded_command(
                                "xcrun",
                                &args,
                                ACTION_TIMEOUT,
                                MAX_TEXT_OUTPUT_BYTES,
                            )
                            .map_err(|e| match e {
                                BoundedCmdError::NotFound => {
                                    DeviceBackendError::ToolUnavailable("simctl_not_found")
                                }
                                BoundedCmdError::Timeout => DeviceBackendError::Timeout,
                                _ => DeviceBackendError::CommandFailed("simctl_action_failed"),
                            })?;
                            Ok(())
                        }
                        _ => Err(DeviceBackendError::UnsupportedAction(
                            "ios_action_unsupported",
                        )),
                    }
                }
            }
        }
    }
}

/// Check that captured bytes begin with the 8-byte PNG signature.
pub fn is_valid_png(bytes: &[u8]) -> bool {
    bytes.len() >= PNG_MAGIC.len() && bytes.starts_with(PNG_MAGIC)
}

/// Format an absolute file path as a normalized `file:///` URL.
pub(crate) fn path_to_file_url(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    if raw.starts_with('/') {
        format!("file://{raw}")
    } else {
        format!("file:///{raw}")
    }
}

/// Resolve the screenshot destination directory from `web_host.uploads_dir`, `daemon_dir`, or temp dir.
pub(crate) fn resolve_screenshot_dir(
    web_host: Option<&WebHostConfig>,
    daemon_dir: Option<&Path>,
    fallback_subdir: &str,
) -> PathBuf {
    if let Some(dir) = web_host.and_then(|cfg| cfg.uploads_dir.as_deref()) {
        return dir.to_path_buf();
    }
    if let Some(dir) = daemon_dir {
        return dir.join("uploads");
    }
    std::env::temp_dir().join(fallback_subdir)
}

fn parse_optional_json<T: for<'de> Deserialize<'de>>(
    body: &[u8],
    cap: usize,
) -> Result<Option<T>, Response> {
    if body.is_empty() {
        return Ok(None);
    }
    if body.len() > cap {
        return Err(error(413, "payload_too_large"));
    }
    let val = parse_strict(
        body,
        Limits {
            max_bytes: cap,
            ..Limits::default()
        },
    )
    .map_err(|_| error(400, "invalid_json"))?;
    let parsed = serde_json::from_value::<T>(val).map_err(|_| error(400, "invalid_request"))?;
    Ok(Some(parsed))
}

fn map_backend_error(err: DeviceBackendError) -> Response {
    match err {
        DeviceBackendError::ToolUnavailable(code) => error(503, code),
        DeviceBackendError::UnsupportedPlatform(code) => error(501, code),
        DeviceBackendError::UnsupportedAction(code) => error(501, code),
        DeviceBackendError::Timeout => error(504, "device_command_timeout"),
        DeviceBackendError::CommandFailed(code) => error(502, code),
        DeviceBackendError::InvalidScreenshot => error(502, "invalid_device_screenshot"),
    }
}

fn map_save_error(err: ImageAttachmentError) -> Response {
    match err {
        ImageAttachmentError::TooLarge => error(413, "payload_too_large"),
        ImageAttachmentError::UnsafePath(_) => error(403, "uploads_forbidden"),
        ImageAttachmentError::Io(_) => error(500, "screenshot_write_failed"),
        _ => error(500, "screenshot_write_failed"),
    }
}

/// Handle `GET /v1/devices` using the production system backend.
pub fn respond_list(query: Option<&str>) -> Response {
    respond_list_with_backend(query, &SystemDeviceBackend)
}

/// Handle `GET /v1/devices` with an injectable backend.
pub fn respond_list_with_backend(query: Option<&str>, backend: &dyn DeviceBackend) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let discovery = backend.discover();
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "devices": discovery.devices,
            "count": discovery.devices.len(),
            "platforms": {
                "android": { "available": discovery.adb_available },
                "ios": { "available": discovery.simctl_available },
            },
        }),
    )
}

/// Handle `POST /v1/devices/{id}/screenshot` using the production system backend.
pub fn respond_screenshot(
    device_id: &str,
    query: Option<&str>,
    body: &[u8],
    web_host: Option<&WebHostConfig>,
    daemon_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Response {
    let dir = resolve_screenshot_dir(web_host, daemon_dir, "fleet-watch-device-screenshots");
    respond_screenshot_with_backend(device_id, query, body, &dir, &SystemDeviceBackend, now)
}

/// Handle `POST /v1/devices/{id}/screenshot` with an injectable backend and explicit output directory.
pub fn respond_screenshot_with_backend(
    device_id: &str,
    query: Option<&str>,
    body: &[u8],
    uploads_dir: &Path,
    backend: &dyn DeviceBackend,
    now: DateTime<Utc>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    if let Err(code) = validate_device_id(device_id) {
        return error(400, code);
    }
    let parsed = match parse_optional_json::<ScreenshotBody>(body, MAX_DEVICE_BODY_BYTES) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let platform = match infer_platform(
        device_id,
        parsed.as_ref().and_then(|b| b.platform.as_deref()),
    ) {
        Ok(p) => p,
        Err(code) => return error(400, code),
    };
    if uploads_dir.as_os_str().is_empty() || has_parent_dir_component(uploads_dir) {
        return error(403, "uploads_forbidden");
    }
    if ensure_dir_no_reparse(uploads_dir).is_err() {
        return error(403, "uploads_forbidden");
    }
    let png_bytes = match backend.screenshot(device_id, platform) {
        Ok(bytes) => bytes,
        Err(err) => return map_backend_error(err),
    };
    if !is_valid_png(&png_bytes) {
        return error(502, "invalid_device_screenshot");
    }
    let byte_len = png_bytes.len();
    let saved = match save_decoded_attachment(uploads_dir, "png", &png_bytes, now) {
        Ok(path) => path,
        Err(err) => return map_save_error(err),
    };
    let upload_id = saved
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let path_str = saved.to_string_lossy().into_owned();
    let url = path_to_file_url(&saved);
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "device_id": device_id,
            "platform": platform.as_str(),
            "upload_id": upload_id,
            "path": path_str,
            "url": url,
            "mime": "image/png",
            "bytes": byte_len,
        }),
    )
}

/// Handle `POST /v1/devices/{id}/action` using the production system backend.
pub fn respond_action(device_id: &str, query: Option<&str>, body: &[u8]) -> Response {
    respond_action_with_backend(device_id, query, body, &SystemDeviceBackend)
}

/// Handle `POST /v1/devices/{id}/action` with an injectable backend.
pub fn respond_action_with_backend(
    device_id: &str,
    query: Option<&str>,
    body: &[u8],
    backend: &dyn DeviceBackend,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    if let Err(code) = validate_device_id(device_id) {
        return error(400, code);
    }
    if body.is_empty() {
        return error(400, "empty_body");
    }
    let req = match parse_optional_json::<ActionBody>(body, MAX_DEVICE_BODY_BYTES) {
        Ok(Some(v)) => v,
        Ok(None) => return error(400, "empty_body"),
        Err(resp) => return resp,
    };
    let platform = match infer_platform(device_id, req.platform.as_deref()) {
        Ok(p) => p,
        Err(code) => return error(400, code),
    };
    let action = match validate_action_body(&req) {
        Ok(a) => a,
        Err(code) => return error(400, code),
    };
    if let Err(err) = backend.perform_action(device_id, platform, &action) {
        return map_backend_error(err);
    }
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "device_id": device_id,
            "platform": platform.as_str(),
            "action": action.kind(),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct FakeDeviceBackend {
        discovery: DeviceDiscovery,
        screenshot_result: Result<Vec<u8>, DeviceBackendError>,
        recorded_actions: Mutex<Vec<(String, DevicePlatform, ValidatedAction)>>,
    }

    impl FakeDeviceBackend {
        fn new(devices: Vec<DeviceInfo>) -> Self {
            Self {
                discovery: DeviceDiscovery {
                    devices,
                    adb_available: true,
                    simctl_available: false,
                },
                screenshot_result: Ok(b"\x89PNG\r\n\x1a\nfake-png-bytes".to_vec()),
                recorded_actions: Mutex::new(Vec::new()),
            }
        }
    }

    impl DeviceBackend for FakeDeviceBackend {
        fn discover(&self) -> DeviceDiscovery {
            self.discovery.clone()
        }

        fn screenshot(
            &self,
            _device_id: &str,
            _platform: DevicePlatform,
        ) -> Result<Vec<u8>, DeviceBackendError> {
            self.screenshot_result.clone()
        }

        fn perform_action(
            &self,
            device_id: &str,
            platform: DevicePlatform,
            action: &ValidatedAction,
        ) -> Result<(), DeviceBackendError> {
            self.recorded_actions.lock().unwrap().push((
                device_id.to_owned(),
                platform,
                action.clone(),
            ));
            Ok(())
        }
    }

    #[test]
    fn parses_adb_devices_list_output() {
        let sample = "\
* daemon not running; starting now at tcp:5037
* daemon started successfully
List of devices attached
emulator-5554          device product:sdk_gphone64_x86_64 model:sdk_gphone64_x86_64 device:emu64xa transport_id:1
127.0.0.1:5555         offline transport_id:2
-bad-flag-id           device model:Injected
R5CR999999             unauthorized usb:1-2 transport_id:3
";
        let devices = parse_adb_devices_output(sample);
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0].id, "emulator-5554");
        assert_eq!(devices[0].platform, DevicePlatform::Android);
        assert_eq!(devices[0].state, "device");
        assert_eq!(devices[0].model.as_deref(), Some("sdk_gphone64_x86_64"));
        assert_eq!(devices[0].name.as_deref(), Some("emu64xa"));
        assert_eq!(devices[0].transport_id.as_deref(), Some("1"));
        assert_eq!(devices[1].id, "127.0.0.1:5555");
        assert_eq!(devices[1].state, "offline");
        assert_eq!(devices[2].id, "R5CR999999");
        assert_eq!(devices[2].state, "unauthorized");
    }

    #[test]
    fn parses_simctl_booted_devices_json() {
        let sample = r#"{
            "devices": {
                "com.apple.CoreSimulator.SimRuntime.iOS-18-1": [
                    {
                        "udid": "A1B2C3D4-E5F6-7890-ABCD-EF1234567890",
                        "name": "iPhone 16 Pro",
                        "state": "Booted",
                        "isAvailable": true
                    },
                    {
                        "udid": "11111111-2222-3333-4444-555555555555",
                        "name": "iPhone 15",
                        "state": "Shutdown",
                        "isAvailable": true
                    },
                    {
                        "udid": "22222222-2222-3333-4444-555555555555",
                        "name": "Unavailable",
                        "state": "Booted",
                        "isAvailable": false
                    }
                ]
            }
        }"#;
        let devices = parse_simctl_devices_output(sample);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].id, "A1B2C3D4-E5F6-7890-ABCD-EF1234567890");
        assert_eq!(devices[0].platform, DevicePlatform::Ios);
        assert_eq!(devices[0].state, "booted");
        assert_eq!(devices[0].name.as_deref(), Some("iPhone 16 Pro"));
        assert_eq!(devices[0].model.as_deref(), Some("iOS-18-1"));
    }

    #[test]
    fn validates_device_id_and_rejects_injection() {
        for ok in [
            "emulator-5554",
            "R5CR123456",
            "127.0.0.1:5555",
            "booted",
            "A1B2C3D4-E5F6-7890-ABCD-EF1234567890",
        ] {
            assert!(validate_device_id(ok).is_ok(), "{ok:?}");
        }
        for bad in [
            "",
            "-s",
            "--help",
            "../etc",
            "dev;rm",
            "dev id",
            "dev/1",
            "dev\\1",
            "dev$HOME",
            "dev`id`",
        ] {
            assert!(validate_device_id(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn validates_actions_and_blocks_shell_injection() {
        let tap = ActionBody {
            action: "tap".into(),
            platform: None,
            x: Some(120),
            y: Some(340),
            text: None,
            keyevent: None,
            url: None,
        };
        assert_eq!(
            validate_action_body(&tap),
            Ok(ValidatedAction::Tap { x: 120, y: 340 })
        );

        let bad_tap = ActionBody {
            action: "tap".into(),
            platform: None,
            x: Some(-1),
            y: Some(10),
            text: None,
            keyevent: None,
            url: None,
        };
        assert_eq!(validate_action_body(&bad_tap), Err("invalid_tap_coordinates"));

        let good_text = ActionBody {
            action: "text".into(),
            platform: None,
            x: None,
            y: None,
            text: Some("hello world 123".into()),
            keyevent: None,
            url: None,
        };
        assert_eq!(
            validate_action_body(&good_text),
            Ok(ValidatedAction::Text {
                text: "hello world 123".into()
            })
        );
        assert_eq!(encode_adb_input_text("hello world 123"), "hello%sworld%s123");

        for injected in [
            "hello; rm -rf /",
            "$(whoami)",
            "`id`",
            "a|b",
            "a&b",
            "quote'here",
            "quote\"here",
            "line\nbreak",
        ] {
            assert!(validate_device_text(injected).is_err(), "{injected:?}");
        }

        assert_eq!(validate_keyevent("KEYCODE_HOME").as_deref(), Ok("KEYCODE_HOME"));
        assert_eq!(validate_keyevent("keycode_back").as_deref(), Ok("KEYCODE_BACK"));
        assert_eq!(validate_keyevent("66").as_deref(), Ok("66"));
        for bad_key in ["", "HOME", "KEYCODE_HOME;id", "1000", "-1", "KEYCODE_"] {
            assert!(validate_keyevent(bad_key).is_err(), "{bad_key:?}");
        }

        assert_eq!(
            validate_action_url("https://example.com/path?a=1").as_deref(),
            Ok("https://example.com/path?a=1")
        );
        for bad_url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://example.com/?a=1&b=2", // `&` rejected to prevent device-shell metachar injection
            "https://example.com/;id",
            "https://user:pass@example.com/",
            "http://example.com:0/",
        ] {
            assert!(validate_action_url(bad_url).is_err(), "{bad_url:?}");
        }
    }

    #[test]
    fn route_handlers_list_screenshot_and_action_with_fake_backend() {
        let backend = FakeDeviceBackend::new(vec![DeviceInfo {
            id: "emulator-5554".into(),
            platform: DevicePlatform::Android,
            state: "device".into(),
            model: Some("Pixel_8".into()),
            name: Some("emu".into()),
            transport_id: Some("1".into()),
        }]);

        let list_resp = respond_list_with_backend(None, &backend);
        assert_eq!(list_resp.status, 200);
        assert_eq!(list_resp.header("connection"), Some("close"));
        let list_json: serde_json::Value = serde_json::from_slice(&list_resp.body).unwrap();
        assert_eq!(list_json["ok"], true);
        assert_eq!(list_json["count"], 1);
        assert_eq!(list_json["devices"][0]["id"], "emulator-5554");

        let dir = std::env::temp_dir().join(format!(
            "fw_device_shot_{}_{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let shot_resp = respond_screenshot_with_backend(
            "emulator-5554",
            None,
            b"{}",
            &dir,
            &backend,
            Utc::now(),
        );
        assert_eq!(shot_resp.status, 200);
        let shot_json: serde_json::Value = serde_json::from_slice(&shot_resp.body).unwrap();
        assert_eq!(shot_json["ok"], true);
        assert_eq!(shot_json["mime"], "image/png");
        let saved_path = PathBuf::from(shot_json["path"].as_str().unwrap());
        assert!(saved_path.is_file());
        assert!(shot_json["url"].as_str().unwrap().starts_with("file:///"));
        let _ = std::fs::remove_dir_all(&dir);

        let action_resp = respond_action_with_backend(
            "emulator-5554",
            None,
            br#"{"action":"tap","x":50,"y":75}"#,
            &backend,
        );
        assert_eq!(action_resp.status, 200);
        let recorded = backend.recorded_actions.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "emulator-5554");
        assert_eq!(recorded[0].1, DevicePlatform::Android);
        assert_eq!(recorded[0].2, ValidatedAction::Tap { x: 50, y: 75 });
    }
}
