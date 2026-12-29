//! Fleet Watch desktop shell: typed Tauri commands over the headless Fleet Watch JSON contracts.

#![forbid(unsafe_code)]

pub mod contract;
pub mod crash_report;
pub mod daemon_client;
pub mod daemon_start;
pub mod daemon_state;
pub mod deep_link;
pub mod human_ipc;
pub mod license_diag;
pub mod lifecycle_ipc;
pub mod mailbox_ipc;
pub mod panel_ipc;
pub mod providers;
pub mod release_ipc;
pub mod runner;
pub mod single_instance;
pub mod updates;
pub mod window_shell;

use std::ffi::OsString;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use contract::{DashboardSnapshot, DiagnosticsExport, LicenseStatus, ProviderConfig, ShellError, ShellErrorCode};
use providers::{PacingMode, ProviderRegistryEnvelopeV1, ProvidersPacingView};
use runner::{process_env, skill_dir};

pub(crate) fn is_regular_non_reparse(meta: &Metadata) -> bool {
    let ft = meta.file_type();
    if ft.is_symlink() || !ft.is_file() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    true
}

pub(crate) fn is_dir_non_reparse(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    let ft = meta.file_type();
    if ft.is_symlink() || !ft.is_dir() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    true
}

pub(crate) fn open_no_follow(path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        const NOFOLLOW_FLAGS: i32 = 0x0100 | 0x0004; // O_NOFOLLOW | O_NONBLOCK
        #[cfg(all(
            any(target_os = "linux", target_os = "android"),
            any(target_arch = "arm", target_arch = "aarch64", target_arch = "powerpc", target_arch = "powerpc64")
        ))]
        const NOFOLLOW_FLAGS: i32 = 0o100000 | 0o4000; // O_NOFOLLOW | O_NONBLOCK
        #[cfg(all(
            any(target_os = "linux", target_os = "android"),
            any(target_arch = "mips", target_arch = "mips64")
        ))]
        const NOFOLLOW_FLAGS: i32 = 0x20000 | 0x0080; // O_NOFOLLOW | O_NONBLOCK
        #[cfg(all(
            any(target_os = "linux", target_os = "android"),
            any(target_arch = "sparc", target_arch = "sparc64")
        ))]
        const NOFOLLOW_FLAGS: i32 = 0x20000 | 0x4000; // O_NOFOLLOW | O_NONBLOCK
        #[cfg(all(
            any(target_os = "linux", target_os = "android"),
            not(any(
                target_arch = "arm",
                target_arch = "aarch64",
                target_arch = "powerpc",
                target_arch = "powerpc64",
                target_arch = "mips",
                target_arch = "mips64",
                target_arch = "sparc",
                target_arch = "sparc64"
            ))
        ))]
        const NOFOLLOW_FLAGS: i32 = 0o400000 | 0o4000; // O_NOFOLLOW | O_NONBLOCK
        opts.custom_flags(NOFOLLOW_FLAGS);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(path)
}

/// config.json bytes from the skill folder: Ok(None) when there is none, bounded in size; opens atomically
/// without following symlinks/reparse points and validates the opened handle's metadata.
pub fn read_config_bytes(skill: &Path) -> Result<Option<Vec<u8>>, ShellError> {
    if !is_dir_non_reparse(skill) {
        return Err(ShellError::new(ShellErrorCode::ConfigUnreadable));
    }
    let path = skill.join(runner::CONFIG_FILE);
    let file = match open_no_follow(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return if is_dir_non_reparse(skill) {
                Ok(None)
            } else {
                Err(ShellError::new(ShellErrorCode::ConfigUnreadable))
            };
        }
        Err(_) => return Err(ShellError::new(ShellErrorCode::ConfigUnreadable)),
    };
    let meta = file.metadata().map_err(|_| ShellError::new(ShellErrorCode::ConfigUnreadable))?;
    if !is_regular_non_reparse(&meta) || meta.len() > runner::MAX_CONFIG_BYTES {
        return Err(ShellError::new(ShellErrorCode::ConfigUnreadable));
    }
    let mut bytes = Vec::new();
    file.take(runner::MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ShellError::new(ShellErrorCode::ConfigUnreadable))?;
    if bytes.len() as u64 > runner::MAX_CONFIG_BYTES {
        return Err(ShellError::new(ShellErrorCode::ConfigUnreadable));
    }
    const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";
    if bytes.starts_with(UTF8_BOM) {
        bytes.drain(..UTF8_BOM.len());
    }
    Ok(Some(bytes))
}

/// config.json from the skill folder as a JSON object (`read_config_bytes` rules); Ok(None) when there is none.
pub fn read_config(skill: &Path) -> Result<Option<serde_json::Value>, ShellError> {
    let Some(bytes) = read_config_bytes(skill)? else {
        return Ok(None);
    };
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| ShellError::new(ShellErrorCode::ConfigUnreadable))?;
    if !value.is_object() {
        return Err(ShellError::new(ShellErrorCode::ConfigUnreadable));
    }
    Ok(Some(value))
}

/// Use the bundled executable as a bounded worker. It shares the CLI implementation
/// and ships inside the desktop package on each platform.
fn native_json(args: Vec<OsString>, limits: runner::Limits) -> Result<serde_json::Value, ShellError> {
    #[cfg(not(test))]
    {
        let program = std::env::current_exe().map_err(|_| ShellError::new(ShellErrorCode::CommandFailed))?;
        let mut worker_args = vec![OsString::from("--fw-local-query")];
        worker_args.extend(args);
        runner::run_json(&program.into_os_string(), &worker_args, limits)
    }
    #[cfg(test)]
    {
        // Unit tests run inside the Rust test harness, which owns its command line.
        let result = fw_cli::run_os_args(std::iter::once(OsString::from("fleet-watch")).chain(args));
        if result.stdout.len() > limits.max_stdout_bytes {
            return Err(ShellError::new(ShellErrorCode::OutputTooLarge));
        }
        serde_json::from_str(&result.stdout).map_err(|_| ShellError::new(ShellErrorCode::InvalidJson))
    }
}

