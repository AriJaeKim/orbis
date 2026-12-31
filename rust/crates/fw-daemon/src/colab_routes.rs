//! Colab GPU runtime control routes for `fw-daemon`.
//!
//! Pure-std + existing workspace crates (`serde`, `serde_json`, `fw-core`),
//! with `#![forbid(unsafe_code)]` and zero new dependencies.
//!
//! Routes wired in [`crate::http`]:
//! - `GET /v1/colab/status`
//! - `POST /v1/colab/start`
//! - `POST /v1/colab/stop`
//! - `PATCH /v1/colab/settings`
//! - `POST /v1/colab/clear-lock` (see [`crate::colab_clear_lock`])

#![forbid(unsafe_code)]

pub use crate::colab_clear_lock::ColabClearLockRequest;
use crate::storage::{
    is_reparse_or_symlink, read as storage_read, regular_exists_no_follow, verify_dir_no_reparse,
    verify_file_no_reparse, verify_parent_no_reparse,
};
use crate::toggles::{ProviderPacingPatch, TogglePatch, ToggleStore};
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime},
};

/// Shared interpretation of persisted settings for status, keep-warm and live.
pub(crate) fn colab_settings(state: &crate::toggles::ToggleState) -> (bool, f64) {
    let pacing = state.provider_pacing.get("colab");
    (
        pacing.is_some_and(|p| p.always_active),
        pacing
            .and_then(|p| p.daily_cu_cap)
            .unwrap_or(DEFAULT_COLAB_DAILY_CU_CAP),
    )
}

pub const COLAB_STATUS_PATH: &str = "/v1/colab/status";
pub const COLAB_PROBE_PATH: &str = "/v1/colab/probe";
pub const COLAB_START_PATH: &str = "/v1/colab/start";
pub const COLAB_STOP_PATH: &str = "/v1/colab/stop";
pub const COLAB_SETTINGS_PATH: &str = "/v1/colab/settings";
pub const COLAB_CLEAR_LOCK_PATH: &str = "/v1/colab/clear-lock";

/// Upper bound on request bodies for Colab control routes (8 KiB).
pub const MAX_COLAB_BODY_BYTES: usize = 8 * 1024;
/// Upper bound on the optional `project` identifier in `POST /v1/colab/start`.
pub const MAX_PROJECT_LEN: usize = 128;
/// Default daily Colab CU cap used when `toggles.json` omits `provider_pacing.colab.daily_cu_cap`.
pub const DEFAULT_COLAB_DAILY_CU_CAP: f64 = 200.0;
/// Minimum allowed daily Colab CU cap persisted in `toggles.json`.
pub const MIN_COLAB_DAILY_CU_CAP: f64 = 1.0;
/// Maximum allowed daily Colab CU cap persisted in `toggles.json`.
pub const MAX_COLAB_DAILY_CU_CAP: f64 = 3000.0;
/// Maximum size of a Colab ledger, status, or `toggles.json` file read from disk (256 KiB).
pub const MAX_COLAB_STATE_FILE_BYTES: usize = 256 * 1024;
const COLAB_WARM_SCRIPT_REL: &str = "tools/qwen4_colab_warm_server.py";
const COLAB_PROCESS_TIMEOUT: Duration = Duration::from_secs(300);
const COLAB_OUTPUT_CAPTURE_LIMIT: usize = 64 * 1024;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

mod controller;
pub(crate) fn project_fleet(value: &mut Value, controller: Option<&Arc<dyn ColabController>>) {
    if let Some(controller) = controller {
        let status = controller.status().ok();
        value["fleet"] = json!(status.as_ref().and_then(|s| s.fleet.as_ref()));
        if !status
            .as_ref()
            .is_some_and(|s| s.fleet.as_ref().is_some_and(|f| f.has_headroom(s)))
        {
            value["dispatch_recommended"] = json!(false);
        }
    }
}

mod fleet;
pub use fleet::{RuntimeFleet, RuntimeInfo};
mod handlers;
mod model;
mod probe;
pub(crate) use probe::{cached_runtime_health, t4_server_health};

#[cfg(test)]
use controller::runner_failure_message;
pub use controller::{LocalColabController, StdColabProcessRunner};
pub(crate) use controller::{read_strict_json_object, warm_dirs};
pub(crate) use handlers::{
    apply_live_runtime_probes, colab_no_controller, map_colab_error, reject_query,
    respond_colab_settings, respond_colab_start, respond_colab_status, respond_colab_stop,
    status_json_response,
};
pub use model::*;

#[cfg(test)]
#[path = "colab_routes_hardening_tests.rs"]
mod hardening_tests;

#[cfg(test)]
mod tests;
