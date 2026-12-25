//! Start the local daemon from the window. `fw-daemon --start` owns the real work (service registration, the
//! already-running case and the heartbeat wait); this only finds the installed binary and runs it once at a time.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, TryLockError};
use std::time::Duration;

use serde::Serialize;

use crate::contract::{ShellError, ShellErrorCode};
use crate::is_regular_non_reparse;
use crate::runner::{home_dir, process_env, run_json, Limits};

const BINARY: &str = if cfg!(windows) { "fw-daemon.exe" } else { "fw-daemon" };
/// The installers' override and default folder (`install.ps1`, `install.sh`).
const INSTALL_DIR_ENV: &str = "ORBIS_INSTALL_DIR";
const DEFAULT_INSTALL_SUBDIR: [&str; 2] = [".fleet-watch", "bin"];
/// `--start` itself waits 5 s for a heartbeat.
const START_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_START_STDOUT_BYTES: usize = 64 * 1024;

static STARTING: Mutex<()> = Mutex::new(());

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct DaemonStart {
    /// `ready`, `already_running`, `pending_heartbeat`, or `in_flight` when another call is still starting it.
    pub outcome: &'static str,
}

/// Look beside this program, then where the installer puts it. PATH is not searched.
fn daemon_binary(beside: Option<&Path>, env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let installed = env(INSTALL_DIR_ENV)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir(env).map(|home| DEFAULT_INSTALL_SUBDIR.iter().fold(home, |dir, part| dir.join(part))));
    beside
        .map(Path::to_path_buf)
        .into_iter()
        .chain(installed)
        .map(|dir| dir.join(BINARY))
        .find(|path| std::fs::symlink_metadata(path).is_ok_and(|meta| is_regular_non_reparse(&meta)))
}

fn start_once(
    lock: &Mutex<()>,
    run: impl FnOnce() -> Result<serde_json::Value, ShellError>,
) -> Result<DaemonStart, ShellError> {
    let _starting = match lock.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return Ok(DaemonStart { outcome: "in_flight" }),
    };
    let reply = run()?;
    let outcome = match reply.get("outcome").and_then(serde_json::Value::as_str) {
        Some("ready") => "ready",
        Some("already_running") => "already_running",
        Some("pending_heartbeat") => "pending_heartbeat",
        _ => return Err(ShellError::new(ShellErrorCode::SchemaMismatch)),
    };
    Ok(DaemonStart { outcome })
}

fn start_installed() -> Result<DaemonStart, ShellError> {
    start_once(&STARTING, || {
        let own = std::env::current_exe().ok();
        let binary = daemon_binary(own.as_deref().and_then(Path::parent), &process_env)
            .ok_or_else(|| ShellError::new(ShellErrorCode::CommandUnavailable))?;
        let limits = Limits { timeout: START_TIMEOUT, max_stdout_bytes: MAX_START_STDOUT_BYTES };
        run_json(&binary.into_os_string(), &[OsString::from("--start")], limits)
    })
}

#[tauri::command]
pub async fn start_local_daemon() -> Result<DaemonStart, ShellError> {
    tauri::async_runtime::spawn_blocking(start_installed)
        .await
        .map_err(|_| ShellError::new(ShellErrorCode::Internal))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_second_start_while_one_runs_does_not_launch_again() {
        let lock = Mutex::new(());
        let outer = start_once(&lock, || {
            let inner = start_once(&lock, || panic!("a second launch must not happen"))?;
            assert_eq!(inner.outcome, "in_flight");
            Ok(json!({"outcome": "ready"}))
        });
        assert_eq!(outer.unwrap().outcome, "ready");
        // The lock is free again afterwards.
        let again = start_once(&lock, || Ok(json!({"outcome": "already_running"})));
        assert_eq!(again.unwrap().outcome, "already_running");
    }

    #[test]
    fn an_unknown_reply_is_an_error() {
        let lock = Mutex::new(());
        let reply = start_once(&lock, || Ok(json!({"outcome": "failed"})));
        assert_eq!(reply.unwrap_err().code, ShellErrorCode::SchemaMismatch);
    }

    #[test]
    fn the_binary_is_found_beside_the_app_or_in_the_install_folder_only() {
        let root = std::env::temp_dir().join(format!("fw-daemon-start-{}", std::process::id()));
        let (beside, installed) = (root.join("app"), root.join("bin"));
        std::fs::create_dir_all(&beside).unwrap();
        std::fs::create_dir_all(&installed).unwrap();
        let folder = installed.clone().into_os_string();
        let env = move |key: &str| (key == INSTALL_DIR_ENV).then(|| folder.clone());
        assert_eq!(daemon_binary(Some(&beside), &env), None);
        std::fs::write(installed.join(BINARY), b"x").unwrap();
        assert_eq!(daemon_binary(Some(&beside), &env), Some(installed.join(BINARY)));
        std::fs::write(beside.join(BINARY), b"x").unwrap();
        assert_eq!(daemon_binary(Some(&beside), &env), Some(beside.join(BINARY)));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
