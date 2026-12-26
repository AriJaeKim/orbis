//! Native read-only `/v1/export/configs-md`, `/v1/export/info`, `/v1/import/service`, and
//! `/v1/diagnostics/export` routes.
//!
//! Zero new dependencies, fail-closed on invalid input or denied paths, always redacts secrets,
//! tokens, personal paths, and Tailscale addresses/MagicDNS names before returning export payloads.
#![forbid(unsafe_code)]

use crate::{
    live_routes::LiveServices,
    storage::{regular, verify_dir_no_reparse},
    toggles::ToggleStore,
};
use chrono::{DateTime, Utc};
use flate2::{Compression, Crc, write::DeflateEncoder};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, Snapshot, error, json_response};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

/// Canonical versioned Markdown config export route (`POST`).
pub const EXPORT_CONFIGS_MD_PATH: &str = "/v1/export/configs-md";
/// Canonical versioned redacted JSON info export route (`POST`).
pub const EXPORT_INFO_PATH: &str = "/v1/export/info";
/// Canonical versioned read-only service import scan route (`POST`).
pub const IMPORT_SERVICE_PATH: &str = "/v1/import/service";
/// Canonical versioned redacted diagnostics zip bundle export route (`POST`).
pub const DIAGNOSTICS_EXPORT_PATH: &str = "/v1/diagnostics/export";

/// Maximum request body size for `/v1/diagnostics/export` (4 KiB).
pub const MAX_DIAGNOSTICS_EXPORT_BODY_BYTES: usize = 4 * 1024;
/// Schema identifier for native diagnostics export manifests.
pub const DIAGNOSTICS_SCHEMA_VERSION: &str = "fleet-watch-diagnostics-v1";
/// Schema identifier for native diagnostics export metadata.
pub const DIAGNOSTICS_METADATA_SCHEMA_VERSION: &str = "fleet-watch-diagnostics-metadata-v1";
/// Maximum bytes read from each JSON diagnostic source file (256 KiB).
pub const DIAGNOSTICS_MAX_FILE_BYTES: usize = 256 * 1024;
/// Maximum tail bytes read from `daemon/events.jsonl` (64 KiB).
pub const DIAGNOSTICS_MAX_TAIL_BYTES: usize = 64 * 1024;
/// Maximum tail lines retained from `daemon/events.jsonl`.
pub const DIAGNOSTICS_MAX_TAIL_LINES: usize = 100;
/// Maximum bytes read from `VERSION` (256 B).
pub const DIAGNOSTICS_MAX_VERSION_BYTES: usize = 256;
/// Maximum generated diagnostics zip archive size in bytes (1 MiB).
pub const DIAGNOSTICS_MAX_ZIP_BYTES: usize = 1024 * 1024;

const ZIP_FIXED_DOS_TIME: u16 = 0;
const ZIP_FIXED_DOS_DATE: u16 = ((2020 - 1980) << 9) | (1 << 5) | 1;
const ZIP_VERSION_MADE_BY_UNIX: u16 = (3 << 8) | 20;
const ZIP_VERSION_NEEDED_DEFLATE: u16 = 20;
const ZIP_METHOD_DEFLATE: u16 = 8;
const ZIP_EXTERNAL_ATTR_FILE_0644: u32 = 0o100644 << 16;
const ZIP_LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const ZIP_CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4b50;
const ZIP_END_OF_CENTRAL_DIR_SIG: u32 = 0x0605_4b50;

const DIAGNOSTICS_JSON_SOURCES: &[(&str, &str)] = &[
    ("config.json", "files/config.json"),
    ("daemon/status.json", "files/daemon/status.json"),
    ("daemon/install.json", "files/daemon/install.json"),
];
const DIAGNOSTICS_TAIL_SOURCES: &[(&str, &str)] =
    &[("daemon/events.jsonl", "files/daemon/events.jsonl")];
const DIAGNOSTICS_TEXT_SOURCES: &[(&str, &str)] = &[("VERSION", "files/VERSION")];