pub fn dashboard_snapshot_in(skill: &Path) -> Result<DashboardSnapshot, ShellError> {
    if let Some(obj) = daemon_client::try_fetch_dashboard_snapshot_in(skill)? {
        return contract::parse_daemon_dashboard_snapshot(&serde_json::Value::Object(obj));
    }
    let args = vec!["status".into(), "--json".into(), "--skill-dir".into(), skill.to_path_buf().into_os_string()];
    contract::parse_dashboard(&native_json(args, runner::STATUS_LIMITS)?)
}

pub fn dashboard_snapshot() -> Result<DashboardSnapshot, ShellError> {
    let skill = skill_dir(&process_env)?;
    dashboard_snapshot_in(&skill)
}

pub fn provider_config() -> Result<ProviderConfig, ShellError> {
    let skill = skill_dir(&process_env)?;
    let config = read_config(&skill)?;
    Ok(contract::parse_provider_config(config.as_ref(), &|k| process_env(k).is_some_and(|v| !v.is_empty())))
}

/// Whether an environment variable holds a non-blank value. Only the answer leaves this function.
fn env_is_set(key: &str) -> bool {
    process_env(key).is_some_and(|v| !v.to_string_lossy().trim().is_empty())
}

/// The provider registry (schema v1) of a skill folder, validated with the registry's strict loader rules.
pub fn provider_registry_in(
    skill: &Path,
    env_is_set: &dyn Fn(&str) -> bool,
) -> Result<ProviderRegistryEnvelopeV1, ShellError> {
    match read_config_bytes(skill)? {
        None => Ok(ProviderRegistryEnvelopeV1::missing()),
        Some(bytes) => {
            let config = providers::parse_strict_config(&bytes)?;
            Ok(providers::validate_providers(&config, env_is_set, Some(providers::SOURCE_PRESENT)))
        }
    }
}

pub fn provider_registry() -> Result<ProviderRegistryEnvelopeV1, ShellError> {
    let skill = skill_dir(&process_env)?;
    provider_registry_in(&skill, &env_is_set)
}

/// Per-provider pacing modes plus whether they are the daemon's effective modes. When the daemon cannot be read the
/// modes come from `config.json` and `verified` is false: a persisted `hold` toggle may still be enforced, so the
/// window must not present these as authoritative.
pub struct PersistedModes {
    pub modes: std::collections::BTreeMap<String, PacingMode>,
    pub verified: bool,
}

/// The daemon's effective modes when it answers (verified), else `config.json` marked unverified.
pub fn persisted_pacing_modes_in(skill: &Path) -> Result<PersistedModes, ShellError> {
    match daemon_client::with_local_api_in(skill, daemon_state::effective_modes) {
        Ok(modes) => Ok(PersistedModes { modes, verified: true }),
        Err(_) => {
            let modes = read_config(skill)?.map(|c| providers::modes_from_config(&c)).unwrap_or_default();
            Ok(PersistedModes { modes, verified: false })
        }
    }
}

fn pacing_view_in(skill: &Path, env_is_set: &dyn Fn(&str) -> bool) -> Result<ProvidersPacingView, ShellError> {
    let registry = provider_registry_in(skill, env_is_set)?;
    let persisted = persisted_pacing_modes_in(skill)?;
    let mut view = providers::pacing_view(registry, &persisted.modes);
    view.effective_verified = persisted.verified;
    Ok(view)
}

fn pacing_view_now() -> Result<ProvidersPacingView, ShellError> {
    pacing_view_in(&skill_dir(&process_env)?, &env_is_set)
}

pub fn license_status_in(skill: &Path) -> Result<LicenseStatus, ShellError> {
    let config = read_config(skill)?;
    let enforced = contract::license_enforced(config.as_ref());
    if let Some(obj) = daemon_client::try_fetch_license_in(skill)? {
        let (status, _, _) = contract::parse_daemon_license(&serde_json::Value::Object(obj), enforced)?;
        return Ok(status);
    }
    if !enforced {
        return contract::parse_license(&serde_json::json!({
            "enforced": false, "mode": "unrestricted", "reason": "enforcement_disabled"
        }));
    }
    license_diag::forced_check(skill, &skill.join(runner::LICENSE_FILE))
}

pub fn license_status() -> Result<LicenseStatus, ShellError> {
    let skill = skill_dir(&process_env)?;
    license_status_in(&skill)
}

/// Prefix of every exported bundle's file name.
const EXPORT_PREFIX: &str = "fleet-watch-diagnostics-";
/// Suffix for the private staging directory beside a reserved output.
const EXPORT_STAGING_SUFFIX: &str = ".staging.tmp";
const DOWNLOADS: &str = "Downloads";
const HOME_LABEL: &str = "Home folder";
/// Maximum suffix attempts for a same-second export collision.
const MAX_EXPORT_COLLISIONS: u32 = 1000;
/// Maximum decoded diagnostics zip size accepted from native `POST /v1/diagnostics/export` (1 MiB).
const MAX_DIAGNOSTICS_ZIP_BYTES: usize = 1024 * 1024;

fn staging_export_path(output: &Path) -> PathBuf {
    let mut s = output.as_os_str().to_os_string();
    s.push(EXPORT_STAGING_SUFFIX);
    PathBuf::from(s)
}

fn remove_regular_file_if_present(path: &Path) {
    if std::fs::symlink_metadata(path).is_ok_and(|m| is_regular_non_reparse(&m)) {
        let _ = std::fs::remove_file(path);
    }
}

/// The export folder and its display label: ~/Downloads when it exists, else the home folder.
pub(crate) fn export_folder() -> Result<(PathBuf, &'static str), ShellError> {
    let home = runner::home_dir(&process_env).ok_or_else(|| ShellError::new(ShellErrorCode::ExportFailed))?;
    let downloads = home.join(DOWNLOADS);
    Ok(if downloads.is_dir() { (downloads, DOWNLOADS) } else { (home, HOME_LABEL) })
}

