//! Read the installed update state and verify a local manifest using the native updater.
//! Only authenticated release metadata reaches the window.

#[cfg(test)]
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::contract::{clean_text, ShellError, ShellErrorCode};
use crate::daemon_client;
use crate::runner::{process_env, skill_dir, Limits};
#[cfg(test)]
use crate::runner::{python, run_json, PYTHON_FLAGS};

/// One local read and one signature check; the helper prints a few hundred bytes.
pub const UPDATE_LIMITS: Limits = Limits { timeout: Duration::from_secs(20), max_stdout_bytes: 64 * 1024 };
/// Same cap as `usage_update.MAX_MANIFEST_BYTES`.
pub const MAX_MANIFEST_BYTES: u64 = 1 << 20;
/// Longest manifest path the panel accepts.
pub const MAX_SOURCE_CHARS: usize = 1024;
const MANIFEST_EXTENSION: &str = ".json";
/// Release channels the panel can select; a manifest without `channel` is on the default one.
pub const CHANNELS: &[&str] = &["stable", "beta"];
pub const DEFAULT_CHANNEL: &str = "stable";
/// The commands the panel shows. The window never runs them.
pub const UPDATE_COMMAND: &str = "fleet-watch update --status";
pub const ROLLBACK_COMMAND: &str = "Restore the previous verified platform release";
const MAX_VERSION_LEN: usize = 64;
const MAX_ARTIFACT_NAME_LEN: usize = 128;
const MAX_BACKUP_NAME_LEN: usize = 96;
const MAX_BACKUPS: usize = 16;
const MAX_STATUS_WORD_LEN: usize = 24;
const SHA256_HEX_LEN: usize = 64;
const GIT_SHA_HEX_LEN: usize = 40;
const KEY_FINGERPRINT_HEX_LEN: usize = 16;
/// `usage_update.py` names backups `<from version>-YYYYmmdd-HHMMSS[-N]`.
const BACKUP_DATE_DIGITS: usize = 8;
const BACKUP_TIME_DIGITS: usize = 6;
const VERBATIM_PREFIX: &str = r"\\?\";
const VERBATIM_UNC_PREFIX: &str = r"\\?\UNC\";
const DEVICE_PREFIX: &str = r"\\.\";

// ---------------------------------------------------------------------------------------------- verdicts

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Keep the installed version.
    Stay,
    /// A newer signed release exists; the user runs the update command themselves.
    Update,
    /// The manifest could not be trusted or does not fit this install; nothing to act on.
    Warn,
    /// The request itself was refused before any file was read.
    Refused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    UpToDate,
    DowngradeRefused,
    UpdateAvailable,
    SignatureInvalid,
    KeyUnavailable,
    ManifestUnreadable,
    ManifestMalformed,
    InstalledUnknown,
    ChannelMismatch,
    UnsupportedReinstall,
    UrlRefusedAirgap,
    UrlNotSupported,
    UncRefusedAirgap,
    DevicePathRefused,
    PathInvalid,
    PathNotAbsolute,
    NotJsonFile,
    FileMissing,
    NotRegularFile,
    TooLarge,
    ChannelInvalid,
}

impl Reason {
    pub fn verdict(self) -> Verdict {
        match self {
            Reason::UpToDate | Reason::DowngradeRefused => Verdict::Stay,
            Reason::UpdateAvailable => Verdict::Update,
            Reason::SignatureInvalid
            | Reason::KeyUnavailable
            | Reason::ManifestUnreadable
            | Reason::ManifestMalformed
            | Reason::InstalledUnknown
            | Reason::ChannelMismatch
            | Reason::UnsupportedReinstall => Verdict::Warn,
            Reason::UrlRefusedAirgap
            | Reason::UrlNotSupported
            | Reason::UncRefusedAirgap
            | Reason::DevicePathRefused
            | Reason::PathInvalid
            | Reason::PathNotAbsolute
            | Reason::NotJsonFile
            | Reason::FileMissing
            | Reason::NotRegularFile
            | Reason::TooLarge
            | Reason::ChannelInvalid => Verdict::Refused,
        }
    }

