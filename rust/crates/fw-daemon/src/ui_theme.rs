//! Persistent UI theme and sidebar thread-row preferences behind
//! `GET`/`PATCH /v1/ui/theme`.
//!
//! Stores theme preset, interface style, and sidebar thread row metadata and
//! density preferences in one validated atomic JSON document so both the Web
//! UI and MCP agents (`theme_set`) stay in sync without editing raw configs.
#![forbid(unsafe_code)]

pub mod color_tokens;

use crate::storage;
use chrono::Utc;
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Response, SCHEMA_VERSION, error, json_response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

pub const UI_THEME_PATH: &str = "/v1/ui/theme";
pub const UI_THEME_FILE_NAME: &str = "ui_theme.json";
pub const UI_THEME_LOCK_FILE_NAME: &str = "ui_theme.json.lock";
pub const MAX_BODY_BYTES: usize = 16 * 1024;
const MAX_STORE_BYTES: usize = 32 * 1024;
const MAX_JSON_DEPTH: usize = 6;
const STORE_VERSION: u32 = 1;
const LOCK_WAIT_MS: u64 = 2_000;
const LOCK_POLL_MS: u64 = 10;

pub const DEFAULT_THEME_PRESET: &str = "obsidian";
pub const DEFAULT_INTERFACE_STYLE: &str = "glass";
pub const DEFAULT_SIDEBAR_DENSITY: &str = "comfortable";

pub const THEME_PRESETS: [&str; 8] = [
    "obsidian",
    "alabaster",
    "midnight-neon",
    "forest-calm",
    "amber-terminal",
    "sakura-anime",
    "high-contrast",
    "xreal-hud",
];
pub const INTERFACE_STYLES: [&str; 4] = ["gallery", "instrument", "glass", "material"];
pub const SIDEBAR_DENSITIES: [&str; 3] = ["compact", "comfortable", "spacious"];

/// Orders read-modify-write updates in this process; the sidecar lock orders
/// concurrent processes.
static WRITE: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidebarRowPrefs {
    pub density: String,
    pub show_snippet: bool,
    pub show_meta: bool,
    pub show_badges: bool,
    pub show_status_dot: bool,
}