/// Atomically reserve a collision-safe zip destination with `create_new`, skipping any candidate
/// whose deterministic staging file already exists.
fn reserve_export_file(folder: &Path, stamp: u64) -> Result<(PathBuf, String), ShellError> {
    for attempt in 0..MAX_EXPORT_COLLISIONS {
        let file_name = if attempt == 0 {
            format!("{EXPORT_PREFIX}{stamp}.zip")
        } else {
            format!("{EXPORT_PREFIX}{stamp}-{attempt}.zip")
        };
        let path = folder.join(&file_name);
        if std::fs::symlink_metadata(staging_export_path(&path)).is_ok() {
            continue;
        }
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.write(true).create_new(true).open(&path) {
            Ok(file) => {
                drop(file);
                return Ok((path, file_name));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(ShellError::new(ShellErrorCode::ExportFailed)),
        }
    }
    Err(ShellError::new(ShellErrorCode::ExportFailed))
}

fn export_diagnostics_with_limits(
    skill: &Path,
    folder: &Path,
    label: &'static str,
    limits: runner::Limits,
) -> Result<DiagnosticsExport, ShellError> {
    export_diagnostics_raw(skill, folder, label, limits).map(|(export, _, _)| export)
}

/// Run the exporter (preferring native `POST /v1/diagnostics/export` over loopback `fw-daemon`) and keep,
/// beside the parsed result, the written zip's path and the exporter's raw JSON (for `license_diag`'s
/// SHA-256 check and redaction readout). Neither ever reaches the window.
pub(crate) fn export_diagnostics_raw(
    skill: &Path,
    folder: &Path,
    label: &'static str,
    limits: runner::Limits,
) -> Result<(DiagnosticsExport, PathBuf, serde_json::Value), ShellError> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (output, file_name) = reserve_export_file(folder, stamp)?;
    match daemon_client::try_post_diagnostics_export_in(skill) {
        Ok(Some(mut obj)) => {
            let native_result = (|| -> Result<(DiagnosticsExport, PathBuf, serde_json::Value), ShellError> {
                if obj.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
                    return Err(ShellError::new(ShellErrorCode::ExportFailed));
                }
                let encoded = obj
                    .remove("zip_base64")
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .ok_or_else(|| ShellError::new(ShellErrorCode::InvalidJson))?;
                let zip_bytes = license_diag::base64_decode(&encoded)
                    .ok_or_else(|| ShellError::new(ShellErrorCode::InvalidJson))?;
                let declared_len = obj
                    .get("zip_bytes")
                    .and_then(serde_json::Value::as_u64)
                    .ok_or_else(|| ShellError::new(ShellErrorCode::InvalidJson))?;
                if zip_bytes.len() > MAX_DIAGNOSTICS_ZIP_BYTES || zip_bytes.len() as u64 != declared_len {
                    return Err(ShellError::new(ShellErrorCode::ExportFailed));
                }
                let write_res = OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&output)
                    .and_then(|mut f| {
                        f.write_all(&zip_bytes)?;
                        f.sync_all()
                    });
                if write_res.is_err() {
                    return Err(ShellError::new(ShellErrorCode::ExportFailed));
                }
                let value = serde_json::Value::Object(obj);
                let export = contract::parse_diagnostics(&value, &file_name, label)?;
                Ok((export, output.clone(), value))
            })();
            if native_result.is_err() {
                remove_regular_file_if_present(&output);
            }
            return native_result;
        }
        Err(err) => {
            remove_regular_file_if_present(&output);
            return Err(err);
        }
        Ok(None) => {}
    }

    // Keep the worker's atomic-write scratch files together so a timeout can clean them up.
    let staging = staging_export_path(&output);
    let directory = &mut std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(directory, 0o700);
    if directory.create(&staging).is_err() {
        remove_regular_file_if_present(&output);
        return Err(ShellError::new(ShellErrorCode::ExportFailed));
    }
    let bundle = staging.join("bundle.zip");
    let args = vec![
        "diagnostics".into(), "--skill-dir".into(), skill.as_os_str().to_owned(),
        "--export".into(), bundle.as_os_str().to_owned(), "--json".into(),
    ];
    let result = native_json(args, limits)
        .map_err(|e| match e.code {
            ShellErrorCode::CommandFailed => ShellError::new(ShellErrorCode::ExportFailed),
            _ => e,
        })
        .and_then(|value| {
            let export = contract::parse_diagnostics(&value, &file_name, label)?;
            std::fs::rename(&bundle, &output).map_err(|_| ShellError::new(ShellErrorCode::ExportFailed))?;
            Ok((export, output.clone(), value))
        });
    let _ = std::fs::remove_dir_all(&staging);
    if result.is_err() {
        remove_regular_file_if_present(&output);
    }
    result
}

pub fn export_diagnostics_in(skill: &Path, folder: &Path, label: &'static str) -> Result<DiagnosticsExport, ShellError> {
    export_diagnostics_with_limits(skill, folder, label, runner::EXPORT_LIMITS)
}

pub fn export_diagnostics() -> Result<DiagnosticsExport, ShellError> {
    let skill = skill_dir(&process_env)?;
    let (folder, label) = export_folder()?;
    export_diagnostics_in(&skill, &folder, label)
}

/// Run blocking work off the window's thread.
async fn blocking<T: Send + 'static>(work: fn() -> Result<T, ShellError>) -> Result<T, ShellError> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|_| ShellError::new(ShellErrorCode::Internal))?
}

#[tauri::command]
async fn get_dashboard_snapshot() -> Result<DashboardSnapshot, ShellError> {
    blocking(dashboard_snapshot).await
}

/// Opt-in live source: live fw-daemon JSON over loopback HTTP when `local-api.json` is present and valid, else the
/// file snapshot with the fallback reason. `get_dashboard_snapshot` stays the default and is unchanged.
#[tauri::command]
async fn get_daemon_live_view() -> Result<daemon_client::DaemonLiveView, ShellError> {
    blocking(daemon_client::live_view).await
}