    fn from_helper(code: Option<&str>) -> Reason {
        match code {
            Some("signature_invalid") => Reason::SignatureInvalid,
            Some("key_unavailable") => Reason::KeyUnavailable,
            Some("manifest_malformed") => Reason::ManifestMalformed,
            _ => Reason::ManifestUnreadable,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Patch,
    Full,
}

/// The archive `install.py --update` would fetch for this install, as the signed manifest names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Artifact {
    pub kind: ArtifactKind,
    pub file: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateCheck {
    pub demo: bool,
    pub verdict: Verdict,
    pub reason: Reason,
    pub airgap: bool,
    pub selected_channel: String,
    pub signature_verified: bool,
    pub installed: Option<String>,
    pub latest: Option<String>,
    pub min_supported: Option<String>,
    pub channel: Option<String>,
    pub required: bool,
    pub rollback_sha: Option<String>,
    pub artifact: Option<Artifact>,
    pub published: Option<String>,
    pub notes_summary: Option<String>,
    /// Shown for an `update` verdict only. Never run by the window.
    pub update_command: Option<&'static str>,
}

impl UpdateCheck {
    fn empty(reason: Reason, channel: &str, airgap: bool) -> Self {
        Self {
            demo: false,
            verdict: reason.verdict(),
            reason,
            airgap,
            selected_channel: channel.to_string(),
            signature_verified: false,
            installed: None,
            latest: None,
            min_supported: None,
            channel: None,
            required: false,
            rollback_sha: None,
            artifact: None,
            published: None,
            notes_summary: None,
            update_command: None,
        }
    }

    fn set_reason(&mut self, reason: Reason) {
        self.reason = reason;
        self.verdict = reason.verdict();
        self.update_command = (self.verdict == Verdict::Update).then_some(UPDATE_COMMAND);
    }
}

// ---------------------------------------------------------------------------------------------- path rules

fn has_url_scheme(s: &str) -> bool {
    if s.contains("://") {
        return true;
    }
    // `scheme:` with two or more scheme characters; a single letter is a Windows drive.
    let Some((scheme, _)) = s.split_once(':') else {
        return false;
    };
    scheme.len() >= 2
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn is_device_path(s: &str) -> bool {
    let unified = s.replace('/', "\\");
    unified.starts_with(VERBATIM_PREFIX) || unified.starts_with(DEVICE_PREFIX)
}

fn is_unc_path(s: &str) -> bool {
    s.starts_with("\\\\") || s.starts_with("//") || s.starts_with("\\/") || s.starts_with("/\\")
}

/// Lexical rules for the typed manifest source. URLs are always refused (this window has no network path);
/// UNC shares only outside airgap mode; Win32 device and verbatim paths never.
pub fn classify_source(raw: &str, airgap: bool) -> Result<PathBuf, Reason> {
    let s = raw.trim();
    if s.is_empty() || s.chars().count() > MAX_SOURCE_CHARS || s.chars().any(char::is_control) {
        return Err(Reason::PathInvalid);
    }
    if has_url_scheme(s) {
        return Err(if airgap { Reason::UrlRefusedAirgap } else { Reason::UrlNotSupported });
    }
    if is_device_path(s) {
        return Err(Reason::DevicePathRefused);
    }
    if is_unc_path(s) && airgap {
        return Err(Reason::UncRefusedAirgap);
    }
    let path = PathBuf::from(s);
    if !path.is_absolute() {
        return Err(Reason::PathNotAbsolute);
    }
    if !s.to_ascii_lowercase().ends_with(MANIFEST_EXTENSION) {
        return Err(Reason::NotJsonFile);
    }
    Ok(path)
}

/// Filesystem rules: a regular, non-link file within the size cap. The canonical path is checked again, so a
/// mapped network drive (which canonicalizes to `\\?\UNC\...`) is refused in airgap mode too.
pub fn check_file(path: &Path, airgap: bool) -> Result<PathBuf, Reason> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Reason::FileMissing),
        Err(_) => return Err(Reason::NotRegularFile),
    };
    if !crate::is_regular_non_reparse(&meta) {
        return Err(Reason::NotRegularFile);
    }
    if meta.len() > MAX_MANIFEST_BYTES {
        return Err(Reason::TooLarge);
    }
    let canonical = std::fs::canonicalize(path).map_err(|_| Reason::NotRegularFile)?;
    let text = canonical.to_string_lossy();
    if airgap && (text.starts_with(VERBATIM_UNC_PREFIX) || is_unc_path(&text) && !text.starts_with(VERBATIM_PREFIX)) {
        return Err(Reason::UncRefusedAirgap);
    }
    Ok(canonical)
}

// ---------------------------------------------------------------------------------------------- field rules

fn version_text(value: Option<&Value>) -> Option<String> {
    let s = value?.as_str()?;
    let ok = !s.is_empty()
        && s.len() <= MAX_VERSION_LEN
        && s.starts_with(|c: char| c.is_ascii_digit())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    ok.then(|| s.to_string())
}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Optional extension field: absent/null is `Ok(None)`, a wrong type or value is `Err`.
fn optional<T>(value: Option<&Value>, parse: impl Fn(&Value) -> Option<T>) -> Result<Option<T>, ()> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(v) => parse(v).map(Some).ok_or(()),
    }
}

fn parse_channel(v: &Value) -> Option<String> {
    v.as_str().filter(|s| CHANNELS.contains(s)).map(str::to_string)
}

fn parse_rollback_sha(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| is_lower_hex(s, GIT_SHA_HEX_LEN) || is_lower_hex(s, SHA256_HEX_LEN))
        .map(str::to_string)
}

fn is_artifact_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_ARTIFACT_NAME_LEN
        && s.to_ascii_lowercase().ends_with(".zip")
        && !s.starts_with('.')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
}

fn parse_artifact(v: &Value) -> Option<Artifact> {
    let kind = match v.get("kind")?.as_str()? {
        "patch" => ArtifactKind::Patch,
        "full" => ArtifactKind::Full,
        _ => return None,
    };
    let file = v.get("file")?.as_str().filter(|s| is_artifact_name(s))?.to_string();
    let sha256 = v.get("sha256")?.as_str().filter(|s| is_lower_hex(s, SHA256_HEX_LEN))?.to_string();
    let size = v.get("size")?.as_u64()?;
    Some(Artifact { kind, file, sha256, size })
}

/// Turn the verifier's JSON into a verdict. Pure: unit-tested without Python.
pub fn evaluate(helper: &Value, selected_channel: &str, airgap: bool) -> UpdateCheck {
    let mut out = UpdateCheck::empty(Reason::ManifestUnreadable, selected_channel, airgap);
    out.installed = version_text(helper.get("installed"));
    if helper.get("verified").and_then(Value::as_bool) != Some(true) {
        out.set_reason(Reason::from_helper(helper.get("reason").and_then(Value::as_str)));
        return out;
    }
    out.signature_verified = true;
    let is_native = helper.get("manifest_kind").and_then(Value::as_str) == Some("native");
    out.latest = version_text(helper.get("latest"));
    out.min_supported = version_text(helper.get("min_supported"))
        .or_else(|| is_native.then(|| version_text(helper.get("from_version"))).flatten());
    out.published = clean_text(helper.get("published"));
    out.notes_summary = clean_text(helper.get("notes"));
    out.artifact = helper.get("artifact").and_then(parse_artifact);
    let channel = optional(helper.get("channel"), parse_channel);
    let required = optional(helper.get("required"), Value::as_bool);
    let rollback = optional(helper.get("rollback_sha"), parse_rollback_sha);
    out.channel = Some(channel.clone().ok().flatten().unwrap_or_else(|| DEFAULT_CHANNEL.to_string()));
    out.required = required.ok().flatten().unwrap_or(false);
    out.rollback_sha = rollback.clone().ok().flatten();
    let malformed = out.latest.is_none()
        || out.min_supported.is_none()
        || (!is_native && out.artifact.is_none())
        || channel.is_err()
        || required.is_err()
        || rollback.is_err()
        || helper.get("published").is_some_and(|v| !v.is_null() && !v.is_string());
    if malformed {
        out.channel = channel.ok().flatten();
        out.set_reason(Reason::ManifestMalformed);
        return out;
    }
    if out.installed.is_none() {
        out.set_reason(Reason::InstalledUnknown);
        return out;
    }
    if out.channel.as_deref() != Some(selected_channel) {
        out.set_reason(Reason::ChannelMismatch);
        return out;
    }
    let reason = match (helper.get("status").and_then(Value::as_str), helper.get("latest_cmp").and_then(Value::as_i64)) {
        (Some("unsupported"), _) => Reason::UnsupportedReinstall,
        (Some("available"), Some(1)) => Reason::UpdateAvailable,
        (Some("up-to-date"), Some(0)) => Reason::UpToDate,
        (Some("up-to-date"), Some(-1)) => Reason::DowngradeRefused,
        _ => Reason::ManifestMalformed,
    };
    out.set_reason(reason);
    out
}