/// Maximum request body size for `/v1/export/info` and `/v1/import/service` (16 KiB).
pub const MAX_EXPORT_BODY_BYTES: usize = 16 * 1024;
/// Maximum size of a single browser board setting value (32 KiB).
pub const BOARD_VALUE_MAX_BYTES: usize = 32 * 1024;
/// Maximum total size of browser board settings in `/v1/export/configs-md` (192 KiB).
pub const BOARD_TOTAL_MAX_BYTES: usize = 192 * 1024;
/// Maximum request body size for `/v1/export/configs-md` (16 KiB + 192 KiB).
pub const MAX_EXPORT_CONFIGS_BODY_BYTES: usize = MAX_EXPORT_BODY_BYTES + BOARD_TOTAL_MAX_BYTES;
/// Maximum generated export payload size (2 MiB).
pub const EXPORT_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Maximum bytes read from a single `SKILL.md` file (64 KiB).
pub const EXPORT_SKILL_MAX_BYTES: usize = 64 * 1024;
/// Maximum bytes read from a single agent or pipeline text file (128 KiB).
pub const EXPORT_FILE_MAX_BYTES: usize = 128 * 1024;
/// Maximum bytes tailed from `collab.md` (128 KiB).
pub const EXPORT_COLLAB_TAIL_BYTES: usize = 128 * 1024;
/// Maximum length of `other_glob` pattern.
pub const EXPORT_OTHER_GLOB_MAX: usize = 200;
/// Maximum files returned by `pipeline.other`.
pub const EXPORT_OTHER_MAX_FILES: usize = 16;
/// Maximum aggregate bytes returned by `pipeline.other` (256 KiB).
pub const EXPORT_OTHER_MAX_TOTAL_BYTES: usize = 256 * 1024;
/// Maximum items returned by `/v1/import/service`.
pub const IMPORT_ITEMS_MAX: usize = 200;
/// Maximum skipped entries returned in export metadata.
const EXPORT_SKIPPED_MAX: usize = 50;
/// Maximum recursion depth for JSON secret scrubbing.
const SCRUB_MAX_DEPTH: usize = 12;

/// Board settings export format identifier.
pub const BOARD_SETTINGS_FORMAT: &str = "fw-board-settings/1";

/// Allowlisted sections for `POST /v1/export/configs-md` (in canonical output order).
pub const EXPORT_CONFIG_SECTIONS: &[&str] = &[
    "scheduled_tasks",
    "skills",
    "coach_lessons",
    "stores",
    "hooks",
    "board_settings",
];

/// Allowlisted browser `localStorage` keys for `board_settings`.
pub const BOARD_SETTINGS_KEYS: &[&str] = &[
    "fw_grid_layout_v2",
    "fw_grid_layout_v1",
    "fw_live_prefs",
    "fw_live_customize_v1",
    "fw_live_minimized_v1",
    "fw.designTheme",
    "fw_saved_themes_v1",
    "fw_viz_instances_v1",
    "fw_viz_mode_v1",
    "fw_orb_projects_ring_v1",
    "fw_hide_help_tips_v1",
    "fw_flow_zoom_v1",
    "fw_providers_subtab_v1",
    "fw_tok_hist_range_v1",
    "fw_tok_hist_mode_v1",
];

/// Allowlisted sections for `POST /v1/export/info` (in canonical output order).
pub const EXPORT_INFO_SECTIONS: &[&str] = &["agent_files", "machines", "pipeline"];

/// Allowlisted parts when `pipeline` is included in `POST /v1/export/info`.
pub const EXPORT_PIPELINE_PARTS: &[&str] = &[
    "core_gate_queue",
    "prs",
    "worktrees",
    "collab",
    "local_telemetry",
    "json_files",
    "collab_md",
    "other",
];

/// Allowlisted file extensions for `pipeline.other`.
pub const EXPORT_OTHER_SUFFIXES: &[&str] = &[
    ".md", ".json", ".jsonl", ".txt", ".csv", ".log", ".yml", ".yaml", ".toml",
];

/// Allowlisted service identifiers for `POST /v1/import/service`.
pub const IMPORT_SERVICES: &[&str] = &["t3", "claude", "codex", "gemini"];