pub(crate) async fn blocking_daemon<T: Send + 'static>(
    work: impl FnOnce(&daemon_client::LocalApi) -> Result<T, daemon_client::DaemonClientError> + Send + 'static,
) -> Result<T, daemon_client::DaemonClientError> {
    tauri::async_runtime::spawn_blocking(move || daemon_client::with_local_api(work))
        .await
        .map_err(|_| daemon_client::DaemonClientError::new(daemon_client::DaemonErrorCode::Unconfigured))?
}

#[tauri::command]
async fn daemon_schedule(request: daemon_client::ScheduleRequest) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::schedule_request(api, request)).await
}

#[tauri::command]
async fn daemon_panel_request(request: panel_ipc::PanelRequest) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| panel_ipc::daemon_request(api, request)).await
}

#[tauri::command]
async fn daemon_list_threads() -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(daemon_client::list_threads).await
}

#[tauri::command]
async fn daemon_list_thread_summaries(
    cursor: Option<String>,
) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::list_thread_summaries(api, cursor.as_deref())).await
}

#[tauri::command]
async fn daemon_create_thread(payload: serde_json::Value) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::create_thread(api, &payload)).await
}

#[tauri::command]
async fn daemon_get_thread(id: String) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::get_thread(api, &id)).await
}

#[tauri::command]
async fn daemon_change_thread(
    id: String,
    change: ThreadChange,
) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| match change {
        ThreadChange::Update { patch } => daemon_client::change_thread(api, &id, Some(&patch)),
        ThreadChange::Delete => daemon_client::change_thread(api, &id, None),
    }).await
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum ThreadChange {
    Update { patch: serde_json::Value },
    Delete,
}

#[tauri::command]
async fn daemon_get_thread_page(id: String, cursor: Option<String>) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::get_thread_page(api, &id, cursor.as_deref())).await
}

#[tauri::command]
async fn daemon_append_thread_message(
    id: String,
    payload: serde_json::Value,
) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::append_thread_message(api, &id, &payload)).await
}

#[tauri::command]
async fn daemon_list_delegates() -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(daemon_client::list_delegates).await
}

#[tauri::command]
async fn daemon_list_delegate_directory(limit: u16) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::list_delegate_directory(api, limit)).await
}

#[tauri::command]
async fn daemon_create_delegate(payload: serde_json::Value) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::create_delegate(api, &payload)).await
}

#[tauri::command]
async fn daemon_get_delegate(id: String) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::get_delegate(api, &id)).await
}

#[tauri::command]
async fn daemon_cancel_delegate(
    id: String,
    reason: Option<String>,
) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::cancel_delegate(api, &id, reason.as_deref())).await
}

#[tauri::command]
async fn daemon_upload_attachment(
    data_url: String,
    name: Option<String>,
) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| {
        daemon_client::media::upload_attachment(api, &data_url, name.as_deref())
    })
    .await
}

#[tauri::command]
async fn daemon_read_image(
    kind: String,
    value: String,
) -> Result<String, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::media::read_image(api, &kind, &value)).await
}

#[tauri::command]
async fn daemon_steer_thread(
    thread_id: String,
    message: String,
    request_id: String,
    expected_request_id: Option<String>,
) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| {
        daemon_client::steer::steer_thread(
            api,
            &thread_id,
            &message,
            &request_id,
            expected_request_id.as_deref(),
        )
    })
    .await
}

#[tauri::command]
async fn daemon_web_prompt(payload: serde_json::Value) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::post_web_prompt(api, &payload)).await
}

#[tauri::command]
async fn daemon_harness_prompt(payload: serde_json::Value) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::post_harness_prompt(api, &payload)).await
}

#[tauri::command]
async fn daemon_poll_events(
    events: tauri::State<'_, daemon_client::EventStream>,
    stream_id: Option<String>,
    last_event_id: Option<String>,
    max_events: Option<usize>,
    timeout_ms: Option<u64>,
) -> Result<daemon_client::SsePollResult, daemon_client::DaemonClientError> {
    let events = events.inner().clone();
    blocking_daemon(move |api| match stream_id {
        Some(id) => events.poll(id, api, last_event_id.as_deref(), max_events, timeout_ms),
        None => daemon_client::poll_events(api, last_event_id.as_deref(), max_events, timeout_ms),
    }).await
}

#[tauri::command]
async fn daemon_close_events(
    events: tauri::State<'_, daemon_client::EventStream>,
    stream_id: String,
) -> Result<(), daemon_client::DaemonClientError> {
    let events = events.inner().clone();
    tauri::async_runtime::spawn_blocking(move || events.close(&stream_id))
        .await
        .map_err(|_| daemon_client::DaemonClientError::new(daemon_client::DaemonErrorCode::Unconfigured))
}

#[tauri::command]
async fn daemon_get_toggles() -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(daemon_client::get_toggles).await
}

#[tauri::command]
async fn daemon_patch_toggles(
    payload: serde_json::Value,
) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::patch_toggles(api, &payload)).await
}

#[tauri::command]
async fn daemon_get_fleet_peers() -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(daemon_client::get_fleet_peers).await
}

#[tauri::command]
async fn daemon_get_peers() -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(daemon_client::get_peers).await
}

#[tauri::command]
async fn daemon_change_peer_config(
    payload: serde_json::Value,
) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_client::change_peer_config(api, &payload)).await
}

#[tauri::command]
async fn get_provider_config() -> Result<ProviderConfig, ShellError> {
    blocking(provider_config).await
}

#[tauri::command]
async fn get_providers_pacing() -> Result<ProvidersPacingView, ShellError> {
    blocking(pacing_view_now).await
}

/// Persisted: the mode is written through the daemon (`POST /v1/providers/pacing-mode`, the same route Web uses), and
/// a refusal or an unreachable daemon is returned to the window instead of being kept as a window-local preview.
#[tauri::command]
async fn set_provider_pacing_mode(
    provider_id: String,
    mode: PacingMode,
) -> Result<ProvidersPacingView, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_state::set_pacing_mode(api, &provider_id, mode)).await?;
    Ok(blocking(pacing_view_now).await?)
}