// ---------------------------------------------------------------------------------------------- status

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackupEntry {
    pub name: String,
    pub from_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateStatus {
    pub demo: bool,
    pub installed: Option<String>,
    pub key_fingerprint: Option<String>,
    pub network_checks: bool,
    pub last_check: Option<String>,
    pub last_status: Option<String>,
    /// Newest first, as `usage_update.py` lists them.
    pub backups: Vec<BackupEntry>,
    pub rollback_available: bool,
    pub rollback_target: Option<String>,
    /// Shown only. Never run by the window.
    pub rollback_command: &'static str,
}

fn status_word(value: Option<&Value>) -> Option<String> {
    let s = value?.as_str()?;
    let ok = !s.is_empty() && s.len() <= MAX_STATUS_WORD_LEN && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'-');
    ok.then(|| s.to_string())
}

fn all_digits(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit())
}

/// `<version>-YYYYmmdd-HHMMSS[-N]` → `<version>`.
fn backup_version(name: &str) -> Option<String> {
    let mut parts: Vec<&str> = name.rsplitn(4, '-').collect();
    // With a sequence suffix the last part is N; drop it when the two before it are the stamp.
    if parts.len() == 4 && all_digits(parts[1], BACKUP_TIME_DIGITS) && all_digits(parts[2], BACKUP_DATE_DIGITS) {
        if !parts[0].bytes().all(|b| b.is_ascii_digit()) || parts[0].is_empty() {
            return None;
        }
        let head = name.rsplit_once('-')?.0;
        return backup_version(head);
    }
    parts = name.rsplitn(3, '-').collect();
    if parts.len() != 3 || !all_digits(parts[0], BACKUP_TIME_DIGITS) || !all_digits(parts[1], BACKUP_DATE_DIGITS) {
        return None;
    }
    version_text(Some(&Value::String(parts[2].to_string())))
}

fn backup_entry(value: &Value) -> Option<BackupEntry> {
    let full = value.as_str()?;
    let name = full.rsplit(['/', '\\']).next()?;
    let ok = !name.is_empty()
        && name.len() <= MAX_BACKUP_NAME_LEN
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'));
    ok.then(|| BackupEntry { name: name.to_string(), from_version: backup_version(name) })
}

/// Whitelist `usage_update.py status --json`: the package path, version file path and manifest URL are dropped.
pub fn parse_update_status(value: &Value) -> Result<UpdateStatus, ShellError> {
    if value.get("ok").and_then(Value::as_bool) != Some(true) || value.get("action").and_then(Value::as_str) != Some("status") {
        return Err(ShellError::new(ShellErrorCode::SchemaMismatch));
    }
    let key_fingerprint = value
        .get("public_key")
        .and_then(Value::as_str)
        .filter(|k| is_lower_hex(k, SHA256_HEX_LEN))
        .map(|k| k[..KEY_FINGERPRINT_HEX_LEN].to_string());
    let update = value.get("update");
    let network_checks = update
        .and_then(|u| u.get("network_check").or_else(|| u.get("check")))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let state = value.get("state");
    let backups: Vec<BackupEntry> = value
        .get("backups")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(backup_entry).take(MAX_BACKUPS).collect())
        .unwrap_or_default();
    Ok(UpdateStatus {
        demo: false,
        installed: version_text(value.get("installed")),
        key_fingerprint,
        network_checks,
        last_check: clean_text(state.and_then(|s| s.get("last_check"))),
        last_status: status_word(state.and_then(|s| s.get("status"))),
        rollback_available: !backups.is_empty(),
        rollback_target: backups.first().and_then(|b| b.from_version.clone()),
        backups,
        rollback_command: ROLLBACK_COMMAND,
    })
}

/// Whitelist native `GET /v1/updater/status` from `fw-daemon`: drops `repo` and `release_url`,
/// never exposes local paths or secrets, and preserves fail-closed schema validation.
pub fn parse_daemon_update_status(value: &Value) -> Result<UpdateStatus, ShellError> {
    let obj = value.as_object().ok_or_else(|| ShellError::new(ShellErrorCode::InvalidJson))?;
    let enabled = obj.get("enabled").and_then(Value::as_bool).ok_or_else(|| ShellError::new(ShellErrorCode::SchemaMismatch))?;
    let removed = obj.get("removed").and_then(Value::as_bool).ok_or_else(|| ShellError::new(ShellErrorCode::SchemaMismatch))?;
    let installed = version_text(obj.get("current_version"));
    let last_status = if removed {
        Some("removed".to_string())
    } else {
        match obj.get("update_available").and_then(Value::as_bool) {
            Some(true) => Some("available".to_string()),
            Some(false) => Some("up-to-date".to_string()),
            None => None,
        }
    };
    let has_rollback_bin = obj
        .get("rollback_binary_sha256")
        .and_then(Value::as_str)
        .is_some_and(|s| is_lower_hex(s, SHA256_HEX_LEN));
    let has_rollback_sha = obj
        .get("rollback_sha")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty() && s.len() <= SHA256_HEX_LEN && s.bytes().all(|b| b.is_ascii_hexdigit()));
    Ok(UpdateStatus {
        demo: false,
        installed,
        key_fingerprint: None,
        network_checks: enabled && !removed,
        last_check: clean_text(obj.get("last_checked_at")),
        last_status,
        backups: Vec::new(),
        rollback_available: has_rollback_bin || has_rollback_sha,
        rollback_target: None,
        rollback_command: ROLLBACK_COMMAND,
    })
}