impl Default for SidebarRowPrefs {
    fn default() -> Self {
        Self {
            density: DEFAULT_SIDEBAR_DENSITY.to_owned(),
            show_snippet: true,
            show_meta: true,
            show_badges: true,
            show_status_dot: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiThemeState {
    pub version: u32,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    pub theme_preset: String,
    pub interface_style: String,
    pub sidebar_rows: SidebarRowPrefs,
}

impl Default for UiThemeState {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            revision: 0,
            updated_at: None,
            theme_preset: DEFAULT_THEME_PRESET.to_owned(),
            interface_style: DEFAULT_INTERFACE_STYLE.to_owned(),
            sidebar_rows: SidebarRowPrefs::default(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidebarRowPatch {
    pub density: Option<String>,
    pub show_snippet: Option<bool>,
    pub show_meta: Option<bool>,
    pub show_badges: Option<bool>,
    pub show_status_dot: Option<bool>,
}

impl SidebarRowPatch {
    pub fn is_empty(&self) -> bool {
        self.density.is_none()
            && self.show_snippet.is_none()
            && self.show_meta.is_none()
            && self.show_badges.is_none()
            && self.show_status_dot.is_none()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiThemePatch {
    pub expected_revision: Option<u64>,
    pub reset: Option<bool>,
    pub theme_preset: Option<String>,
    pub interface_style: Option<String>,
    pub sidebar_rows: Option<SidebarRowPatch>,
}

impl UiThemePatch {
    pub fn is_empty(&self) -> bool {
        self.reset != Some(true)
            && self.theme_preset.is_none()
            && self.interface_style.is_none()
            && self
                .sidebar_rows
                .as_ref()
                .is_none_or(SidebarRowPatch::is_empty)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiThemeError {
    Invalid(&'static str),
    Conflict,
    TooLarge,
    Corrupt,
    Busy,
    Unavailable,
}

impl UiThemeError {
    pub fn response(self) -> Response {
        match self {
            Self::Invalid(code) => error(400, code),
            Self::Conflict => error(409, "theme_changed"),
            Self::TooLarge => error(413, "payload_too_large"),
            Self::Corrupt => error(500, "ui_theme_store_corrupt"),
            Self::Busy => error(503, "ui_theme_store_busy"),
            Self::Unavailable => error(500, "ui_theme_store_unavailable"),
        }
    }
}

fn limits(max_bytes: usize) -> Limits {
    Limits {
        max_bytes,
        max_depth: MAX_JSON_DEPTH,
    }
}

fn validate_theme_preset(preset: &str) -> Result<(), UiThemeError> {
    if THEME_PRESETS.contains(&preset) {
        Ok(())
    } else {
        Err(UiThemeError::Invalid("invalid_theme_preset"))
    }
}

fn validate_interface_style(style: &str) -> Result<(), UiThemeError> {
    if INTERFACE_STYLES.contains(&style) {
        Ok(())
    } else {
        Err(UiThemeError::Invalid("invalid_interface_style"))
    }
}

fn validate_sidebar_density(density: &str) -> Result<(), UiThemeError> {
    if SIDEBAR_DENSITIES.contains(&density) {
        Ok(())
    } else {
        Err(UiThemeError::Invalid("invalid_sidebar_density"))
    }
}

fn validate_state(state: &UiThemeState) -> Result<(), UiThemeError> {
    if state.version != STORE_VERSION {
        return Err(UiThemeError::Corrupt);
    }
    validate_theme_preset(&state.theme_preset).map_err(|_| UiThemeError::Corrupt)?;
    validate_interface_style(&state.interface_style).map_err(|_| UiThemeError::Corrupt)?;
    validate_sidebar_density(&state.sidebar_rows.density).map_err(|_| UiThemeError::Corrupt)?;
    Ok(())
}

/// Strictly parses and validates a `PATCH /v1/ui/theme` body.
pub fn parse_patch_body(body: &[u8]) -> Result<UiThemePatch, UiThemeError> {
    if body.is_empty() {
        return Err(UiThemeError::Invalid("empty_body"));
    }
    if body.len() > MAX_BODY_BYTES {
        return Err(UiThemeError::TooLarge);
    }
    let value = parse_strict(body, limits(MAX_BODY_BYTES))
        .map_err(|_| UiThemeError::Invalid("invalid_json"))?;
    if !value.is_object() {
        return Err(UiThemeError::Invalid("invalid_request"));
    }
    let patch: UiThemePatch =
        serde_json::from_value(value).map_err(|_| UiThemeError::Invalid("invalid_request"))?;
    if patch.is_empty() {
        return Err(UiThemeError::Invalid("empty_theme_patch"));
    }
    if let Some(ref preset) = patch.theme_preset {
        validate_theme_preset(preset)?;
    }
    if let Some(ref style) = patch.interface_style {
        validate_interface_style(style)?;
    }
    if let Some(density) = patch.sidebar_rows.as_ref().and_then(|s| s.density.as_ref()) {
        validate_sidebar_density(density)?;
    }
    Ok(patch)
}

/// UI theme preferences persisted as one JSON document in the daemon state dir.
#[derive(Debug, Clone)]
pub struct UiThemeStore {
    dir: PathBuf,
}

impl UiThemeStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self) -> PathBuf {
        self.dir.join(UI_THEME_FILE_NAME)
    }

    /// Returns stored preferences, or defaults when nothing was saved yet.
    /// A corrupt stored file is reported, never silently reset.
    pub fn load(&self) -> Result<UiThemeState, UiThemeError> {
        let path = self.path();
        match storage::regular_exists_no_follow(&path) {
            Ok(true) => {}
            Ok(false) => return Ok(UiThemeState::default()),
            Err(_) => return Err(UiThemeError::Unavailable),
        }
        let bytes = storage::read(&path, MAX_STORE_BYTES).map_err(|_| UiThemeError::Unavailable)?;
        let value = fw_core::json::parse_config(&bytes, limits(MAX_STORE_BYTES))
            .map_err(|_| UiThemeError::Corrupt)?;
        if !value.is_object() {
            return Err(UiThemeError::Corrupt);
        }
        let state: UiThemeState =
            serde_json::from_value(value).map_err(|_| UiThemeError::Corrupt)?;
        validate_state(&state)?;
        Ok(state)
    }

    /// Applies a validated partial update atomically under the process and
    /// sidecar locks, incrementing `revision` on every write.
    pub fn patch(&self, patch: &UiThemePatch) -> Result<UiThemeState, UiThemeError> {
        self.patch_and_publish(patch, None)
    }

    fn patch_and_publish(
        &self,
        patch: &UiThemePatch,
        events: Option<&crate::sse::EventBus>,
    ) -> Result<UiThemeState, UiThemeError> {
        let _guard = WRITE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        storage::ensure_dir_no_reparse(&self.dir).map_err(|_| UiThemeError::Unavailable)?;
        let wait = Duration::from_millis(LOCK_WAIT_MS);
        let poll = Duration::from_millis(LOCK_POLL_MS);
        let lock_path = self.dir.join(UI_THEME_LOCK_FILE_NAME);
        let _disk = fw_core::storage::lock_sidecar(&lock_path, wait, poll)
            .map_err(|_| UiThemeError::Busy)?;

        let current = self.load()?;
        if patch.expected_revision.is_some_and(|revision| revision != current.revision) {
            return Err(UiThemeError::Conflict);
        }
        let mut next = if patch.reset == Some(true) {
            UiThemeState {
                revision: current.revision,
                ..UiThemeState::default()
            }
        } else {
            current
        };
        if let Some(ref preset) = patch.theme_preset {
            validate_theme_preset(preset)?;
            next.theme_preset = preset.clone();
        }
        if let Some(ref style) = patch.interface_style {
            validate_interface_style(style)?;
            next.interface_style = style.clone();
        }
        if let Some(ref rows) = patch.sidebar_rows {
            if let Some(ref density) = rows.density {
                validate_sidebar_density(density)?;
                next.sidebar_rows.density = density.clone();
            }
            if let Some(v) = rows.show_snippet {
                next.sidebar_rows.show_snippet = v;
            }
            if let Some(v) = rows.show_meta {
                next.sidebar_rows.show_meta = v;
            }
            if let Some(v) = rows.show_badges {
                next.sidebar_rows.show_badges = v;
            }
            if let Some(v) = rows.show_status_dot {
                next.sidebar_rows.show_status_dot = v;
            }
        }
        next.version = STORE_VERSION;
        next.revision = next.revision.saturating_add(1);
        next.updated_at = Some(Utc::now().to_rfc3339());

        let bytes = serde_json::to_vec(&next).map_err(|_| UiThemeError::Unavailable)?;
        if bytes.len() > MAX_STORE_BYTES {
            return Err(UiThemeError::TooLarge);
        }
        storage::atomic_with(&self.path(), None, |file| file.write_all(&bytes))
            .map_err(|_| UiThemeError::Unavailable)?;
        // Publish in commit order while the write lock is held. A receipt retry
        // never reaches this point, even if receipt completion failed.
        if let Some(bus) = events {
            bus.publish(crate::sse::LiveEvent::UiThemeChanged { revision: next.revision });
        }
        Ok(next)
    }
}

fn state_response(state: &UiThemeState) -> Response {
    let tokens = color_tokens::resolve_preset_tokens(&state.theme_preset);
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "revision": state.revision,
            "updated_at": state.updated_at,
            "theme_preset": state.theme_preset,
            "interface_style": state.interface_style,
            "sidebar_rows": state.sidebar_rows,
            "tokens": tokens,
            "supported_theme_presets": THEME_PRESETS,
            "supported_interface_styles": INTERFACE_STYLES,
            "supported_sidebar_densities": SIDEBAR_DENSITIES,
        }),
    )
}

/// `GET`/`HEAD /v1/ui/theme`: returns current UI theme & sidebar row preferences.
pub fn respond_ui_theme_get(dir: &Path) -> Response {
    match UiThemeStore::new(dir).load() {
        Ok(state) => state_response(&state),
        Err(err) => err.response(),
    }
}

/// `PATCH /v1/ui/theme`: merges validated updates and echoes the persisted state.
pub fn respond_ui_theme_patch(dir: &Path, body: &[u8]) -> Response {
    patch_with_events(dir, body, None)
}

pub(crate) fn patch_with_events(
    dir: &Path,
    body: &[u8],
    events: Option<&crate::sse::EventBus>,
) -> Response {
    let patch = match parse_patch_body(body) {
        Ok(patch) => patch,
        Err(err) => return err.response(),
    };
    match UiThemeStore::new(dir).patch_and_publish(&patch, events) {
        Ok(state) => state_response(&state),
        Err(err) => err.response(),
    }
}

#[cfg(test)]
#[path = "ui_theme_tests.rs"]
mod tests;