#[tauri::command]
async fn daemon_list_projects() -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(daemon_state::list_projects).await
}

#[tauri::command]
async fn daemon_save_project(payload: serde_json::Value) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_state::save_project(api, &payload)).await
}

#[tauri::command]
async fn daemon_list_custom_providers() -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(daemon_state::list_custom_providers).await
}

#[tauri::command]
async fn daemon_save_custom_provider(
    payload: serde_json::Value,
) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_state::save_custom_provider(api, &payload)).await
}

#[tauri::command]
async fn daemon_get_balance() -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(daemon_state::get_balance).await
}

#[tauri::command]
async fn daemon_put_balance_policy(
    payload: serde_json::Value,
) -> Result<serde_json::Value, daemon_client::DaemonClientError> {
    blocking_daemon(move |api| daemon_state::put_balance_policy(api, &payload)).await
}

#[tauri::command]
async fn get_license_status() -> Result<LicenseStatus, ShellError> {
    blocking(license_status).await
}

#[tauri::command]
async fn export_diagnostics_bundle() -> Result<DiagnosticsExport, ShellError> {
    blocking(export_diagnostics).await
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    crash_report::install();
    let startup_view = deep_link::from_args(std::env::args_os().skip(1));
    let context = tauri::generate_context!();
    let local_data = runner::process_env("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join(&context.config().identifier));
    let Some(instance) = single_instance::claim(local_data.as_deref(), startup_view) else {
        return;
    };
    tauri::Builder::default()
        .manage(daemon_client::EventStream::default())
        .manage(human_ipc::OwnerJar::default())
        .manage(window_shell::ShellState::new(startup_view))
        .setup(move |app| {
            window_shell::setup(app, instance);
            Ok(())
        })
        .on_window_event(|window, event| {
            human_ipc::on_window_event(window, event);
            window_shell::on_window_event(window, event);
        })
        .invoke_handler(tauri::generate_handler![
            get_dashboard_snapshot,
            get_daemon_live_view,
            daemon_schedule,
            daemon_panel_request,
            daemon_list_threads,
            daemon_list_thread_summaries,
            daemon_create_thread,
            daemon_get_thread,
            daemon_change_thread,
            daemon_get_thread_page,
            daemon_append_thread_message,
            daemon_list_delegates,
            daemon_list_delegate_directory,
            daemon_create_delegate,
            daemon_get_delegate,
            daemon_cancel_delegate,
            daemon_harness_prompt,
            daemon_steer_thread,
            daemon_web_prompt,
            daemon_upload_attachment,
            daemon_read_image,
            daemon_poll_events,
            daemon_close_events,
            daemon_get_toggles,
            daemon_patch_toggles,
            daemon_get_fleet_peers,
            daemon_get_peers,
            daemon_change_peer_config,
            get_provider_config,
            get_providers_pacing,
            set_provider_pacing_mode,
            daemon_list_projects,
            daemon_save_project,
            daemon_list_custom_providers,
            daemon_save_custom_provider,
            daemon_get_balance,
            daemon_put_balance_policy,
            get_license_status,
            export_diagnostics_bundle,
            license_diag::get_license_details, license_diag::verify_license_token,
            license_diag::activate_license_token, license_diag::export_diagnostics_report,
            release_ipc::get_daemon_license_status, release_ipc::import_license_json,
            release_ipc::get_token_economics, release_ipc::get_orbis_snapshot,
            updates::get_update_status, updates::check_update_manifest,
            lifecycle_ipc::daemon_get_thread_profile,
            lifecycle_ipc::daemon_patch_thread_profile,
            lifecycle_ipc::daemon_get_thread_health, lifecycle_ipc::daemon_get_thread_bookmark,
            lifecycle_ipc::daemon_save_thread_bookmark,
            lifecycle_ipc::daemon_clear_thread,
            lifecycle_ipc::daemon_restore_thread_bookmark,
            lifecycle_ipc::daemon_evaluate_thread_lifecycle,
            mailbox_ipc::daemon_list_messages, mailbox_ipc::daemon_send_message, mailbox_ipc::daemon_ack_message,
            mailbox_ipc::daemon_list_t3_threads, mailbox_ipc::daemon_get_t3_thread,
            human_ipc::owner_login, human_ipc::owner_logout, human_ipc::owner_list_approvals,
            human_ipc::owner_respond_approval, human_ipc::owner_check_approval,
            human_ipc::owner_list_secrets, human_ipc::owner_submit_secret, human_ipc::owner_cancel_secret,
            daemon_start::start_local_daemon,
            window_shell::take_deep_link
        ])
        .build(context)
        .expect("the Fleet Watch window could not start")
        .run(window_shell::on_run_event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_test_dir(tag: &str) -> PathBuf {
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("fw-desktop-test-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pacing_view_marks_config_fallback_unverified_when_the_daemon_read_fails() {
        let dir = temp_test_dir("pacing-unverified");
        let cfg = r#"{"providers": {"openrouter": {"auth_mode": "api_key", "protocol": "openai",
            "base_url": "https://openrouter.ai/api/v1", "api_key_env": "FW_TEST_OR_KEY"}},
            "provider_pacing_modes": {"openrouter": "burn"}}"#;
        std::fs::write(dir.join(runner::CONFIG_FILE), cfg).unwrap();
        // No daemon record at all: config is the fallback, and it is flagged instead of passing as authoritative.
        let view = pacing_view_in(&dir, &|_| true).unwrap();
        assert!(!view.effective_verified);
        assert_eq!(view.pacing[0].mode, PacingMode::Burn);
        // A daemon record pointing at a dead port is the same failure.
        write_local_api(&dir, daemon_client::test_support::unused_port(), "SECRETtokenVALUE0123456789abcdefghijklmnop");
        assert!(!pacing_view_in(&dir, &|_| true).unwrap().effective_verified);
        // When the daemon answers, its effective mode (hold wins over config burn) is shown and verified.
        let body = r#"{"schema_version":1,"status":{"provider_pacing_modes":{"openrouter":"hold"}}}"#;
        let (port, handle) = daemon_client::test_support::serve_once(http_reply("200 OK", body));
        write_local_api(&dir, port, "SECRETtokenVALUE0123456789abcdefghijklmnop");
        let view = pacing_view_in(&dir, &|_| true).unwrap();
        handle.join().unwrap();
        assert!(view.effective_verified);
        assert_eq!(view.pacing[0].mode, PacingMode::Hold);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn provider_registry_reads_strictly() {
        let dir = temp_test_dir("registry");
        let missing = provider_registry_in(&dir, &|_| false).unwrap();
        assert!(missing.ok && missing.providers.is_empty());
        assert_eq!(missing.source.as_deref(), Some(providers::SOURCE_MISSING));

        let cfg = r#"{"providers": {"openrouter": {"auth_mode": "api_key", "protocol": "openai",
            "base_url": "https://openrouter.ai/api/v1", "api_key_env": "FW_TEST_OR_KEY"}}}"#;
        std::fs::write(dir.join(runner::CONFIG_FILE), cfg).unwrap();
        let env = provider_registry_in(&dir, &|k| k == "FW_TEST_OR_KEY").unwrap();
        assert!(env.ok);
        assert_eq!(env.source.as_deref(), Some(providers::SOURCE_PRESENT));
        assert!(env.providers["openrouter"].api_key_present);

        let invalid = r#"{"providers": {"openrouter": {"auth_mode": "api_key", "protocol": "openai", "api_key": "x"}}}"#;
        std::fs::write(dir.join(runner::CONFIG_FILE), invalid).unwrap();
        let blocked = provider_registry_in(&dir, &|_| true).unwrap();
        assert!(!blocked.ok && blocked.providers.is_empty());
        assert!(blocked.errors.iter().any(|e| e.code == "forbidden_secret_field"));

        std::fs::write(dir.join(runner::CONFIG_FILE), r#"{"providers": {}, "providers": {}}"#).unwrap();
        assert_eq!(provider_registry_in(&dir, &|_| false).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        // The legacy reader keeps its lenient last-key-wins parse for other settings.
        assert!(read_config(&dir).unwrap().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_reader_bounds_and_errors() {
        let dir = temp_test_dir("cfg");
        assert_eq!(read_config(&dir).unwrap(), None);
        std::fs::write(dir.join(runner::CONFIG_FILE), b"{\"meters\": []}").unwrap();
        assert!(read_config(&dir).unwrap().is_some());
        std::fs::write(dir.join(runner::CONFIG_FILE), b"[]").unwrap();
        assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        std::fs::write(dir.join(runner::CONFIG_FILE), b"{not json").unwrap();
        assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        std::fs::write(dir.join(runner::CONFIG_FILE), vec![b' '; (runner::MAX_CONFIG_BYTES + 2) as usize]).unwrap();
        assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn config_reader_bom_handling() {
        let dir = temp_test_dir("cfg-bom");
        let cfg_path = dir.join(runner::CONFIG_FILE);

        // Single leading UTF-8 BOM is accepted by both read_config and strict registry loading.
        std::fs::write(&cfg_path, b"\xEF\xBB\xBF{\"providers\": {}}").unwrap();
        assert!(read_config(&dir).unwrap().is_some());
        let bytes = read_config_bytes(&dir).unwrap().unwrap();
        assert!(providers::parse_strict_config(&bytes).is_ok());
        assert!(provider_registry_in(&dir, &|_| false).unwrap().ok);

        // Duplicate keys with a single leading BOM are still rejected by strict parsing.
        std::fs::write(&cfg_path, b"\xEF\xBB\xBF{\"providers\": {}, \"providers\": {}}").unwrap();
        assert_eq!(
            provider_registry_in(&dir, &|_| false).unwrap_err().code,
            ShellErrorCode::ConfigUnreadable
        );

        // Double leading UTF-8 BOM is rejected by both readers.
        std::fs::write(&cfg_path, b"\xEF\xBB\xBF\xEF\xBB\xBF{\"providers\": {}}").unwrap();
        assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        assert_eq!(
            provider_registry_in(&dir, &|_| false).unwrap_err().code,
            ShellErrorCode::ConfigUnreadable
        );

        // Leading BOM counts toward runner::MAX_CONFIG_BYTES.
        let mut oversized = b"\xEF\xBB\xBF{}".to_vec();
        oversized.resize((runner::MAX_CONFIG_BYTES + 1) as usize, b' ');
        std::fs::write(&cfg_path, &oversized).unwrap();
        assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn config_reader_rejects_non_regular_and_links() {
        let dir = temp_test_dir("cfg-links");
        let cfg_path = dir.join(runner::CONFIG_FILE);

        // Directory at config.json must be rejected before opening.
        std::fs::create_dir(&cfg_path).unwrap();
        assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        std::fs::remove_dir(&cfg_path).unwrap();

        // Symlink / Windows directory junction at config.json must be rejected (both live and dangling).
        let target = dir.join("outside_target");
        #[cfg(windows)]
        {
            std::fs::create_dir(&target).unwrap();
            let status = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(&cfg_path)
                .arg(&target)
                .status()
                .unwrap();
            assert!(status.success(), "expected Windows junction creation to succeed");
            assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
            // Dangling junction must also be rejected (never treated as Ok(None)).
            std::fs::remove_dir(&target).unwrap();
            assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
            // Remove junction itself with remove_dir (never recursively through a junction).
            std::fs::remove_dir(&cfg_path).unwrap();

            // Junction at the skill directory itself must fail closed even when config.json is absent.
            let real_skill = dir.join("real_skill");
            let linked_skill = dir.join("linked_skill");
            std::fs::create_dir(&real_skill).unwrap();
            let j_status = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(&linked_skill)
                .arg(&real_skill)
                .status()
                .unwrap();
            assert!(j_status.success(), "expected Windows junction creation for skill dir");
            assert_eq!(read_config(&linked_skill).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
            assert_eq!(license_status_in(&linked_skill).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
            std::fs::remove_dir(&linked_skill).unwrap();
        }
        #[cfg(unix)]
        {
            std::fs::write(&target, b"{\"license\": {\"enforce\": false}}").unwrap();
            std::os::unix::fs::symlink(&target, &cfg_path).unwrap();
            assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
            // Dangling symlink must also be rejected via O_NOFOLLOW (never treated as Ok(None)).
            std::fs::remove_file(&target).unwrap();
            assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
            std::fs::remove_file(&cfg_path).unwrap();

            let real_skill = dir.join("real_skill");
            let linked_skill = dir.join("linked_skill");
            std::fs::create_dir(&real_skill).unwrap();
            std::os::unix::fs::symlink(&real_skill, &linked_skill).unwrap();
            assert_eq!(read_config(&linked_skill).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
            assert_eq!(license_status_in(&linked_skill).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
            std::fs::remove_file(&linked_skill).unwrap();
        }

        // Missing skill directory must fail closed with ConfigUnreadable, not Ok(None).
        assert_eq!(read_config(&dir.join("does_not_exist")).unwrap_err().code, ShellErrorCode::ConfigUnreadable);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn license_status_fails_closed_on_corrupt_config() {
        let dir = temp_test_dir("license-corrupt");
        std::fs::write(dir.join(runner::CONFIG_FILE), b"{corrupt json").unwrap();
        let err = license_status_in(&dir).unwrap_err();
        assert_eq!(err.code, ShellErrorCode::ConfigUnreadable);

        // Non-object JSON must also fail closed rather than defaulting enforce=false.
        std::fs::write(dir.join(runner::CONFIG_FILE), b"null").unwrap();
        assert_eq!(license_status_in(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reserve_export_file_is_collision_safe() {
        let dir = temp_test_dir("export-reserve");
        let (p0, n0) = reserve_export_file(&dir, 1_700_000_000).unwrap();
        // Pre-existing staging file for -1 must cause reserve_export_file to skip to -2.
        let blocked_staging = staging_export_path(&dir.join("fleet-watch-diagnostics-1700000000-1.zip"));
        std::fs::write(&blocked_staging, b"stale").unwrap();
        let (p1, n1) = reserve_export_file(&dir, 1_700_000_000).unwrap();
        let (p2, n2) = reserve_export_file(&dir, 1_700_000_000).unwrap();
        assert_eq!(n0, "fleet-watch-diagnostics-1700000000.zip");
        assert_eq!(n1, "fleet-watch-diagnostics-1700000000-2.zip");
        assert_eq!(n2, "fleet-watch-diagnostics-1700000000-3.zip");
        assert!(p0.is_file() && p1.is_file() && p2.is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn export_diagnostics_works_in_installed_layout_and_cleans_up_on_error() {
        let dir = temp_test_dir("export-installed");
        let skill = dir.join("installed_skill");
        let out_dir = dir.join("downloads");
        std::fs::create_dir_all(skill.join("scripts")).unwrap();
        std::fs::create_dir_all(skill.join("daemon")).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();

        std::fs::write(skill.join("VERSION"), b"0.1.0").unwrap();
        std::fs::write(skill.join("config.json"), b"{\"meters\": [\"claude\"]}").unwrap();
        std::fs::write(skill.join("daemon").join("status.json"), b"{\"interval_s\": 120}").unwrap();

        let exported = export_diagnostics_in(&skill, &out_dir, DOWNLOADS).unwrap();
        assert_eq!(exported.folder_label, DOWNLOADS);
        assert!(exported.file_name.starts_with(EXPORT_PREFIX));
        assert!(exported.included_count >= 3);
        assert!(exported.zip_bytes > 0);
        assert!(out_dir.join(&exported.file_name).is_file());

        // Writing inside the skill fails after the desktop reserved and staged the export.
        let rejected = skill.join("exports");
        std::fs::create_dir(&rejected).unwrap();
        assert!(export_diagnostics_in(&skill, &rejected, DOWNLOADS).is_err());
        assert_eq!(std::fs::read_dir(rejected).unwrap().count(), 0);

        // Failed export must clean up its reserved placeholder file.
        let bad_skill = dir.join("missing_script_skill");
        let empty_out = dir.join("empty_downloads");
        std::fs::write(&bad_skill, b"not a directory").unwrap();
        std::fs::create_dir_all(&empty_out).unwrap();
        assert_eq!(export_diagnostics_in(&bad_skill, &empty_out, DOWNLOADS).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        assert_eq!(std::fs::read_dir(&empty_out).unwrap().count(), 0);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn write_local_api(skill: &Path, port: u16, token: &str) {
        std::fs::create_dir_all(skill.join(daemon_client::DAEMON_DIR)).unwrap();
        let rec = serde_json::json!({
            "port": 1,
            "token": token,
            "instance": "test",
            "http_port": port,
        });
        std::fs::write(
            skill.join(daemon_client::DAEMON_DIR).join(daemon_client::LOCAL_API_FILE),
            serde_json::to_vec(&rec).unwrap(),
        )
        .unwrap();
    }

    fn http_reply(status_line: &str, body: &str) -> &'static str {
        Box::leak(
            format!(
                "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        )
    }

    #[test]
    fn dashboard_snapshot_uses_native_daemon_route_without_python_and_redacts_secrets() {
        let token = "0123456789abcdef0123456789abcdef01234567";
        let fake_tok = concat!("sk", "_live_0123456789abcdef0123456789abcdef");
        let fake_path = format!(r"C:\Users\{}\secret.txt", "example");
        let body = serde_json::json!({
            "schema_version": 1,
            "captured_at": "2026-12-10T10:00:00Z",
            "status": {
                "snapshot_age_s": 12.5,
                "advice": format!("On pace near {fake_path} token {fake_tok}"),
                "meters": [{
                    "name": "Claude",
                    "source": "claude",
                    "five_hour": 18.0,
                    "week": 34.5,
                    "live": true
                }]
            },
            "pacing": {
                "level": "OK",
                "pace_line": "USAGE PACE weekly 34.5%",
                "weekly_pct": 34.5,
                "session_pct": 18.0
            },
            "providers": {}
        })
        .to_string();
        let (port, handle) = daemon_client::test_support::serve_once(http_reply("200 OK", &body));
        let skill = temp_test_dir("native-dashboard");
        write_local_api(&skill, port, token);

        // No scripts/usage_watch.py exists; must succeed purely via GET /v1/dashboard/snapshot.
        let snap = dashboard_snapshot_in(&skill).unwrap();
        let req = handle.join().unwrap();
        assert!(req.starts_with("GET /v1/dashboard/snapshot HTTP/1.1"));
        assert_eq!(snap.level.as_deref(), Some("OK"));
        assert_eq!(snap.weekly_pct, Some(34.5));
        assert_eq!(snap.session_pct, Some(18.0));
        assert_eq!(snap.meters.len(), 1);
        let advice = snap.advice.unwrap();
        assert!(!advice.contains("example") && !advice.contains("0123456789abcdef0123456789abcdef"));

        // Daemon 401 must fail closed (never fall back to Python).
        let (port_err, h_err) =
            daemon_client::test_support::serve_once(http_reply("401 Unauthorized", r#"{"error":"unauthorized"}"#));
        write_local_api(&skill, port_err, token);
        assert_eq!(dashboard_snapshot_in(&skill).unwrap_err().code, ShellErrorCode::CommandFailed);
        let _ = h_err.join();

        std::fs::remove_dir_all(&skill).unwrap();
    }

    #[test]
    fn license_status_uses_native_daemon_route_without_python() {
        let token = "0123456789abcdef0123456789abcdef01234567";
        let body = serde_json::json!({
            "schema_version": 1,
            "status": "valid",
            "valid": true,
            "edition": "pro",
            "seats": 3,
            "expiry": "2030-01-01T00:00:00Z",
            "perpetual_fallback": true
        })
        .to_string();
        let skill = temp_test_dir("native-license");
        std::fs::write(skill.join(runner::CONFIG_FILE), br#"{"license":{"enforce":true}}"#).unwrap();

        let (port, handle) = daemon_client::test_support::serve_once(http_reply("200 OK", &body));
        write_local_api(&skill, port, token);

        // No scripts/license_check.py exists; must succeed purely via GET /v1/license.
        let status = license_status_in(&skill).unwrap();
        let req = handle.join().unwrap();
        assert!(req.starts_with("GET /v1/license HTTP/1.1"));
        assert!(status.enforced);
        assert_eq!(status.mode, contract::LicenseMode::Licensed);
        assert_eq!(status.reason, "license_valid");

        std::fs::remove_dir_all(&skill).unwrap();
    }

    fn b64_encode(data: &[u8]) -> String {
        const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let b0 = u32::from(chunk[0]);
            let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
            let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
            out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
        }
        out
    }

    #[test]
    fn export_diagnostics_uses_native_daemon_route_without_python() {
        let token = "0123456789abcdef0123456789abcdef01234567";
        let zip_raw = b"PK\x03\x04native-diag-zip-bytes";
        let zip_b64 = b64_encode(zip_raw);
        let sha = license_diag::hex(&license_diag::sha256(zip_raw));
        let body = serde_json::json!({
            "schema_version": 1,
            "ok": true,
            "zip_bytes": zip_raw.len(),
            "sha256": sha,
            "zip_base64": zip_b64,
            "included_count": 2,
            "missing_count": 1,
            "skipped_count": 0,
            "entries": [
                {"archive_path": "files/config.json", "status": "included", "redacted": true, "original_bytes": 50, "included_bytes": 40},
                {"archive_path": "files/VERSION", "status": "included", "redacted": true, "original_bytes": 6, "included_bytes": 6},
                {"archive_path": "files/daemon/events.jsonl", "status": "missing"}
            ]
        })
        .to_string();

        let dir = temp_test_dir("native-export");
        let skill = dir.join("skill");
        let out_dir = dir.join("downloads");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();

        let (port, handle) = daemon_client::test_support::serve_once(http_reply("200 OK", &body));
        write_local_api(&skill, port, token);

        // No scripts/diagnostics_export.py exists; must succeed purely via POST /v1/diagnostics/export.
        let report = license_diag::diagnostics_report_with_limits(&skill, &out_dir, DOWNLOADS, runner::EXPORT_LIMITS)
            .unwrap();
        let req = handle.join().unwrap();
        assert!(req.starts_with("POST /v1/diagnostics/export HTTP/1.1"));
        assert!(report.sha256_verified);
        assert_eq!(report.sha256, sha);
        assert_eq!(report.export.included_count, 2);
        assert_eq!(report.export.missing_count, 1);
        assert_eq!(report.redaction.redacted_files, 2);
        assert_eq!(std::fs::read(out_dir.join(&report.export.file_name)).unwrap(), zip_raw);

        // Mismatched zip_bytes must fail closed and clean up the reserved output file.
        let bad_body = serde_json::json!({
            "schema_version": 1,
            "ok": true,
            "zip_bytes": 9999,
            "sha256": sha,
            "zip_base64": zip_b64,
            "included_count": 1,
            "missing_count": 0,
            "skipped_count": 0
        })
        .to_string();
        let out_err = dir.join("downloads_err");
        std::fs::create_dir_all(&out_err).unwrap();
        let (port_bad, h_bad) = daemon_client::test_support::serve_once(http_reply("200 OK", &bad_body));
        write_local_api(&skill, port_bad, token);
        assert_eq!(
            export_diagnostics_in(&skill, &out_err, DOWNLOADS).unwrap_err().code,
            ShellErrorCode::ExportFailed
        );
        let _ = h_bad.join();
        assert_eq!(std::fs::read_dir(&out_err).unwrap().count(), 0);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