/// Configuration for read-only export/import filesystem roots and allowlists.
///
/// Defaults to empty/fail-closed so unconfigured instances never touch arbitrary host files.
#[derive(Debug, Clone, Default)]
pub struct ExportImportConfig {
    /// Fleet Watch skills directory (`<name>/SKILL.md`).
    pub skills_dir: Option<PathBuf>,
    /// Named agent instruction files (`(label, path)`).
    pub agent_files: Vec<(String, PathBuf)>,
    /// Named operational JSON files (`(label, path)`).
    pub json_files: Vec<(String, PathBuf)>,
    /// Optional path to `collab.md` for `pipeline.collab_md`.
    pub collab_md_path: Option<PathBuf>,
    /// Allowlisted root directories for `pipeline.other` glob scans.
    pub other_roots: Vec<PathBuf>,
    /// Directories that exports must never read from (e.g., FW repo, secrets, `.t3`).
    pub deny_dirs: Vec<PathBuf>,
    /// Per-service skill directories for `POST /v1/import/service`.
    pub service_skill_dirs: BTreeMap<String, PathBuf>,
    /// Per-service agent instruction files for `POST /v1/import/service`.
    pub service_agent_files: BTreeMap<String, PathBuf>,
    /// Optional static store inventory entries `(name, desc, path)`.
    pub local_stores: Vec<(String, String, PathBuf)>,
    /// Optional hook module summaries `(label, key, enabled, desc)`.
    pub hook_modules: Vec<(String, String, bool, String)>,
}

#[derive(Default)]
struct ExportCounter {
    redactions: usize,
    skipped: Vec<String>,
}