// ---------------------------------------------------------------------------------------------- commands

fn installed_key_hex(skill: &Path) -> Option<String> {
    fw_cli::license::installed_update_key(skill).ok().map(|key| key.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn update_status_in(skill: &Path) -> Result<UpdateStatus, ShellError> {
    if let Some(obj) = daemon_client::try_fetch_updater_status_in(skill)? {
        return parse_daemon_update_status(&Value::Object(obj));
    }
    let status = crate::native_json(vec!["update".into(), "--status".into(), "--skill-dir".into(),
                                         skill.as_os_str().into(), "--json".into()], UPDATE_LIMITS)?;
    let key = installed_key_hex(skill);
    let mut backups = Vec::new();
    if let Some(parent) = skill.parent() {
        let dir = parent.join("backups");
        if crate::is_dir_non_reparse(&dir) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                if crate::is_dir_non_reparse(&entry.path()) && std::fs::symlink_metadata(entry.path().join("backup.json")).is_ok_and(|m| crate::is_regular_non_reparse(&m)) {
                    if let Some(name) = entry.file_name().to_str().filter(|n| backup_version(n).is_some()) {
                        backups.push(name.to_owned());
                    }
                }
            }
        }
    }
    backups.sort_unstable_by(|a,b| b.cmp(a));
    parse_update_status(&serde_json::json!({
        "ok": status["ok"], "action": status["action"], "installed": status["installed"],
        "update": {"network_check": status["checks_enabled"]}, "public_key": key, "backups": backups,
        "state": {"status": status["last_status"], "last_check": status["last_check"]}
    }))
}

pub fn check_manifest_in(skill: &Path, source: &str, channel: &str, airgap: bool) -> Result<UpdateCheck, ShellError> {
    let Some(key) = installed_key_hex(skill) else {
        if !CHANNELS.contains(&channel) {
            return Ok(UpdateCheck::empty(Reason::ChannelInvalid, DEFAULT_CHANNEL, airgap));
        }
        if let Err(reason) = classify_source(source, airgap).and_then(|p| check_file(&p, airgap)) {
            return Ok(UpdateCheck::empty(reason, channel, airgap));
        }
        return Ok(UpdateCheck::empty(Reason::KeyUnavailable, channel, airgap));
    };
    check_manifest_with_key(skill, source, channel, airgap, &key)
}

fn check_manifest_with_key(skill: &Path, source: &str, channel: &str, airgap: bool, key: &str) -> Result<UpdateCheck, ShellError> {
    if !CHANNELS.contains(&channel) {
        return Ok(UpdateCheck::empty(Reason::ChannelInvalid, DEFAULT_CHANNEL, airgap));
    }
    let path = match classify_source(source, airgap).and_then(|p| check_file(&p, airgap)) {
        Ok(p) => p,
        Err(reason) => return Ok(UpdateCheck::empty(reason, channel, airgap)),
    };
    let installed = update_status_in(skill)?.installed;
    // The CLI refuses device paths. A canonical local Windows drive uses a verbatim prefix.
    #[cfg(windows)]
    let path = match path.components().next() {
        Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::VerbatimDisk(_)) =>
            PathBuf::from(path.to_str().and_then(|s| s.strip_prefix(VERBATIM_PREFIX))
                .ok_or_else(|| ShellError::new(ShellErrorCode::CommandFailed))?),
        _ => path,
    };
    let mut args = vec!["update".into(), "--verify-manifest".into(), path.into_os_string(),
                        "--pubkey".into(), key.into(), "--json".into()];
    if let Some(version) = &installed {
        args.extend(["--installed".into(), version.into()]);
    }
    let mut checked = crate::native_json(args, UPDATE_LIMITS)?;
    if checked["ok"] != true {
        let reason = match checked["error"]["code"].as_str() {
            Some("downgrade") => Reason::DowngradeRefused,
            Some("signature_invalid") => Reason::SignatureInvalid,
            Some("key_invalid" | "file_missing") => Reason::KeyUnavailable,
            _ => Reason::ManifestMalformed,
        };
        return Ok(UpdateCheck::empty(reason, channel, airgap));
    }
    checked["verified"] = true.into();
    checked["latest_cmp"] = if checked["status"] == "available" { 1.into() } else { 0.into() };
    Ok(evaluate(&checked, channel, airgap))
}

async fn off_thread<T: Send + 'static>(work: impl FnOnce() -> Result<T, ShellError> + Send + 'static) -> Result<T, ShellError> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|_| ShellError::new(ShellErrorCode::Internal))?
}

#[tauri::command]
pub async fn get_update_status() -> Result<UpdateStatus, ShellError> {
    off_thread(|| update_status_in(&skill_dir(&process_env)?)).await
}

