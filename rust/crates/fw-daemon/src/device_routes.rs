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
    storage::ensure_dir_no_reparse,
    uploads::{
        ImageAttachmentError, UploadConfig, has_parent_dir_component, save_decoded_attachment,
    },
};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Response, SCHEMA_VERSION, error, json_response};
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
pub fn infer_platform(
    device_id: &str,
    explicit: Option<&str>,
) -> Result<DevicePlatform, &'static str> {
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
            if body.x.is_some() || body.y.is_some() || body.keyevent.is_some() || body.url.is_some()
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
            if body.x.is_some() || body.y.is_some() || body.text.is_some() || body.url.is_some() {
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
        if line.is_empty() || line.starts_with("List of devices") || line.starts_with('*') {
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

#[cfg(test)]
mod tests;

include!("device_routes/devices.rs");

include!("device_routes/screenshots.rs");