impl ExportCounter {
    fn skip(&mut self, msg: impl Into<String>) {
        if self.skipped.len() < EXPORT_SKIPPED_MAX {
            self.skipped.push(msg.into());
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportConfigsMdRequest {
    sections: Vec<String>,
    #[serde(default)]
    board: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportInfoRequest {
    sections: Vec<String>,
    #[serde(default)]
    pipeline: Option<Vec<String>>,
    #[serde(default)]
    other_glob: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportServiceRequest {
    service: String,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct DiagnosticsExportRequest {}

/// Handle `POST /v1/export/configs-md`.
pub(crate) fn respond_export_configs_md(
    head: &Head<'_>,
    toggles: Option<&ToggleStore>,
    live: Option<&LiveServices>,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if head.body.len() > MAX_EXPORT_CONFIGS_BODY_BYTES {
        return error(413, "body_too_large");
    }
    let req: ExportConfigsMdRequest = match serde_json::from_slice(head.body) {
        Ok(parsed) => parsed,
        Err(_) => return error(400, "invalid_payload"),
    };
    let sections = match select_sections(&req.sections, EXPORT_CONFIG_SECTIONS) {
        Ok(s) => s,
        Err(resp) => return resp,
    };

    let default_cfg = ExportImportConfig::default();
    let cfg = live
        .and_then(|s| s.export_import.as_deref())
        .unwrap_or(&default_cfg);
    let mut ctr = ExportCounter::default();

    let stamp = now.format("%Y-%m-%d %H:%M UTC").to_string();
    let section_titles: Vec<String> = sections.iter().map(|s| title_case_section(s)).collect();
    let mut out: Vec<String> = vec![
        "# Fleet Watch Config Export".into(),
        String::new(),
        format!(
            "Exported {stamp}. Secrets are replaced with `[redacted]`. Fleet Watch's own source code and internals are never included."
        ),
        String::new(),
        format!("Sections: {}", section_titles.join(", ")),
        String::new(),
    ];

    if sections.contains(&"scheduled_tasks") {
        out.push("## Scheduled Tasks".into());
        out.push(String::new());
        out.push("### Fleet Watch Schedules".into());
        out.push(String::new());
        out.push("_None._".into());
        out.push(String::new());
    }

    if sections.contains(&"skills") {
        out.push("## Skills".into());
        out.push(String::new());
        let skills = list_skills_in_dir(cfg.skills_dir.as_deref(), cfg);
        if skills.is_empty() {
            out.push("_None found._".into());
            out.push(String::new());
        } else {
            for (name, skill_md_path) in skills {
                out.push(format!("### {}", md_cell(&name)));
                out.push(String::new());
                if let Some(body) =
                    read_text_bounded(&skill_md_path, EXPORT_SKILL_MAX_BYTES, false, cfg, &mut ctr)
                {
                    out.push("<details><summary>SKILL.md</summary>".into());
                    out.push(String::new());
                    out.push(md_fence(&body, "markdown"));
                    out.push(String::new());
                    out.push("</details>".into());
                    out.push(String::new());
                }
            }
        }
    }

    if sections.contains(&"coach_lessons") {
        out.push("## Coach Lessons".into());
        out.push(String::new());
        out.push("_None found._".into());
        out.push(String::new());
    }

    if sections.contains(&"stores") {
        out.push("## Stores".into());
        out.push(String::new());
        out.push("| Store | Purpose | Available | Size (bytes) | Updated |".into());
        out.push("| --- | --- | --- | --- | --- |".into());
        for (name, desc, path) in &cfg.local_stores {
            let (avail, size_str, updated) = match std::fs::metadata(path) {
                Ok(meta) if meta.is_file() && !is_path_denied(path, &cfg.deny_dirs) => {
                    let mtime = meta
                        .modified()
                        .ok()
                        .and_then(system_time_to_rfc3339)
                        .unwrap_or_default();
                    ("yes", meta.len().to_string(), mtime)
                }
                _ => ("no", String::new(), String::new()),
            };
            out.push(format!(
                "| {} | {} | {} | {} | {} |",
                md_cell(name),
                md_cell(desc),
                avail,
                md_cell(&size_str),
                md_cell(&updated),
            ));
        }
        out.push(String::new());
    }

    if sections.contains(&"hooks") {
        out.push("## Hooks".into());
        out.push(String::new());
        if cfg.hook_modules.is_empty() {
            out.push("_None found._".into());
            out.push(String::new());
        } else {
            out.push("| Hook | Key | Enabled | What it does |".into());
            out.push("| --- | --- | --- | --- |".into());
            for (label, key, enabled, desc) in &cfg.hook_modules {
                out.push(format!(
                    "| {} | `{}` | {} | {} |",
                    md_cell(label),
                    md_cell(key),
                    if *enabled { "on" } else { "off" },
                    md_cell(desc),
                ));
            }
            out.push(String::new());
        }
    }

    if sections.contains(&"board_settings") {
        let board = match build_board_settings(req.board.as_ref(), toggles, &mut ctr) {
            Ok(val) => val,
            Err(resp) => return resp,
        };
        let browser_count = board
            .get("browser")
            .and_then(Value::as_object)
            .map_or(0, Map::len);
        let grid_count = board
            .get("server")
            .and_then(|s| s.get("grid_layout"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let pretty = serde_json::to_string_pretty(&board).unwrap_or_else(|_| "{}".into());
        out.push("## Board Settings".into());
        out.push(String::new());
        out.push(
            "Dashboard layout, theme and panel settings from the exporting browser, plus the server tile layout. Re-import with **Import Using MD**; it replaces that browser's board settings."
                .into(),
        );
        out.push(String::new());
        out.push(format!("- Browser settings: {browser_count}"));
        out.push(format!("- Server tile layout: {grid_count} tiles"));
        out.push(String::new());
        out.push(md_fence(&pretty, "json"));
        out.push(String::new());
    }

    let content = format!("{}\n", out.join("\n").trim_end());
    let filename = format!("fleet-watch-configs-{}.md", now.format("%Y%m%d-%H%M%S"));
    export_result_response(&filename, "text/markdown", content, &sections, &ctr, now)
}

#[cfg(test)]
mod diagnostics_fail_closed_tests;

#[cfg(test)]
mod tests;

include!("export_import_routes/transfer.rs");

include!("export_import_routes/diagnostics.rs");

include!("export_import_routes/redaction.rs");

include!("export_import_routes/sanitizers.rs");

include!("export_import_routes/metadata.rs");