#[tauri::command]
pub async fn check_update_manifest(path: String, channel: String, airgap: bool) -> Result<UpdateCheck, ShellError> {
    off_thread(move || check_manifest_in(&skill_dir(&process_env)?, &path, &channel, airgap)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("fw-updates-test-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn verified(overrides: Value) -> Value {
        let mut base = json!({
            "verified": true, "installed": "0.1.0", "latest": "0.2.0", "min_supported": "0.1.0",
            "published": "2026-12-01T00:00:00Z", "notes": "Faster   meters.\nNew panel.",
            "channel": null, "required": null, "rollback_sha": null,
            "artifact": {"kind": "patch", "file": "patch-0.1.0-to-0.2.0.zip", "sha256": SHA, "size": 2048},
            "status": "available", "latest_cmp": 1
        });
        for (k, v) in overrides.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    }

    // ---- lexical path rules

    #[test]
    fn urls_are_refused_in_both_modes() {
        for url in ["https://example.invalid/manifest.json", concat!("http://", "10.0.0.1/m.json"), "file:///C:/m.json", "ftp://h/m.json", "file:C:/m.json"] {
            assert_eq!(classify_source(url, true), Err(Reason::UrlRefusedAirgap), "{url}");
            assert_eq!(classify_source(url, false), Err(Reason::UrlNotSupported), "{url}");
        }
    }

    #[test]
    fn unc_paths_are_refused_only_in_airgap_mode() {
        for unc in [r"\\server\share\manifest.json", "//server/share/manifest.json", r"\/server/share/manifest.json"] {
            assert_eq!(classify_source(unc, true), Err(Reason::UncRefusedAirgap), "{unc}");
        }
        #[cfg(windows)]
        assert!(classify_source(r"\\server\share\manifest.json", false).is_ok());
    }

    #[test]
    fn device_and_verbatim_paths_are_always_refused() {
        for p in [r"\\?\C:\m.json", r"\\.\pipe\m.json", r"\\?\UNC\server\share\m.json", "//?/C:/m.json"] {
            assert_eq!(classify_source(p, true), Err(Reason::DevicePathRefused), "{p}");
            assert_eq!(classify_source(p, false), Err(Reason::DevicePathRefused), "{p}");
        }
    }

    #[test]
    fn malformed_sources_are_refused() {
        assert_eq!(classify_source("", true), Err(Reason::PathInvalid));
        assert_eq!(classify_source("   ", true), Err(Reason::PathInvalid));
        assert_eq!(classify_source("C:\\a\u{0}b.json", true), Err(Reason::PathInvalid));
        assert_eq!(classify_source(&format!("C:\\{}.json", "a".repeat(MAX_SOURCE_CHARS)), true), Err(Reason::PathInvalid));
        assert_eq!(classify_source("manifest.json", true), Err(Reason::PathNotAbsolute));
        assert_eq!(classify_source("..\\manifest.json", true), Err(Reason::PathNotAbsolute));
        #[cfg(windows)]
        {
            assert_eq!(classify_source("C:manifest.json", true), Err(Reason::PathNotAbsolute));
            assert_eq!(classify_source(r"C:\releases\manifest.zip", true), Err(Reason::NotJsonFile));
            assert_eq!(classify_source(r"  C:\releases\MANIFEST.JSON  ", true), Ok(PathBuf::from(r"C:\releases\MANIFEST.JSON")));
        }
        #[cfg(unix)]
        {
            assert_eq!(classify_source("/releases/manifest.zip", true), Err(Reason::NotJsonFile));
            assert_eq!(classify_source("/releases/manifest.json", true), Ok(PathBuf::from("/releases/manifest.json")));
        }
    }

    // ---- filesystem rules

    #[test]
    fn file_rules_reject_missing_dirs_links_and_oversize() {
        let dir = temp_dir("files");
        assert_eq!(check_file(&dir.join("missing.json"), true), Err(Reason::FileMissing));
        let as_dir = dir.join("folder.json");
        std::fs::create_dir(&as_dir).unwrap();
        assert_eq!(check_file(&as_dir, true), Err(Reason::NotRegularFile));
        let big = dir.join("big.json");
        std::fs::write(&big, vec![b' '; (MAX_MANIFEST_BYTES + 1) as usize]).unwrap();
        assert_eq!(check_file(&big, true), Err(Reason::TooLarge));
        let good = dir.join("manifest.json");
        std::fs::write(&good, b"{}").unwrap();
        assert_eq!(check_file(&good, true).unwrap(), std::fs::canonicalize(&good).unwrap());
        #[cfg(windows)]
        {
            let link = dir.join("junction.json");
            let status = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&as_dir).status().unwrap();
            assert!(status.success());
            assert_eq!(check_file(&link, true), Err(Reason::NotRegularFile));
            std::fs::remove_dir(&link).unwrap();
        }
        #[cfg(unix)]
        {
            let link = dir.join("link.json");
            std::os::unix::fs::symlink(&good, &link).unwrap();
            assert_eq!(check_file(&link, true), Err(Reason::NotRegularFile));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // ---- evaluation

    #[test]
    fn newer_signed_release_is_an_update_with_command_only() {
        let c = evaluate(&verified(json!({})), "stable", true);
        assert_eq!((c.verdict, c.reason), (Verdict::Update, Reason::UpdateAvailable));
        assert!(c.signature_verified && !c.demo && c.airgap);
        assert_eq!(c.update_command, Some(UPDATE_COMMAND));
        assert_eq!(c.channel.as_deref(), Some(DEFAULT_CHANNEL));
        assert_eq!(c.notes_summary.as_deref(), Some("Faster   meters. New panel."));
        let a = c.artifact.unwrap();
        assert_eq!((a.kind, a.file.as_str(), a.sha256.as_str(), a.size), (ArtifactKind::Patch, "patch-0.1.0-to-0.2.0.zip", SHA, 2048));
        assert!(!c.required && c.rollback_sha.is_none());
    }

    #[test]
    fn required_flag_and_rollback_sha_are_carried() {
        let git = "0123456789abcdef0123456789abcdef01234567";
        let c = evaluate(&verified(json!({"required": true, "rollback_sha": git, "channel": "beta"})), "beta", false);
        assert_eq!(c.verdict, Verdict::Update);
        assert!(c.required);
        assert_eq!(c.rollback_sha.as_deref(), Some(git));
        let c = evaluate(&verified(json!({"rollback_sha": SHA})), "stable", true);
        assert_eq!(c.rollback_sha.as_deref(), Some(SHA));
    }

    #[test]
    fn same_and_older_releases_stay_and_never_downgrade() {
        let c = evaluate(&verified(json!({"latest": "0.1.0", "status": "up-to-date", "latest_cmp": 0})), "stable", true);
        assert_eq!((c.verdict, c.reason, c.update_command), (Verdict::Stay, Reason::UpToDate, None));
        let c = evaluate(&verified(json!({"latest": "0.0.9", "status": "up-to-date", "latest_cmp": -1})), "stable", true);
        assert_eq!((c.verdict, c.reason, c.update_command), (Verdict::Stay, Reason::DowngradeRefused, None));
    }

    #[test]
    fn trust_failures_warn_and_carry_no_manifest_fields() {
        for code in ["signature_invalid", "key_unavailable", "manifest_malformed", "manifest_unreadable", "anything"] {
            let c = evaluate(&json!({"verified": false, "reason": code, "installed": "0.1.0", "latest": "9.9.9"}), "stable", true);
            assert_eq!(c.verdict, Verdict::Warn, "{code}");
            assert!(!c.signature_verified && c.latest.is_none() && c.artifact.is_none() && c.update_command.is_none());
            assert_eq!(c.installed.as_deref(), Some("0.1.0"));
        }
        assert_eq!(evaluate(&json!({"verified": false, "reason": "signature_invalid"}), "stable", true).reason, Reason::SignatureInvalid);
        assert_eq!(evaluate(&json!({}), "stable", true).reason, Reason::ManifestUnreadable);
        assert_eq!(evaluate(&json!({"verified": "true"}), "stable", true).verdict, Verdict::Warn);
    }

    #[test]
    fn channel_mismatch_unsupported_and_unknown_install_warn() {
        let c = evaluate(&verified(json!({"channel": "beta"})), "stable", true);
        assert_eq!((c.verdict, c.reason), (Verdict::Warn, Reason::ChannelMismatch));
        assert_eq!(c.channel.as_deref(), Some("beta"));
        let c = evaluate(&verified(json!({"status": "unsupported", "min_supported": "0.5.0"})), "stable", true);
        assert_eq!((c.verdict, c.reason), (Verdict::Warn, Reason::UnsupportedReinstall));
        let c = evaluate(&verified(json!({"installed": null, "status": null, "latest_cmp": null})), "stable", true);
        assert_eq!((c.verdict, c.reason), (Verdict::Warn, Reason::InstalledUnknown));
    }

    #[test]
    fn malformed_extension_fields_warn_instead_of_defaulting() {
        for bad in [
            json!({"channel": "nightly"}),
            json!({"channel": {"invalid": true}}),
            json!({"required": "yes"}),
            json!({"required": {"invalid": true}}),
            json!({"rollback_sha": "ABC"}),
            json!({"rollback_sha": SHA.to_uppercase()}),
            json!({"published": 7}),
            json!({"latest": "not a version"}),
            json!({"artifact": {"kind": "full", "file": "../x.zip", "sha256": SHA, "size": 1}}),
            json!({"artifact": {"kind": "full", "file": "x.zip", "sha256": "abc", "size": 1}}),
            json!({"artifact": {"kind": "full", "file": "x.zip", "sha256": SHA, "size": -1}}),
            json!({"artifact": {"kind": "delta", "file": "x.zip", "sha256": SHA, "size": 1}}),
            json!({"status": "available", "latest_cmp": 0}),
            json!({"status": "mystery"}),
        ] {
            let c = evaluate(&verified(bad.clone()), "stable", true);
            assert_eq!((c.verdict, c.reason), (Verdict::Warn, Reason::ManifestMalformed), "{bad}");
            assert!(c.update_command.is_none());
        }
    }

    #[test]
    fn notes_are_redacted_and_bounded() {
        let c = evaluate(&verified(json!({"notes": format!("see C:\\Users\\example\\secret.txt {}", "x".repeat(500))})), "stable", true);
        let notes = c.notes_summary.unwrap();
        assert!(!notes.contains("example"));
        assert!(notes.chars().count() <= crate::contract::MAX_TEXT_CHARS + 1);
    }

    #[test]
    fn invalid_selected_channel_is_refused_before_any_read() {
        let c = check_manifest_in(Path::new("does-not-matter"), r"C:\m.json", "nightly", true).unwrap();
        assert_eq!((c.verdict, c.reason, c.selected_channel.as_str()), (Verdict::Refused, Reason::ChannelInvalid, DEFAULT_CHANNEL));
        let c = check_manifest_in(Path::new("does-not-matter"), "https://x.invalid/m.json", "stable", true).unwrap();
        assert_eq!((c.verdict, c.reason), (Verdict::Refused, Reason::UrlRefusedAirgap));
    }

    // ---- status

    #[test]
    fn status_is_whitelisted_and_lists_rollback_targets() {
        let raw = json!({
            "ok": true, "action": "status", "package": "C:\\Users\\example\\pkg", "installed": "0.2.0",
            "version_file": "C:\\Users\\example\\pkg\\VERSION", "public_key": "bba2bc9150f5100e4c7a8935935e77fccbc3c90ec4ee585a8b4056d5d89c2300",
            "update": {"check": false, "network_check": false, "manifest_url": "https://secret.invalid/m.json"},
            "state": {"last_check": "2026-12-01T00:00:00Z", "status": "up-to-date", "manifest_url": "https://secret.invalid"},
            "backups": ["C:\\Users\\example\\pkg\\backups\\0.1.0-20261201-120000-2", "/home/example/backups/0.1.0-rc.1-20261101-090000", "weird name"]
        });
        let s = parse_update_status(&raw).unwrap();
        assert_eq!(s.installed.as_deref(), Some("0.2.0"));
        assert_eq!(s.key_fingerprint.as_deref(), Some("bba2bc9150f5100e"));
        assert!(!s.network_checks && s.rollback_available && !s.demo);
        assert_eq!(s.last_status.as_deref(), Some("up-to-date"));
        assert_eq!(s.backups.len(), 2);
        assert_eq!(s.backups[0], BackupEntry { name: "0.1.0-20261201-120000-2".into(), from_version: Some("0.1.0".into()) });
        assert_eq!(s.backups[1].from_version.as_deref(), Some("0.1.0-rc.1"));
        assert_eq!(s.rollback_target.as_deref(), Some("0.1.0"));
        assert_eq!(s.rollback_command, ROLLBACK_COMMAND);
        let text = serde_json::to_string(&s).unwrap();
        assert!(!text.contains("example") && !text.contains("secret") && !text.contains("home"));
    }

    #[test]
    fn status_rejects_failures_and_handles_no_backups() {
        assert_eq!(parse_update_status(&json!({"ok": false, "action": "status"})).unwrap_err().code, ShellErrorCode::SchemaMismatch);
        assert_eq!(parse_update_status(&json!({"ok": true, "action": "check"})).unwrap_err().code, ShellErrorCode::SchemaMismatch);
        let s = parse_update_status(&json!({"ok": true, "action": "status", "installed": null, "public_key": "unreadable (x)"})).unwrap();
        assert!(s.installed.is_none() && s.key_fingerprint.is_none() && !s.rollback_available && s.rollback_target.is_none());
        let many: Vec<String> = (0..40).map(|i| format!("0.1.{i}-20261201-120000")).collect();
        let s = parse_update_status(&json!({"ok": true, "action": "status", "backups": many})).unwrap();
        assert_eq!(s.backups.len(), MAX_BACKUPS);
    }

    #[test]
    fn backup_names_parse_versions_strictly() {
        assert_eq!(backup_version("0.1.0-20261201-120000").as_deref(), Some("0.1.0"));
        assert_eq!(backup_version("0.1.0-20261201-120000-3").as_deref(), Some("0.1.0"));
        assert_eq!(backup_version("1.0.0-beta.2-20261201-120000").as_deref(), Some("1.0.0-beta.2"));
        assert_eq!(backup_version("settled"), None);
        assert_eq!(backup_version("0.1.0-2026120-120000"), None);
        assert_eq!(backup_version("x-20261201-120000"), None);
    }

    #[test]
    fn fresh_install_verifies_against_the_packaged_key() {
        let dir = temp_dir("fresh-update-key");
        let manifest = dir.join("release.json");
        let doc = serde_json::json!({"schema":1,"latest":"1.0.0","full":{"file":"fw.zip","size":10,"sha256":"b".repeat(64)},"signature":"00".repeat(64)});
        std::fs::write(&manifest, doc.to_string()).unwrap();
        let status = update_status_in(&dir).unwrap();
        assert_eq!(status.key_fingerprint.as_deref(), Some("bba2bc9150f5100e"));
        assert_eq!(check_manifest_in(&dir, manifest.to_str().unwrap(), "stable", true).unwrap().reason, Reason::SignatureInvalid);
        std::fs::write(dir.join("update_key.pub"), b"broken").unwrap();
        assert_eq!(check_manifest_in(&dir, manifest.to_str().unwrap(), "stable", true).unwrap().reason, Reason::KeyUnavailable);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn native_bundle_evaluates_and_verifies_without_on_disk_key() {
        let eval = evaluate(&json!({
            "verified": true,
            "manifest_kind": "native",
            "installed": "0.1.0",
            "latest": "0.2.0",
            "from_version": "0.1.0",
            "status": "available",
            "latest_cmp": 1,
        }), "stable", true);
        assert_eq!((eval.verdict, eval.reason), (Verdict::Update, Reason::UpdateAvailable));
        assert!(eval.signature_verified);
        assert_eq!(eval.latest.as_deref(), Some("0.2.0"));
        assert_eq!(eval.min_supported.as_deref(), Some("0.1.0"));

        // End-to-end signed native bundle with no update_key.pub in the skill dir.
        let py = python(&process_env);
        if run_json(&py, &[OsString::from("-c"), OsString::from("print(1)")], UPDATE_LIMITS).is_err() {
            return;
        }
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let scripts = repo.join("tools");
        let dir = temp_dir("native-bundle-fresh");
        let skill = dir.join("skill");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("VERSION"), b"0.1.0\n").unwrap();
        assert!(!skill.join("update_key.pub").exists());
        assert!(installed_key_hex(&skill).is_some());

        let manifest = dir.join("native.json");
        let target = format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS);
        let sign_native = r#"
import json, sys
scripts, out_path, target = sys.argv[1:4]
sys.path.insert(0, scripts)
import release_manifest as U
seed = bytes(range(32))
m = {
    'schema': 1, 'product': 'fleet-watch', 'version': '0.2.0', 'from_version': '0.1.0',
    'target': target, 'sha256': 'b' * 64, 'from_sha256': 'a' * 64, 'size': 1024,
}
m['signature'] = U.ED.to_hex(U.ED.sign(seed, U.manifest_signing_bytes(m)))
with open(out_path, 'w') as f:
    json.dump(m, f)
print(json.dumps({'pubkey': U.ED.to_hex(U.ED.public_key(seed))}))
"#;
        let mut args: Vec<OsString> = PYTHON_FLAGS.iter().map(OsString::from).collect();
        args.extend(["-c".into(), sign_native.into(), scripts.into_os_string(), manifest.clone().into_os_string(), target.into()]);
        let signed = run_json(&py, &args, UPDATE_LIMITS).unwrap();
        let pubkey = signed["pubkey"].as_str().unwrap();

        let checked = check_manifest_with_key(&skill, manifest.to_str().unwrap(), "stable", true, pubkey).unwrap();
        assert_eq!((checked.verdict, checked.reason), (Verdict::Update, Reason::UpdateAvailable));
        assert!(checked.signature_verified);
        assert_eq!(checked.installed.as_deref(), Some("0.1.0"));
        assert_eq!(checked.latest.as_deref(), Some("0.2.0"));
        assert_eq!(checked.min_supported.as_deref(), Some("0.1.0"));
        assert!(!skill.join("update_key.pub").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    // ---- end to end with the packaged verifier (skipped without Python)

    const SIGN_PY: &str = r#"
import json, os, sys
scripts, root, skill = sys.argv[1:4]
sys.path.insert(0, scripts)
import release_manifest as U
seed = bytes(range(32))
with open(os.path.join(skill, 'update_key.pub'), 'w') as f:
    f.write(U.ED.to_hex(U.ED.public_key(seed)) + '\n')
H = 'b' * 64
def write(name, extra, sign=True, tamper=False):
    m = {'schema': 1, 'latest': '0.2.0', 'published': '2026-12-01', 'notes': 'Signed test release', 'min_supported': '0.1.0',
         'full': {'file': 'claude-usage-watch-0.2.0.zip', 'sha256': H, 'size': 10},
         'patches': [{'from': '0.1.0', 'to': '0.2.0', 'file': 'patch-0.1.0-to-0.2.0.zip', 'sha256': H, 'size': 5}]}
    m.update(extra)
    if sign:
        m['signature'] = U.ED.to_hex(U.ED.sign(seed, U.manifest_signing_bytes(m)))
    if tamper:
        m['latest'] = '9.9.9'
    with open(os.path.join(root, name), 'w') as f:
        json.dump(m, f)
write('update.json', {'required': True, 'rollback_sha': '0123456789abcdef0123456789abcdef01234567'})
write('stay.json', {'latest': '0.1.0', 'patches': []})
write('older.json', {'latest': '0.0.9', 'min_supported': '0.0.1', 'patches': []})
write('beta.json', {'channel': 'beta'})
write('tampered.json', {}, tamper=True)
write('unsigned.json', {}, sign=False)
write('badshape.json', {'schema': 2})
print('{}')
"#;

    #[test]
    fn packaged_verifier_end_to_end() {
        let py = python(&process_env);
        if run_json(&py, &[OsString::from("-c"), OsString::from("print(1)")], UPDATE_LIMITS).is_err() {
            return;
        }
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let scripts = repo.join("tools");
        let dir = temp_dir("e2e");
        let skill = dir.join("skills").join("usage-ledger");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("VERSION"), b"0.1.0\n").unwrap();
        let manifests = dir.join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        let mut args: Vec<OsString> = PYTHON_FLAGS.iter().map(OsString::from).collect();
        args.extend(["-c".into(), SIGN_PY.into(), scripts.clone().into_os_string(), manifests.clone().into_os_string(), skill.clone().into_os_string()]);
        run_json(&py, &args, UPDATE_LIMITS).unwrap();

        let check = |name: &str, channel: &str| check_manifest_in(&skill, &manifests.join(name).to_string_lossy(), channel, true).unwrap();
        let c = check("update.json", "stable");
        assert_eq!((c.verdict, c.reason), (Verdict::Update, Reason::UpdateAvailable));
        assert!(c.signature_verified && c.required);
        assert_eq!(c.installed.as_deref(), Some("0.1.0"));
        assert_eq!(c.rollback_sha.as_deref(), Some("0123456789abcdef0123456789abcdef01234567"));
        assert_eq!(c.artifact.as_ref().unwrap().kind, ArtifactKind::Patch);
        assert_eq!(c.notes_summary.as_deref(), Some("Signed test release"));
        assert_eq!(check("stay.json", "stable").reason, Reason::UpToDate);
        assert_eq!(check("older.json", "stable").reason, Reason::DowngradeRefused);
        assert_eq!(check("beta.json", "stable").reason, Reason::ChannelMismatch);
        assert_eq!(check("beta.json", "beta").reason, Reason::UpdateAvailable);
        assert_eq!(check("tampered.json", "stable").reason, Reason::SignatureInvalid);
        assert_eq!(check("unsigned.json", "stable").reason, Reason::SignatureInvalid);
        assert_eq!(check("badshape.json", "stable").reason, Reason::ManifestMalformed);
        assert_eq!(check("missing.json", "stable").reason, Reason::FileMissing);

        // Status: no backups yet, then one retained backup.
        let s = update_status_in(&skill).unwrap();
        assert_eq!(s.installed.as_deref(), Some("0.1.0"));
        assert!(s.key_fingerprint.is_some() && !s.rollback_available);
        let backup = dir.join("skills").join("backups").join("0.0.9-20261201-120000");
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::write(backup.join("backup.json"), br#"{"from": "0.0.9", "to": "0.1.0", "created": "2026-12-01T12:00:00Z"}"#).unwrap();
        let s = update_status_in(&skill).unwrap();
        assert!(s.rollback_available);
        assert_eq!(s.rollback_target.as_deref(), Some("0.0.9"));

        // A missing updater is a version mismatch, not a demo fallback.
        assert!(update_status_in(&dir).unwrap().installed.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn update_status_uses_native_daemon_route_without_python_and_drops_urls() {
        let token = "0123456789abcdef0123456789abcdef01234567";
        let body = json!({
            "schema_version": 1,
            "enabled": true,
            "removed": false,
            "repo": "AriJaeKim/fleet-watch",
            "current_version": "0.3.0",
            "latest_version": "0.4.0",
            "last_checked_at": "2026-12-10T09:00:00Z",
            "rollback_sha": "0123456789abcdef0123456789abcdef01234567",
            "update_available": true,
            "release_url": "https://github.com/secret/repo/releases/tag/v0.4.0"
        })
        .to_string();
        let reply: &'static str = Box::leak(
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                .into_boxed_str(),
        );
        let (port, handle) = crate::daemon_client::test_support::serve_once(reply);
        let skill = temp_dir("native-updater");
        std::fs::create_dir_all(skill.join(crate::daemon_client::DAEMON_DIR)).unwrap();
        let rec = json!({"port": 1, "token": token, "instance": "t", "http_port": port});
        std::fs::write(
            skill.join(crate::daemon_client::DAEMON_DIR).join(crate::daemon_client::LOCAL_API_FILE),
            serde_json::to_vec(&rec).unwrap(),
        )
        .unwrap();

        // No scripts/usage_update.py exists; must succeed purely via GET /v1/updater/status.
        let status = update_status_in(&skill).unwrap();
        let req = handle.join().unwrap();
        assert!(req.starts_with("GET /v1/updater/status HTTP/1.1"));
        assert_eq!(status.installed.as_deref(), Some("0.3.0"));
        assert!(status.network_checks);
        assert_eq!(status.last_status.as_deref(), Some("available"));
        assert!(status.rollback_available);
        assert_eq!(status.rollback_command, ROLLBACK_COMMAND);
        let wire = serde_json::to_string(&status).unwrap();
        assert!(!wire.contains("github.com") && !wire.contains("secret"));

        std::fs::remove_dir_all(&skill).unwrap();
    }
}
