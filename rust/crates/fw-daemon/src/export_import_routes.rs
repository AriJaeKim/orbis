//! Native read-only `/v1/export/configs-md`, `/v1/export/info`, `/v1/import/service`, and
//! `/v1/diagnostics/export` routes.
//!
//! Zero new dependencies, fail-closed on invalid input or denied paths, always redacts secrets,
//! tokens, personal paths, and Tailscale addresses/MagicDNS names before returning export payloads.
#![forbid(unsafe_code)]

use crate::{
    http::{Head, Response, SCHEMA_VERSION, Snapshot, error, json_response},
    live_routes::LiveServices,
    storage::{regular, verify_dir_no_reparse},
    toggles::ToggleStore,
};
use chrono::{DateTime, Utc};
use flate2::{Compression, Crc, write::DeflateEncoder};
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

/// Handle `POST /v1/export/info`.
pub(crate) fn respond_export_info(
    head: &Head<'_>,
    snap: &Snapshot<'_>,
    live: Option<&LiveServices>,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if head.body.len() > MAX_EXPORT_BODY_BYTES {
        return error(413, "body_too_large");
    }
    let req: ExportInfoRequest = match serde_json::from_slice(head.body) {
        Ok(parsed) => parsed,
        Err(_) => return error(400, "invalid_payload"),
    };
    let sections = match select_sections(&req.sections, EXPORT_INFO_SECTIONS) {
        Ok(s) => s,
        Err(resp) => return resp,
    };

    let default_cfg = ExportImportConfig::default();
    let cfg = live
        .and_then(|s| s.export_import.as_deref())
        .unwrap_or(&default_cfg);
    let mut ctr = ExportCounter::default();

    let mut bundle = Map::new();
    bundle.insert("kind".into(), json!("fleet-watch-info-export"));
    bundle.insert("version".into(), json!(1));
    bundle.insert("generated_at".into(), json!(now.to_rfc3339()));
    bundle.insert(
        "note".into(),
        json!(
            "Secrets are replaced with [redacted]. Fleet Watch source code and internals are never included."
        ),
    );

    if sections.contains(&"agent_files") {
        let mut files = Vec::new();
        for (label, path) in &cfg.agent_files {
            let text = read_text_bounded(path, EXPORT_FILE_MAX_BYTES, false, cfg, &mut ctr);
            files.push(json!({
                "label": label,
                "path": path_posix(path),
                "present": text.is_some(),
                "content": text,
            }));
        }
        bundle.insert("agent_files".into(), Value::Array(files));
    }

    if sections.contains(&"machines") {
        bundle.insert("machines".into(), sanitize_machines(snap.status));
    }

    if sections.contains(&"pipeline") {
        let Some(raw_parts) = req.pipeline.as_ref() else {
            return error(400, "invalid_pipeline_parts");
        };
        let parts = match select_sections_with_code(
            raw_parts,
            EXPORT_PIPELINE_PARTS,
            "invalid_pipeline_parts",
        ) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        let mut pipe = Map::new();
        if parts.contains(&"core_gate_queue") {
            pipe.insert(
                "core_gate_queue".into(),
                snap.status
                    .get("core_gate_queue")
                    .cloned()
                    .unwrap_or(Value::Null),
            );
        }
        if parts.contains(&"prs") {
            pipe.insert(
                "prs".into(),
                snap.status
                    .get("prs")
                    .cloned()
                    .unwrap_or_else(|| json!({"ok": null, "items": null})),
            );
        }
        if parts.contains(&"worktrees") {
            pipe.insert(
                "worktrees".into(),
                snap.status.get("worktrees").cloned().unwrap_or(Value::Null),
            );
        }
        if parts.contains(&"collab") {
            pipe.insert(
                "collab".into(),
                json!({
                    "recent_activity": snap.status.get("recent_activity").cloned().unwrap_or_else(|| json!([]))
                }),
            );
        }
        if parts.contains(&"local_telemetry") {
            pipe.insert(
                "local_telemetry".into(),
                json!({
                    "token_economics": snap.status.get("token_economics").cloned().unwrap_or(Value::Null),
                    "run_log_tail": [],
                }),
            );
        }
        if parts.contains(&"json_files") {
            let mut jf = Map::new();
            for (name, path) in &cfg.json_files {
                let val = if is_path_denied(path, &cfg.deny_dirs) {
                    Value::Null
                } else {
                    std::fs::read(path)
                        .ok()
                        .filter(|b| b.len() <= EXPORT_FILE_MAX_BYTES)
                        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                        .unwrap_or(Value::Null)
                };
                jf.insert(name.clone(), val);
            }
            pipe.insert("json_files".into(), Value::Object(jf));
        }
        if parts.contains(&"collab_md") {
            let (path_str, tail) = match cfg.collab_md_path.as_deref() {
                Some(p) => (
                    path_posix(p),
                    read_text_bounded(p, EXPORT_COLLAB_TAIL_BYTES, true, cfg, &mut ctr),
                ),
                None => (String::new(), None),
            };
            pipe.insert(
                "collab_md".into(),
                json!({
                    "path": path_str,
                    "tail": tail,
                }),
            );
        }
        if parts.contains(&"other") {
            let Some(pattern) = req.other_glob.as_deref() else {
                return error(400, "invalid_other_glob");
            };
            let files = match scan_other_glob(pattern, cfg, &mut ctr) {
                Ok(f) => f,
                Err(resp) => return resp,
            };
            pipe.insert(
                "other".into(),
                json!({
                    "glob": pattern,
                    "files": files,
                }),
            );
        }
        bundle.insert("pipeline".into(), Value::Object(pipe));
    }

    let mut scrubbed = scrub_value(Value::Object(bundle), &mut ctr, 0);
    if let Value::Object(ref mut map) = scrubbed {
        map.insert("redactions".into(), json!(ctr.redactions));
    }
    let content = serde_json::to_string_pretty(&scrubbed).unwrap_or_else(|_| "{}".into());
    let filename = format!("fleet-watch-info-{}.json", now.format("%Y%m%d-%H%M%S"));
    export_result_response(&filename, "application/json", content, &sections, &ctr, now)
}

/// Handle `POST /v1/import/service`.
pub(crate) fn respond_import_service(
    head: &Head<'_>,
    live: Option<&LiveServices>,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if head.body.len() > MAX_EXPORT_BODY_BYTES {
        return error(413, "body_too_large");
    }
    let req: ImportServiceRequest = match serde_json::from_slice(head.body) {
        Ok(parsed) => parsed,
        Err(_) => return error(400, "invalid_payload"),
    };
    let service = req.service.trim();
    if !IMPORT_SERVICES.contains(&service) {
        return error(400, "invalid_service");
    }

    let default_cfg = ExportImportConfig::default();
    let cfg = live
        .and_then(|s| s.export_import.as_deref())
        .unwrap_or(&default_cfg);
    let ctr = ExportCounter::default();

    let have_skills: HashSet<String> = list_skills_in_dir(cfg.skills_dir.as_deref(), cfg)
        .into_iter()
        .map(|(name, _)| name)
        .collect();

    let mut items: Vec<Value> = Vec::new();

    if let Some(skill_dir) = cfg.service_skill_dirs.get(service)
        && skill_dir.is_dir()
    {
        for (name, _) in list_skills_in_dir(Some(skill_dir.as_path()), cfg) {
            if items.len() >= IMPORT_ITEMS_MAX {
                break;
            }
            let reason = if have_skills.contains(&name) {
                "already in Fleet Watch's skill list"
            } else {
                "copy the folder into Fleet Watch's skills folder to add it"
            };
            items.push(json!({
                "kind": "skill",
                "title": name,
                "detail": "skill folder",
                "importable": false,
                "reason": reason,
                "fw_schedule": null,
            }));
        }
    }

    if items.len() < IMPORT_ITEMS_MAX
        && let Some(agent_file) = cfg.service_agent_files.get(service)
        && agent_file.is_file()
        && !is_path_denied(agent_file, &cfg.deny_dirs)
    {
        let title = agent_file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        items.push(json!({
            "kind": "agent_file",
            "title": title,
            "detail": path_posix(agent_file),
            "importable": false,
            "reason": "shown for reference; Fleet Watch reads it in place",
            "fw_schedule": null,
        }));
    }

    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "service": service,
            "items": items,
            "redactions": ctr.redactions,
            "generated_at": now.to_rfc3339(),
        }),
    )
}

/// Handle `POST /v1/diagnostics/export`.
///
/// Collects a bounded, read-only, redacted diagnostics `.zip` archive from the daemon's
/// `skill_dir` in memory (no arbitrary output paths, zero symlink/reparse traversal, all
/// secrets/tokens/PEM keys/personal paths redacted) and returns its metadata, SHA-256,
/// entry summary, and base64-encoded ZIP payload.
pub(crate) fn respond_diagnostics_export(
    head: &Head<'_>,
    snap: &Snapshot<'_>,
    skill_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if head.body.len() > MAX_DIAGNOSTICS_EXPORT_BODY_BYTES {
        return error(413, "body_too_large");
    }
    if !head.body.is_empty()
        && serde_json::from_slice::<DiagnosticsExportRequest>(head.body).is_err()
    {
        return error(400, "invalid_payload");
    }
    let Some(skill_root) = skill_dir else {
        return error(503, "diagnostics_unavailable");
    };
    if verify_dir_no_reparse(skill_root).is_err() {
        return error(503, "diagnostics_unavailable");
    }

    let skill_native = skill_root.to_string_lossy().into_owned();
    let skill_posix = path_posix(skill_root);
    let mut ctr = ExportCounter::default();
    let mut members: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut entries: Vec<Value> = Vec::new();
    let mut parsed_status: Option<Value> = None;
    let mut version_text: Option<String> = None;

    for &(rel_path, arcname) in DIAGNOSTICS_JSON_SOURCES {
        match read_diag_file_bounded(skill_root, rel_path, DIAGNOSTICS_MAX_FILE_BYTES) {
            DiagRead::Ok(raw) => {
                let original_bytes = raw.len();
                let (scrubbed_bytes, format_note) = match serde_json::from_slice::<Value>(&raw) {
                    Ok(parsed) => {
                        if rel_path == "daemon/status.json" && parsed.is_object() {
                            parsed_status = Some(parsed.clone());
                        }
                        let scrubbed =
                            scrub_diagnostics_value(parsed, &skill_native, &skill_posix, &mut ctr, 0);
                        let mut text =
                            fw_core::redact::serialize_diagnostics_json_fail_closed(&scrubbed, true);
                        text.push('\n');
                        (text.into_bytes(), "json")
                    }
                    Err(_) => {
                        let raw_text = String::from_utf8_lossy(&raw);
                        let scrubbed = scrub_diagnostics_text(
                            &raw_text,
                            &skill_native,
                            &skill_posix,
                            &mut ctr,
                        );
                        (scrubbed.into_bytes(), "raw_text_fallback")
                    }
                };
                let included_bytes = scrubbed_bytes.len();
                members.insert(arcname.to_owned(), scrubbed_bytes);
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": "included",
                    "format": format_note,
                    "original_bytes": original_bytes,
                    "included_bytes": included_bytes,
                    "redacted": true,
                    "truncated": false,
                }));
            }
            DiagRead::Status(status) => {
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": status,
                }));
            }
        }
    }

    for &(rel_path, arcname) in DIAGNOSTICS_TAIL_SOURCES {
        match read_diag_tail_bounded(skill_root, rel_path, DIAGNOSTICS_MAX_TAIL_BYTES) {
            DiagTailRead::Ok {
                bytes,
                total_bytes,
                truncated_head,
            } => {
                let (scrubbed_bytes, line_count, truncated) = scrub_diagnostics_jsonl_tail(
                    &bytes,
                    truncated_head,
                    DIAGNOSTICS_MAX_TAIL_LINES,
                    &skill_native,
                    &skill_posix,
                    &mut ctr,
                );
                let included_bytes = scrubbed_bytes.len();
                members.insert(arcname.to_owned(), scrubbed_bytes);
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": "included",
                    "format": "jsonl_tail",
                    "original_bytes": total_bytes,
                    "included_bytes": included_bytes,
                    "included_lines": line_count,
                    "truncated": truncated,
                    "redacted": true,
                }));
            }
            DiagTailRead::Status(status) => {
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": status,
                }));
            }
        }
    }

    for &(rel_path, arcname) in DIAGNOSTICS_TEXT_SOURCES {
        match read_diag_file_bounded(skill_root, rel_path, DIAGNOSTICS_MAX_VERSION_BYTES) {
            DiagRead::Ok(raw) => {
                let original_bytes = raw.len();
                let raw_text = String::from_utf8_lossy(&raw);
                let cleaned = scrub_diagnostics_text(
                    raw_text.trim(),
                    &skill_native,
                    &skill_posix,
                    &mut ctr,
                );
                if rel_path == "VERSION" && !cleaned.is_empty() {
                    version_text = Some(cleaned.clone());
                }
                let scrubbed_bytes = if cleaned.is_empty() {
                    Vec::new()
                } else {
                    format!("{cleaned}\n").into_bytes()
                };
                let included_bytes = scrubbed_bytes.len();
                members.insert(arcname.to_owned(), scrubbed_bytes);
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": "included",
                    "format": "text",
                    "original_bytes": original_bytes,
                    "included_bytes": included_bytes,
                    "redacted": true,
                    "truncated": false,
                }));
            }
            DiagRead::Status(status) => {
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": status,
                }));
            }
        }
    }

    if version_text.is_none()
        && let Some(raw_ver) = parsed_status
            .as_ref()
            .and_then(|s| s.get("version"))
            .or_else(|| snap.status.get("version"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        version_text = Some(scrub_diagnostics_text(
            raw_ver,
            &skill_native,
            &skill_posix,
            &mut ctr,
        ));
    }

    let watcher_state = if parsed_status.is_some() || snap.status.is_object() {
        "running"
    } else {
        "unknown"
    };
    let stamp = now.to_rfc3339();

    let metadata = scrub_diagnostics_value(
        json!({
            "schema": DIAGNOSTICS_METADATA_SCHEMA_VERSION,
            "exported_at": stamp,
            "telemetry": "disabled",
            "fleet_watch_version": version_text,
            "daemon_version": env!("CARGO_PKG_VERSION"),
            "watcher_state": watcher_state,
            "os": {
                "family": std::env::consts::FAMILY,
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
            },
        }),
        &skill_native,
        &skill_posix,
        &mut ctr,
        0,
    );
    let mut metadata_text =
        fw_core::redact::serialize_diagnostics_json_fail_closed(&metadata, true);
    metadata_text.push('\n');
    members.insert("metadata.json".to_owned(), metadata_text.into_bytes());

    let manifest = json!({
        "schema": DIAGNOSTICS_SCHEMA_VERSION,
        "exported_at": stamp,
        "telemetry": "disabled",
        "read_only": true,
        "limits": {
            "max_file_bytes": DIAGNOSTICS_MAX_FILE_BYTES,
            "max_tail_bytes": DIAGNOSTICS_MAX_TAIL_BYTES,
            "max_tail_lines": DIAGNOSTICS_MAX_TAIL_LINES,
        },
        "entries": entries,
    });
    let mut manifest_text =
        fw_core::redact::serialize_diagnostics_json_fail_closed(&manifest, true);
    manifest_text.push('\n');
    members.insert("manifest.json".to_owned(), manifest_text.into_bytes());

    let Ok(zip_bytes) = build_deterministic_zip(&members, DIAGNOSTICS_MAX_ZIP_BYTES) else {
        return error(413, "export_too_large");
    };
    let sha256_hex = hex::encode(Sha256::digest(&zip_bytes));
    let zip_base64 = base64_encode(&zip_bytes);

    let included_count = entries
        .iter()
        .filter(|e| e.get("status").and_then(Value::as_str) == Some("included"))
        .count();
    let missing_count = entries
        .iter()
        .filter(|e| e.get("status").and_then(Value::as_str) == Some("missing"))
        .count();
    let skipped_count = entries
        .iter()
        .filter(|e| {
            e.get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| s.starts_with("skipped_"))
        })
        .count();

    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "schema": DIAGNOSTICS_SCHEMA_VERSION,
            "zip_bytes": zip_bytes.len(),
            "sha256": sha256_hex,
            "zip_base64": zip_base64,
            "included_count": included_count,
            "missing_count": missing_count,
            "skipped_count": skipped_count,
            "entries": entries,
            "redactions": ctr.redactions,
            "generated_at": stamp,
        }),
    )
}

enum DiagRead {
    Ok(Vec<u8>),
    Status(&'static str),
}

enum DiagTailRead {
    Ok {
        bytes: Vec<u8>,
        total_bytes: u64,
        truncated_head: bool,
    },
    Status(&'static str),
}

fn check_diag_parent_dirs(skill_root: &Path, rel_path: &str) -> Result<PathBuf, &'static str> {
    let mut current = skill_root.to_path_buf();
    let parts: Vec<&str> = rel_path.split('/').collect();
    for &part in &parts[..parts.len().saturating_sub(1)] {
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err("missing"),
            Err(_) => return Err("skipped_unsafe_path"),
            Ok(_) => {
                if verify_dir_no_reparse(&current).is_err() {
                    return Err("skipped_unsafe_path");
                }
            }
        }
    }
    if let Some(&leaf) = parts.last() {
        current.push(leaf);
    }
    Ok(current)
}

fn map_diag_open_error(err: &io::Error) -> &'static str {
    match err.kind() {
        io::ErrorKind::NotFound => "missing",
        io::ErrorKind::InvalidData | io::ErrorKind::PermissionDenied => "skipped_unsafe_path",
        _ => "skipped_unreadable",
    }
}

fn read_diag_file_bounded(skill_root: &Path, rel_path: &str, max_bytes: usize) -> DiagRead {
    let path = match check_diag_parent_dirs(skill_root, rel_path) {
        Ok(p) => p,
        Err(status) => return DiagRead::Status(status),
    };
    let (file, meta) = match regular(&path, OpenOptions::new().read(true)) {
        Ok(ok) => ok,
        Err(err) => return DiagRead::Status(map_diag_open_error(&err)),
    };
    if meta.len() > max_bytes as u64 {
        return DiagRead::Status("skipped_too_large");
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    if file.take(max_bytes as u64 + 1).read_to_end(&mut buf).is_err() {
        return DiagRead::Status("skipped_unreadable");
    }
    if buf.len() > max_bytes {
        return DiagRead::Status("skipped_too_large");
    }
    DiagRead::Ok(buf)
}

fn read_diag_tail_bounded(skill_root: &Path, rel_path: &str, max_tail_bytes: usize) -> DiagTailRead {
    let path = match check_diag_parent_dirs(skill_root, rel_path) {
        Ok(p) => p,
        Err(status) => return DiagTailRead::Status(status),
    };
    let (mut file, meta) = match regular(&path, OpenOptions::new().read(true)) {
        Ok(ok) => ok,
        Err(err) => return DiagTailRead::Status(map_diag_open_error(&err)),
    };
    let total_bytes = meta.len();
    let start = total_bytes.saturating_sub(max_tail_bytes as u64);
    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return DiagTailRead::Status("skipped_unreadable");
    }
    let mut bytes = Vec::with_capacity((total_bytes - start).min(max_tail_bytes as u64) as usize);
    if file
        .take(max_tail_bytes as u64)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return DiagTailRead::Status("skipped_unreadable");
    }
    DiagTailRead::Ok {
        bytes,
        total_bytes,
        truncated_head: start > 0,
    }
}

fn scrub_diagnostics_jsonl_tail(
    raw: &[u8],
    truncated_head: bool,
    max_lines: usize,
    skill_native: &str,
    skill_posix: &str,
    ctr: &mut ExportCounter,
) -> (Vec<u8>, usize, bool) {
    let decoded = String::from_utf8_lossy(raw);
    let mut lines: Vec<&str> = decoded.lines().collect();
    if truncated_head && !lines.is_empty() {
        lines.remove(0);
    }
    let truncated_lines = lines.len() > max_lines;
    if truncated_lines {
        let drop_count = lines.len() - max_lines;
        lines.drain(0..drop_count);
    }
    let mut out_lines: Vec<String> = Vec::with_capacity(lines.len());
    // Plain-text private-key blocks span lines, so per-line redaction alone would leak body/END lines.
    let mut in_pem = false;
    // Output index just past the last structured JSON line: an orphan END marker (when the tail
    // started mid-key) retroactively wipes plain-text body lines back to here.
    let mut plain_start = 0usize;
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let mut rest = line;
        if in_pem {
            let Some((_, end)) = find_pem_end_marker(line, 0) else {
                ctr.redactions += 1;
                continue;
            };
            rest = &line[end..];
        } else if let Ok(parsed) = serde_json::from_str::<Value>(line) {
            let is_structured = parsed.is_object() || parsed.is_array();
            let scrubbed =
                scrub_diagnostics_value(parsed, skill_native, skill_posix, ctr, 0);
            out_lines.push(fw_core::redact::serialize_diagnostics_json_fail_closed(
                &scrubbed, false,
            ));
            if is_structured {
                plain_start = out_lines.len();
            }
            continue;
        } else if let Some(end) = orphan_pem_end_offset(line) {
            out_lines.truncate(plain_start);
            out_lines.push("[redacted]".to_owned());
            ctr.redactions += 1;
            rest = &line[end..];
        }
        in_pem = opens_pem_block_line(rest);
        if rest.trim().is_empty() {
            continue;
        }
        out_lines.push(scrub_diagnostics_text(rest, skill_native, skill_posix, ctr));
    }
    let line_count = out_lines.len();
    let mut text = out_lines.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    (text.into_bytes(), line_count, truncated_head || truncated_lines)
}

fn scrub_diagnostics_value(
    value: Value,
    skill_native: &str,
    skill_posix: &str,
    ctr: &mut ExportCounter,
    depth: usize,
) -> Value {
    let mut local_redactions = ctr.redactions;
    let out = fw_core::redact::scrub_diagnostics_value_fail_closed(|| {
        let mut local_ctr = ExportCounter {
            redactions: local_redactions,
            skipped: Vec::new(),
        };
        let scrubbed =
            scrub_diagnostics_value_inner(value, skill_native, skill_posix, &mut local_ctr, depth);
        local_redactions = local_ctr.redactions;
        Ok::<Value, std::convert::Infallible>(scrubbed)
    });
    if out.as_str() == Some(fw_core::redact::REDACTED_UNAVAILABLE) {
        ctr.redactions += 1;
    } else {
        ctr.redactions = local_redactions;
    }
    out
}

fn scrub_diagnostics_value_inner(
    value: Value,
    skill_native: &str,
    skill_posix: &str,
    ctr: &mut ExportCounter,
    depth: usize,
) -> Value {
    if depth > SCRUB_MAX_DEPTH {
        return Value::String("[truncated]".into());
    }
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                let clean_key = scrub_diagnostics_text(&k, skill_native, skill_posix, ctr);
                if (is_secret_key(&k) || fw_core::secrets::is_forbidden_secret_field(&k))
                    && !matches!(v, Value::Bool(_) | Value::Number(_) | Value::Null)
                {
                    out.insert(clean_key, Value::String("[redacted]".into()));
                    ctr.redactions += 1;
                } else {
                    out.insert(
                        clean_key,
                        scrub_diagnostics_value_inner(v, skill_native, skill_posix, ctr, depth + 1),
                    );
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(
            arr.into_iter()
                .map(|v| scrub_diagnostics_value_inner(v, skill_native, skill_posix, ctr, depth + 1))
                .collect(),
        ),
        Value::String(s) => {
            Value::String(scrub_diagnostics_text(&s, skill_native, skill_posix, ctr))
        }
        other => other,
    }
}

fn scrub_diagnostics_text(
    input: &str,
    skill_native: &str,
    skill_posix: &str,
    ctr: &mut ExportCounter,
) -> String {
    scrub_diagnostics_text_with(input, ctr, |text, local_ctr| {
        let s0 = redact_pem_private_keys(text, local_ctr);
        let s1 = redact_bearer_tokens(&s0, local_ctr);
        let s2 = redact_personal_paths(&s1, skill_native, skill_posix, local_ctr);
        Ok::<String, std::convert::Infallible>(redact_text(&s2, local_ctr))
    })
}

fn scrub_diagnostics_text_with<E, F>(input: &str, ctr: &mut ExportCounter, pass: F) -> String
where
    F: FnOnce(&str, &mut ExportCounter) -> Result<String, E>,
{
    let mut local_redactions = ctr.redactions;
    let out = fw_core::redact::redact_or_unavailable(|| {
        let mut local_ctr = ExportCounter {
            redactions: local_redactions,
            skipped: Vec::new(),
        };
        let result = pass(input, &mut local_ctr)?;
        local_redactions = local_ctr.redactions;
        Ok::<String, E>(result)
    });
    if out == fw_core::redact::REDACTED_UNAVAILABLE {
        ctr.redactions += 1;
    } else {
        ctr.redactions = local_redactions;
    }
    out
}

fn is_valid_pem_label(label: &str) -> bool {
    label
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ')
}

fn find_pem_marker(text: &str, prefix: &str, mut from: usize) -> Option<(usize, usize)> {
    const SUFFIX_PLAIN: &str = "PRIVATE KEY-----";
    const SUFFIX_BLOCK: &str = "PRIVATE KEY BLOCK-----";
    while let Some(rel) = text[from..].find(prefix) {
        let start = from + rel;
        let after_prefix = start + prefix.len();
        let rest = &text[after_prefix..];
        let mut best: Option<(usize, usize)> = None;
        for suffix in [SUFFIX_PLAIN, SUFFIX_BLOCK] {
            if let Some(s_rel) = rest.find(suffix) {
                let label = &rest[..s_rel];
                if is_valid_pem_label(label) {
                    let end = after_prefix + s_rel + suffix.len();
                    if best.is_none_or(|(b_rel, _)| s_rel < b_rel) {
                        best = Some((s_rel, end));
                    }
                }
            }
        }
        if let Some((_, end)) = best {
            return Some((start, end));
        }
        from = after_prefix;
    }
    None
}

fn find_pem_begin_marker(text: &str, from: usize) -> Option<(usize, usize)> {
    find_pem_marker(text, "-----BEGIN ", from)
}

fn find_pem_end_marker(text: &str, from: usize) -> Option<(usize, usize)> {
    find_pem_marker(text, "-----END ", from)
}

/// Byte offset just past a PEM END marker that appears before any BEGIN marker on the line.
fn orphan_pem_end_offset(line: &str) -> Option<usize> {
    let (end_start, end_end) = find_pem_end_marker(line, 0)?;
    match find_pem_begin_marker(line, 0) {
        Some((begin_start, _)) if begin_start < end_start => None,
        _ => Some(end_end),
    }
}

/// True when the line's last PEM BEGIN marker has no matching END marker after it.
fn opens_pem_block_line(line: &str) -> bool {
    let mut last_begin = None;
    let mut pos = 0usize;
    while let Some((start, end)) = find_pem_begin_marker(line, pos) {
        last_begin = Some(start);
        pos = end;
    }
    let Some(begin_start) = last_begin else {
        return false;
    };
    let mut last_end = None;
    let mut end_pos = 0usize;
    while let Some((start, end)) = find_pem_end_marker(line, end_pos) {
        last_end = Some(start);
        end_pos = end;
    }
    last_end.is_none_or(|e| e < begin_start)
}

fn redact_pem_private_keys(input: &str, ctr: &mut ExportCounter) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some((begin_pos, header_end)) = find_pem_begin_marker(rest, 0) {
        out.push_str(&rest[..begin_pos]);
        out.push_str("[redacted]");
        ctr.redactions += 1;
        let tail = &rest[header_end..];
        if let Some((_, close_end)) = find_pem_end_marker(tail, 0) {
            rest = &tail[close_end..];
            continue;
        }
        rest = "";
        break;
    }
    out.push_str(rest);
    out
}

fn redact_bearer_tokens(input: &str, ctr: &mut ExportCounter) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let word_start = i == 0 || !is_word_byte(bytes[i - 1]);
        if word_start && lower[i..].starts_with("bearer ") {
            let mut j = i + "bearer ".len();
            while j < bytes.len() && bytes[j] == b' ' {
                j += 1;
            }
            let tok_start = j;
            while j < bytes.len()
                && !bytes[j].is_ascii_whitespace()
                && !matches!(bytes[j], b'"' | b'\'' | b',' | b';')
            {
                j += 1;
            }
            if j > tok_start && !input[tok_start..j].starts_with("[redacted]") {
                out.push_str(&input[i..tok_start]);
                out.push_str("[redacted]");
                ctr.redactions += 1;
                i = j;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_personal_paths(
    input: &str,
    skill_native: &str,
    skill_posix: &str,
    ctr: &mut ExportCounter,
) -> String {
    let mut text = input.to_owned();
    for prefix in [skill_native, skill_posix] {
        if !prefix.is_empty() && text.contains(prefix) {
            let matches = text.matches(prefix).count();
            text = text.replace(prefix, "<skill_dir>");
            ctr.redactions += matches;
        }
    }
    // Redact Windows (`C:\Users\<user>...`, `C:/Users/<user>...`) and Unix (`/Users/<user>...`, `/home/<user>...`) paths.
    let bytes = text.as_bytes();
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let is_win_user_path = i + 9 < bytes.len()
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (lower[i + 2..].starts_with("\\users\\") || lower[i + 2..].starts_with("/users/"));
        let is_unix_user_path = (i == 0 || !is_word_byte(bytes[i - 1]))
            && (lower[i..].starts_with("/users/") || lower[i..].starts_with("/home/"));
        let path_start = (is_win_user_path || is_unix_user_path).then_some(i);

        if let Some(start) = path_start {
            let mut end = start;
            while end < bytes.len()
                && !bytes[end].is_ascii_whitespace()
                && !matches!(bytes[end], b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}')
            {
                end += 1;
            }
            out.push_str("[path]");
            ctr.redactions += 1;
            i = end;
        } else {
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Build a deterministic deflated ZIP archive in memory (sorted entries, fixed DOS timestamp).
fn build_deterministic_zip(
    members: &BTreeMap<String, Vec<u8>>,
    max_zip_bytes: usize,
) -> Result<Vec<u8>, ()> {
    struct CentralEntry {
        name: Vec<u8>,
        crc32: u32,
        compressed_len: u32,
        uncompressed_len: u32,
        local_offset: u32,
    }

    let mut archive: Vec<u8> = Vec::new();
    let mut central_entries: Vec<CentralEntry> = Vec::with_capacity(members.len());

    for (name, data) in members {
        let name_bytes = name.as_bytes();
        let mut crc = Crc::new();
        crc.update(data);
        let crc32 = crc.sum();

        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).map_err(|_| ())?;
        let compressed = encoder.finish().map_err(|_| ())?;

        let local_offset = u32::try_from(archive.len()).map_err(|_| ())?;
        let compressed_len = u32::try_from(compressed.len()).map_err(|_| ())?;
        let uncompressed_len = u32::try_from(data.len()).map_err(|_| ())?;
        let name_len = u16::try_from(name_bytes.len()).map_err(|_| ())?;

        // Local file header (30 bytes + name + compressed data)
        archive.extend_from_slice(&ZIP_LOCAL_FILE_HEADER_SIG.to_le_bytes());
        archive.extend_from_slice(&ZIP_VERSION_NEEDED_DEFLATE.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes()); // flags
        archive.extend_from_slice(&ZIP_METHOD_DEFLATE.to_le_bytes());
        archive.extend_from_slice(&ZIP_FIXED_DOS_TIME.to_le_bytes());
        archive.extend_from_slice(&ZIP_FIXED_DOS_DATE.to_le_bytes());
        archive.extend_from_slice(&crc32.to_le_bytes());
        archive.extend_from_slice(&compressed_len.to_le_bytes());
        archive.extend_from_slice(&uncompressed_len.to_le_bytes());
        archive.extend_from_slice(&name_len.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes()); // extra len
        archive.extend_from_slice(name_bytes);
        archive.extend_from_slice(&compressed);

        if archive.len() > max_zip_bytes {
            return Err(());
        }

        central_entries.push(CentralEntry {
            name: name_bytes.to_vec(),
            crc32,
            compressed_len,
            uncompressed_len,
            local_offset,
        });
    }

    let central_start = u32::try_from(archive.len()).map_err(|_| ())?;
    for entry in &central_entries {
        let name_len = u16::try_from(entry.name.len()).map_err(|_| ())?;
        archive.extend_from_slice(&ZIP_CENTRAL_DIR_HEADER_SIG.to_le_bytes());
        archive.extend_from_slice(&ZIP_VERSION_MADE_BY_UNIX.to_le_bytes());
        archive.extend_from_slice(&ZIP_VERSION_NEEDED_DEFLATE.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes()); // flags
        archive.extend_from_slice(&ZIP_METHOD_DEFLATE.to_le_bytes());
        archive.extend_from_slice(&ZIP_FIXED_DOS_TIME.to_le_bytes());
        archive.extend_from_slice(&ZIP_FIXED_DOS_DATE.to_le_bytes());
        archive.extend_from_slice(&entry.crc32.to_le_bytes());
        archive.extend_from_slice(&entry.compressed_len.to_le_bytes());
        archive.extend_from_slice(&entry.uncompressed_len.to_le_bytes());
        archive.extend_from_slice(&name_len.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes()); // extra len
        archive.extend_from_slice(&0u16.to_le_bytes()); // comment len
        archive.extend_from_slice(&0u16.to_le_bytes()); // disk start
        archive.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        archive.extend_from_slice(&ZIP_EXTERNAL_ATTR_FILE_0644.to_le_bytes());
        archive.extend_from_slice(&entry.local_offset.to_le_bytes());
        archive.extend_from_slice(&entry.name);
        if archive.len() > max_zip_bytes {
            return Err(());
        }
    }
    let central_size = u32::try_from(archive.len()).map_err(|_| ())? - central_start;
    let entry_count = u16::try_from(central_entries.len()).map_err(|_| ())?;

    // End of central directory record (22 bytes)
    archive.extend_from_slice(&ZIP_END_OF_CENTRAL_DIR_SIG.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes()); // disk number
    archive.extend_from_slice(&0u16.to_le_bytes()); // central dir disk
    archive.extend_from_slice(&entry_count.to_le_bytes());
    archive.extend_from_slice(&entry_count.to_le_bytes());
    archive.extend_from_slice(&central_size.to_le_bytes());
    archive.extend_from_slice(&central_start.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes()); // comment len

    if archive.len() > max_zip_bytes {
        return Err(());
    }
    Ok(archive)
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn select_sections<'a>(
    requested: &[String],
    allowed: &'a [&'a str],
) -> Result<Vec<&'a str>, Response> {
    select_sections_with_code(requested, allowed, "invalid_sections")
}

fn select_sections_with_code<'a>(
    requested: &[String],
    allowed: &'a [&'a str],
    err_code: &'static str,
) -> Result<Vec<&'a str>, Response> {
    if requested.is_empty()
        || requested
            .iter()
            .any(|s| !allowed.contains(&s.as_str()))
    {
        return Err(error(400, err_code));
    }
    Ok(allowed
        .iter()
        .copied()
        .filter(|a| requested.iter().any(|r| r == a))
        .collect())
}

fn export_result_response(
    filename: &str,
    mime: &str,
    content: String,
    sections: &[&str],
    ctr: &ExportCounter,
    now: DateTime<Utc>,
) -> Response {
    let bytes = content.len();
    if bytes > EXPORT_MAX_BYTES {
        return error(413, "export_too_large");
    }
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "filename": filename,
            "mime": mime,
            "content": content,
            "bytes": bytes,
            "sections": sections,
            "redactions": ctr.redactions,
            "skipped": ctr.skipped,
            "generated_at": now.to_rfc3339(),
        }),
    )
}

fn build_board_settings(
    board: Option<&Value>,
    toggles: Option<&ToggleStore>,
    ctr: &mut ExportCounter,
) -> Result<Value, Response> {
    let browser_in = match board {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => match map.get("browser") {
            None | Some(Value::Null) => None,
            Some(Value::Object(b)) => Some(b),
            Some(_) => return Err(error(400, "invalid_board")),
        },
        Some(_) => return Err(error(400, "invalid_board")),
    };

    let mut browser_kept: BTreeMap<String, String> = BTreeMap::new();
    let mut total = 0usize;
    if let Some(map) = browser_in {
        for (key, val) in map {
            let Some(raw) = val.as_str() else {
                return Err(error(400, "invalid_board"));
            };
            if !BOARD_SETTINGS_KEYS.contains(&key.as_str()) {
                let short: String = key.chars().take(64).collect();
                ctr.skip(format!("board:{short} (not a board setting)"));
                continue;
            }
            let size = raw.len();
            if size > BOARD_VALUE_MAX_BYTES || total.saturating_add(size) > BOARD_TOTAL_MAX_BYTES {
                ctr.skip(format!("board:{key} (over size limit)"));
                continue;
            }
            let sanitized = match serde_json::from_str::<Value>(raw) {
                Ok(parsed) => {
                    let scrubbed = scrub_value(parsed, ctr, 0);
                    serde_json::to_string(&scrubbed).unwrap_or_else(|_| redact_text(raw, ctr))
                }
                Err(_) => redact_text(raw, ctr),
            };
            browser_kept.insert(key.clone(), sanitized);
            total = total.saturating_add(size);
        }
    }

    let mut ordered_browser = Map::new();
    for &key in BOARD_SETTINGS_KEYS {
        if let Some(val) = browser_kept.remove(key) {
            ordered_browser.insert(key.into(), Value::String(val));
        }
    }

    let grid_layout = toggles
        .and_then(|store| store.load().ok())
        .and_then(|state| serde_json::to_value(state).ok())
        .and_then(|v| v.get("grid_layout").cloned())
        .filter(Value::is_array)
        .unwrap_or_else(|| Value::Array(Vec::new()));

    Ok(json!({
        "format": BOARD_SETTINGS_FORMAT,
        "browser": Value::Object(ordered_browser),
        "server": {
            "grid_layout": grid_layout,
        },
    }))
}

fn sanitize_machines(status: &Value) -> Value {
    let fleet = status.get("fleet").and_then(Value::as_object);
    let ok = fleet
        .and_then(|f| f.get("ok"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let nodes = fleet
        .and_then(|f| f.get("nodes"))
        .and_then(Value::as_array)
        .map(|arr| {
            let kept: Vec<Value> = arr
                .iter()
                .filter_map(Value::as_object)
                .map(|node| {
                    let mut out = Map::new();
                    for key in ["host", "os", "online", "last_seen", "is_self"] {
                        out.insert(key.into(), node.get(key).cloned().unwrap_or(Value::Null));
                    }
                    Value::Object(out)
                })
                .collect();
            Value::Array(kept)
        })
        .unwrap_or(Value::Null);
    json!({
        "ok": ok,
        "nodes": nodes,
    })
}

fn list_skills_in_dir(dir: Option<&Path>, cfg: &ExportImportConfig) -> Vec<(String, PathBuf)> {
    let Some(dir) = dir else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let skill_md = path.join("SKILL.md");
        if !skill_md.is_file() || is_path_denied(&skill_md, &cfg.deny_dirs) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        found.push((name, skill_md));
    }
    found.sort_by_key(|a| a.0.to_ascii_lowercase());
    found
}

fn scan_other_glob(
    pattern: &str,
    cfg: &ExportImportConfig,
    ctr: &mut ExportCounter,
) -> Result<Vec<Value>, Response> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() || trimmed.len() > EXPORT_OTHER_GLOB_MAX {
        return Err(error(400, "invalid_other_glob"));
    }
    let normalized = trimmed.replace('\\', "/");
    if normalized.split('/').any(|seg| seg == "..") {
        return Err(error(400, "invalid_other_glob"));
    }

    let mut files: Vec<Value> = Vec::new();
    let mut total = 0usize;

    for root in &cfg.other_roots {
        let Ok(canon_root) = std::fs::canonicalize(root) else {
            continue;
        };
        let root_posix = path_posix(&canon_root);
        let rel = if Path::new(&normalized).is_absolute() {
            let prefix = format!("{}/", root_posix.trim_end_matches('/'));
            if !normalized
                .to_ascii_lowercase()
                .starts_with(&prefix.to_ascii_lowercase())
            {
                continue;
            }
            &normalized[prefix.len()..]
        } else {
            normalized.as_str()
        };
        if rel.is_empty() {
            continue;
        }

        let mut candidates = Vec::new();
        collect_matching_files(&canon_root, &canon_root, rel, &mut candidates, 0);
        candidates.sort();

        for path in candidates {
            if files.len() >= EXPORT_OTHER_MAX_FILES || total >= EXPORT_OTHER_MAX_TOTAL_BYTES {
                ctr.skip("other: file/size cap reached");
                return Ok(files);
            }
            let Ok(rp) = std::fs::canonicalize(&path) else {
                continue;
            };
            let inside = rp.starts_with(&canon_root);
            let allowed_ext = rp
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{}", e.to_ascii_lowercase()))
                .is_some_and(|ext| EXPORT_OTHER_SUFFIXES.contains(&ext.as_str()));
            if !inside || !rp.is_file() || !allowed_ext || is_path_denied(&rp, &cfg.deny_dirs) {
                let fname = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                ctr.skip(format!("other: {fname} (not allowed)"));
                continue;
            }
            let Some(text) = read_text_bounded(&rp, EXPORT_FILE_MAX_BYTES, false, cfg, ctr) else {
                continue;
            };
            total = total.saturating_add(text.len());
            files.push(json!({
                "path": path_posix(&rp),
                "content": text,
            }));
        }
    }

    if files.is_empty() && ctr.skipped.is_empty() {
        ctr.skip("other: no matching files under the allowed folders");
    }
    Ok(files)
}

fn collect_matching_files(
    root: &Path,
    dir: &Path,
    rel_pattern: &str,
    out: &mut Vec<PathBuf>,
    depth: usize,
) {
    if depth > 6 || out.len() >= EXPORT_OTHER_MAX_FILES * 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_matching_files(root, &path, rel_pattern, out, depth + 1);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            let rel_str = path_posix(rel);
            if glob_match(rel_pattern, &rel_str) {
                out.push(path);
            }
        }
    }
}

/// Simple deterministic glob matcher supporting `*`, `?`, and `**` without regex dependencies.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn is_path_denied(path: &Path, deny_dirs: &[PathBuf]) -> bool {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return true;
    }
    let Ok(rp) = std::fs::canonicalize(path) else {
        return true;
    };
    if let Some(name) = rp.file_name().and_then(|n| n.to_str())
        && is_denied_filename(name)
    {
        return true;
    }
    for dir in deny_dirs {
        if let Ok(canon_dir) = std::fs::canonicalize(dir)
            && (rp == canon_dir || rp.starts_with(&canon_dir))
        {
            return true;
        }
    }
    false
}

fn is_denied_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    const DENIED: &[&str] = &[
        "secret",
        "token",
        "credential",
        "password",
        "api_key",
        "api-key",
        "apikey",
        ".env",
        "cookie",
        "oauth",
        "auth",
    ];
    DENIED.iter().any(|needle| lower.contains(needle))
}

fn read_text_bounded(
    path: &Path,
    max_bytes: usize,
    tail: bool,
    cfg: &ExportImportConfig,
    ctr: &mut ExportCounter,
) -> Option<String> {
    if is_path_denied(path, &cfg.deny_dirs) || !path.is_file() {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let size = meta.len() as usize;
    let mut fh = File::open(path).ok()?;
    if tail && size > max_bytes {
        fh.seek(SeekFrom::Start((size - max_bytes) as u64)).ok()?;
    }
    let mut buf = Vec::with_capacity(size.min(max_bytes));
    fh.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if size > max_bytes {
        if tail {
            text = format!("[... head truncated ...]\n{text}");
        } else {
            text.push_str("\n[... truncated ...]");
        }
    }
    Some(redact_text(&text, ctr))
}

fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    const SUFFIXES: &[&str] = &[
        "secret",
        "password",
        "passwd",
        "api_key",
        "api-key",
        "apikey",
        "token",
        "credential",
        "credentials",
        "cookie",
        "authorization",
        "private_key",
        "private-key",
        "privatekey",
    ];
    SUFFIXES.iter().any(|s| lower.ends_with(s))
}

fn scrub_value(value: Value, ctr: &mut ExportCounter, depth: usize) -> Value {
    if depth > SCRUB_MAX_DEPTH {
        return Value::String("[truncated]".into());
    }
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if is_secret_key(&k) && !matches!(v, Value::Bool(_) | Value::Number(_) | Value::Null)
                {
                    out.insert(k, Value::String("[redacted]".into()));
                    ctr.redactions += 1;
                } else {
                    out.insert(k, scrub_value(v, ctr, depth + 1));
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(
            arr.into_iter()
                .map(|v| scrub_value(v, ctr, depth + 1))
                .collect(),
        ),
        Value::String(s) => Value::String(redact_text(&s, ctr)),
        other => other,
    }
}

/// Deterministic zero-regex redaction of API keys, JWTs, bearer/KV secrets, and Tailscale
/// IPv4/IPv6/MagicDNS addresses.
fn redact_text(input: &str, ctr: &mut ExportCounter) -> String {
    let pass1 = redact_key_value_secrets(input, ctr);
    redact_tokens_and_tailnet(&pass1, ctr)
}

fn redact_key_value_secrets(input: &str, ctr: &mut ExportCounter) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    const KEYS: &[&str] = &[
        "authorization",
        "api_key",
        "api-key",
        "apikey",
        "password",
        "passwd",
        "secret",
        "token",
    ];

    while i < bytes.len() {
        let word_start = i == 0 || !is_word_byte(bytes[i - 1]);
        let mut matched_end: Option<(usize, usize)> = None;
        if word_start {
            for &kw in KEYS {
                if lower_bytes[i..].starts_with(kw.as_bytes()) {
                    let after_kw = i + kw.len();
                    if after_kw < bytes.len() && is_word_byte(bytes[after_kw]) {
                        continue;
                    }
                    let mut j = after_kw;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && (bytes[j] == b':' || bytes[j] == b'=') {
                        j += 1;
                        while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                            j += 1;
                        }
                        let val_start = j;
                        if val_start < bytes.len()
                            && !input[val_start..].starts_with("[redacted]")
                        {
                            // Consume optional opening quote and non-delimiter value chars.
                            let mut k = val_start;
                            if k < bytes.len() && (bytes[k] == b'"' || bytes[k] == b'\'') {
                                k += 1;
                            }
                            let content_start = k;
                            while k < bytes.len()
                                && !bytes[k].is_ascii_whitespace()
                                && !matches!(bytes[k], b'"' | b'\'' | b',' | b';')
                            {
                                k += 1;
                            }
                            if k.saturating_sub(content_start) >= 6 {
                                matched_end = Some((val_start, k));
                                break;
                            }
                        }
                    }
                }
            }
        }

        if let Some((prefix_end, val_end)) = matched_end {
            out.push_str(&input[i..prefix_end]);
            out.push_str("[redacted]");
            ctr.redactions += 1;
            i = val_end;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn redact_tokens_and_tailnet(input: &str, ctr: &mut ExportCounter) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let bytes = input.as_bytes();

    while i < bytes.len() {
        let start = i;
        if is_token_char(bytes[i]) {
            while i < bytes.len() && is_token_char(bytes[i]) {
                i += 1;
            }
            let tok = &input[start..i];
            if looks_like_secret_token(tok) || looks_like_tailnet_addr(tok) {
                out.push_str("[redacted]");
                ctr.redactions += 1;
            } else {
                out.push_str(tok);
            }
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/')
}

fn looks_like_secret_token(tok: &str) -> bool {
    if tok.starts_with("sk-") && tok.len() >= 16 {
        return true;
    }
    if (tok.starts_with("ghp_")
        || tok.starts_with("gho_")
        || tok.starts_with("ghu_")
        || tok.starts_with("ghs_")
        || tok.starts_with("github_pat_"))
        && tok.len() >= 16
    {
        return true;
    }
    if tok.starts_with("AIza") && tok.len() >= 24 {
        return true;
    }
    if tok.len() >= 14
        && tok.starts_with("xox")
        && matches!(tok.as_bytes().get(3), Some(b'a' | b'b' | b'p' | b'r' | b's'))
        && tok.as_bytes().get(4) == Some(&b'-')
    {
        return true;
    }
    if tok.starts_with("eyJ") {
        let parts: Vec<&str> = tok.split('.').collect();
        if parts.len() == 3
            && parts[0].len() >= 11
            && parts[1].len() >= 8
            && parts[2].len() >= 6
        {
            return true;
        }
    }
    false
}

fn looks_like_tailnet_addr(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    // MagicDNS hostname (`*.ts.net`, optionally with trailing slash/port stripped).
    let host_part = lower.split(':').next().unwrap_or(&lower);
    let host_part = host_part.trim_end_matches('/');
    if host_part.ends_with(".ts.net") && host_part.len() > ".ts.net".len() {
        return true;
    }
    // Tailscale IPv6 ULA (`fd7a:115c:a1e0:...`).
    if lower.starts_with("fd7a:115c:a1e0:") {
        return true;
    }
    // Tailscale IPv4 CGNAT (`100.64.0.0/10`, optional `/prefix`).
    let ip_part = lower.split('/').next().unwrap_or(&lower);
    let octets: Vec<&str> = ip_part.split('.').collect();
    if octets.len() == 4
        && let (Ok(a), Ok(b), Ok(_c), Ok(_d)) = (
            octets[0].parse::<u8>(),
            octets[1].parse::<u8>(),
            octets[2].parse::<u8>(),
            octets[3].parse::<u8>(),
        )
        && a == 100
        && (64..=127).contains(&b)
    {
        return true;
    }
    false
}

fn title_case_section(section: &str) -> String {
    section
        .split('_')
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn md_fence(text: &str, lang: &str) -> String {
    let mut fence = "```".to_owned();
    while text.contains(&fence) {
        fence.push('`');
    }
    format!("{fence}{lang}\n{}\n{fence}", text.trim_end())
}

fn md_cell(value: &str) -> String {
    value.replace('|', "\\|").replace('\n', " ").trim().to_owned()
}

fn path_posix(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn system_time_to_rfc3339(ts: std::time::SystemTime) -> Option<String> {
    let dur = ts.duration_since(std::time::UNIX_EPOCH).ok()?;
    let dt = DateTime::<Utc>::from_timestamp(dur.as_secs() as i64, dur.subsec_nanos())?;
    Some(dt.to_rfc3339())
}

#[cfg(test)]
mod diagnostics_fail_closed_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{BearerToken, route_with_live_services};
    use std::sync::Arc;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn auth_hdr() -> String {
        format!("Authorization: Bearer {TOKEN}\r\n")
    }

    fn http_post(target: &str, body: &[u8], extra_hdrs: &str) -> Vec<u8> {
        format!(
            "POST {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra_hdrs}\r\n",
            body.len()
        )
        .into_bytes()
        .into_iter()
        .chain(body.iter().copied())
        .collect()
    }

    fn http_get(target: &str, extra_hdrs: &str) -> Vec<u8> {
        format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n{extra_hdrs}\r\n").into_bytes()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fw-export-import-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn routes_require_auth_post_method_and_no_query() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();

        for path in [
            EXPORT_CONFIGS_MD_PATH,
            EXPORT_INFO_PATH,
            IMPORT_SERVICE_PATH,
        ] {
            let unauth =
                route_with_live_services(&http_post(path, b"{}", ""), &snap, None, Some(&token), Utc::now());
            assert_eq!(unauth.status, 401, "path={path}");

            let get_resp = route_with_live_services(
                &http_get(path, &auth_hdr()),
                &snap,
                None,
                Some(&token),
                Utc::now(),
            );
            assert_eq!(get_resp.status, 405, "path={path}");

            let query_resp = route_with_live_services(
                &http_post(&format!("{path}?x=1"), b"{}", &auth_hdr()),
                &snap,
                None,
                Some(&token),
                Utc::now(),
            );
            assert_eq!(query_resp.status, 400, "path={path}");
        }
    }

    #[test]
    fn export_configs_md_renders_sections_redacts_secrets_and_filters_board() {
        let root = temp_dir("configs-md");
        let skills_dir = root.join("skills");
        std::fs::create_dir_all(skills_dir.join("deploy")).unwrap();
        std::fs::write(
            skills_dir.join("deploy/SKILL.md"),
            "Use token=supersecret12345 and host dev-host.tailnet-demo.ts.net\n```sh\necho hi\n```\n",
        )
        .unwrap();

        let cfg = ExportImportConfig {
            skills_dir: Some(skills_dir),
            hook_modules: vec![(
                "Guard".into(),
                "guard".into(),
                true,
                "Blocks unsafe paths".into(),
            )],
            ..Default::default()
        };
        let services = LiveServices::new().with_export_import(Arc::new(cfg));
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();

        let body = json!({
            "sections": ["board_settings", "skills", "hooks"],
            "board": {
                "browser": {
                    "fw_live_prefs": r#"{"theme":"glass","api_key":"sk-abcdef1234567890"}"#,
                    "evil_key": "ignored"
                }
            }
        });
        {
            let path = EXPORT_CONFIGS_MD_PATH;
            let resp = route_with_live_services(
                &http_post(path, body.to_string().as_bytes(), &auth_hdr()),
                &snap,
                Some(&services),
                Some(&token),
                Utc::now(),
            );
            assert_eq!(resp.status, 200, "path={path}");
            let payload: Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(payload["ok"], true);
            assert_eq!(payload["mime"], "text/markdown");
            // Canonical section ordering preserved.
            assert_eq!(
                payload["sections"],
                json!(["skills", "hooks", "board_settings"])
            );
            let md = payload["content"].as_str().unwrap();
            assert!(md.contains("## Skills"));
            assert!(md.contains("````markdown")); // dynamic fence avoids inner ```
            assert!(!md.contains("supersecret12345"));
            assert!(!md.contains("dev-host.tailnet-demo.ts.net"));
            assert!(!md.contains("sk-abcdef1234567890"));
            assert!(md.contains("[redacted]"));
            assert!(md.contains("fw-board-settings/1"));
            assert!(payload["redactions"].as_u64().unwrap() >= 3);
            assert!(
                payload["skipped"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v.as_str().unwrap().contains("board:evil_key"))
            );
        }

        // Invalid section -> 400
        let bad = route_with_live_services(
            &http_post(
                EXPORT_CONFIGS_MD_PATH,
                br#"{"sections":["bogus"]}"#,
                &auth_hdr(),
            ),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(bad.status, 400);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn export_info_strips_machine_ips_redacts_tailnet_and_guards_other_glob() {
        let root = temp_dir("info");
        let allowed_root = root.join("allowed");
        let denied_dir = allowed_root.join("secrets");
        std::fs::create_dir_all(&denied_dir).unwrap();
        std::fs::write(
            allowed_root.join("notes.md"),
            "Peer 100.100.42.7 and fd7a:115c:a1e0::1234 key AIzaSyD12345678901234567890",
        )
        .unwrap();
        std::fs::write(denied_dir.join("leak.md"), "should never appear").unwrap();
        std::fs::write(allowed_root.join("api_token.md"), "denied by filename").unwrap();

        let cfg = ExportImportConfig {
            other_roots: vec![allowed_root.clone()],
            deny_dirs: vec![denied_dir],
            ..Default::default()
        };
        let services = LiveServices::new().with_export_import(Arc::new(cfg));
        let status = json!({
            "fleet": {
                "ok": true,
                "nodes": [{
                    "host": "dev-host",
                    "os": "windows",
                    "online": true,
                    "last_seen": "2026-12-08T12:00:00Z",
                    "is_self": true,
                    "ip": "100.64.1.2",
                    "dns_name": "dev-host.tailnet-demo.ts.net"
                }]
            }
        });
        let providers = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();

        let body = json!({
            "sections": ["machines", "pipeline"],
            "pipeline": ["other"],
            "other_glob": "*.md"
        });
        let resp = route_with_live_services(
            &http_post(EXPORT_INFO_PATH, body.to_string().as_bytes(), &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let payload: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["mime"], "application/json");
        let content_str = payload["content"].as_str().unwrap();
        assert!(!content_str.contains("100.64.1.2"));
        assert!(!content_str.contains("100.100.42.7"));
        assert!(!content_str.contains("fd7a:115c:a1e0::1234"));
        assert!(!content_str.contains("AIzaSyD12345678901234567890"));
        assert!(!content_str.contains("should never appear"));
        assert!(!content_str.contains("denied by filename"));
        let bundle: Value = serde_json::from_str(content_str).unwrap();
        assert_eq!(bundle["machines"]["nodes"][0]["host"], "dev-host");
        assert!(bundle["machines"]["nodes"][0].get("ip").is_none());
        assert_eq!(
            bundle["pipeline"]["other"]["files"].as_array().unwrap().len(),
            1
        );

        // Traversal glob rejected with 400
        let trav = route_with_live_services(
            &http_post(
                EXPORT_INFO_PATH,
                br#"{"sections":["pipeline"],"pipeline":["other"],"other_glob":"../escape/*.md"}"#,
                &auth_hdr(),
            ),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(trav.status, 400);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn import_service_scans_skills_and_agent_file_read_only() {
        let root = temp_dir("import");
        let fw_skills = root.join("fw-skills");
        let claude_skills = root.join("claude-skills");
        std::fs::create_dir_all(fw_skills.join("deploy")).unwrap();
        std::fs::write(fw_skills.join("deploy/SKILL.md"), "# deploy").unwrap();
        std::fs::create_dir_all(claude_skills.join("deploy")).unwrap();
        std::fs::write(claude_skills.join("deploy/SKILL.md"), "# deploy").unwrap();
        std::fs::create_dir_all(claude_skills.join("review")).unwrap();
        std::fs::write(claude_skills.join("review/SKILL.md"), "# review").unwrap();
        let claude_md = root.join("CLAUDE.md");
        std::fs::write(&claude_md, "# Rules").unwrap();

        let mut service_skill_dirs = BTreeMap::new();
        service_skill_dirs.insert("claude".into(), claude_skills);
        let mut service_agent_files = BTreeMap::new();
        service_agent_files.insert("claude".into(), claude_md);

        let cfg = ExportImportConfig {
            skills_dir: Some(fw_skills),
            service_skill_dirs,
            service_agent_files,
            ..Default::default()
        };
        let services = LiveServices::new().with_export_import(Arc::new(cfg));
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();

        {

            let path = IMPORT_SERVICE_PATH;
            let resp = route_with_live_services(
                &http_post(path, br#"{"service":"claude"}"#, &auth_hdr()),
                &snap,
                Some(&services),
                Some(&token),
                Utc::now(),
            );
            assert_eq!(resp.status, 200, "path={path}");
            let payload: Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(payload["ok"], true);
            assert_eq!(payload["service"], "claude");
            let items = payload["items"].as_array().unwrap();
            assert_eq!(items.len(), 3);
            assert_eq!(items[0]["title"], "deploy");
            assert_eq!(items[0]["reason"], "already in Fleet Watch's skill list");
            assert_eq!(items[1]["title"], "review");
            assert_eq!(
                items[1]["reason"],
                "copy the folder into Fleet Watch's skills folder to add it"
            );
            assert_eq!(items[2]["kind"], "agent_file");
            assert_eq!(items[2]["title"], "CLAUDE.md");
        }

        // Unknown service rejected with 400
        let bad = route_with_live_services(
            &http_post(IMPORT_SERVICE_PATH, br#"{"service":"evil"}"#, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(bad.status, 400);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn diagnostics_export_requires_auth_post_and_valid_payload() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();

        let no_token = route_with_live_services(
            &http_post(DIAGNOSTICS_EXPORT_PATH, b"{}", ""),
            &snap,
            None,
            None,
            Utc::now(),
        );
        assert_eq!(no_token.status, 401);

        let unauth = route_with_live_services(
            &http_post(DIAGNOSTICS_EXPORT_PATH, b"{}", ""),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(unauth.status, 401);

        let get_resp = route_with_live_services(
            &http_get(DIAGNOSTICS_EXPORT_PATH, &auth_hdr()),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(get_resp.status, 405);

        let query_resp = route_with_live_services(
            &http_post(&format!("{DIAGNOSTICS_EXPORT_PATH}?x=1"), b"{}", &auth_hdr()),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(query_resp.status, 400);

        let bad_body = route_with_live_services(
            &http_post(
                DIAGNOSTICS_EXPORT_PATH,
                br#"{"output":"/tmp/escape.zip"}"#,
                &auth_hdr(),
            ),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(bad_body.status, 400);

        let unconfigured = route_with_live_services(
            &http_post(DIAGNOSTICS_EXPORT_PATH, b"{}", &auth_hdr()),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(unconfigured.status, 503);
    }

    #[test]
    fn diagnostics_export_builds_redacted_bounded_zip_without_secrets_or_personal_paths() {
        let root = temp_dir("diagnostics-export");
        let skill = root.join("skill");
        std::fs::create_dir_all(skill.join("daemon")).unwrap();

        let pem = concat!(
            "-----BEGIN ",
            "PRIVATE KEY-----\nMIIBVQIBADANBgkqhkiG9w0\n-----END ",
            "PRIVATE KEY-----"
        );
        let fake_sk = concat!("sk-", "secret1234567890abcdef");
        let fake_ghp1 = concat!("ghp_", "1234567890abcdef123456");
        let fake_ghp2 = concat!("ghp_", "abcdef1234567890abcdef");
        let fake_bearer = concat!("Bearer ", "topsecretbearertoken999");
        let fake_win_home = format!(r"C:\Users\{}\Documents\secret.txt", "example");
        let fake_unix_home = format!("/home/{}/.config/fleet-watch", "example");
        let fake_mac_home = format!("/Users/{}/Library/Application Support", "example");
        let mut cfg_obj = Map::new();
        cfg_obj.insert("meters".into(), json!(["claude"]));
        cfg_obj.insert(concat!("api", "_key").into(), json!(fake_sk));
        cfg_obj.insert("auth_header".into(), json!(fake_bearer));
        cfg_obj.insert("pem".into(), json!(pem));
        cfg_obj.insert("home_win".into(), json!(fake_win_home));
        cfg_obj.insert("home_unix".into(), json!(fake_unix_home));
        cfg_obj.insert("home_mac".into(), json!(fake_mac_home));
        cfg_obj.insert("tailnet".into(), json!("devbox.tailnet-example.ts.net 100.64.12.34"));
        std::fs::write(skill.join("config.json"), Value::Object(cfg_obj).to_string()).unwrap();
        std::fs::write(
            skill.join("daemon/status.json"),
            json!({
                "version": "0.9.1",
                "note": format!("installed at {} with {fake_ghp1}", skill.display()),
            })
            .to_string(),
        )
        .unwrap();
        // Oversized install.json must be skipped_too_large.
        std::fs::write(
            skill.join("daemon/install.json"),
            vec![b' '; DIAGNOSTICS_MAX_FILE_BYTES + 16],
        )
        .unwrap();
        // Events tail with secret token.
        std::fs::write(
            skill.join("daemon/events.jsonl"),
            format!("{{\"event\":\"poll\",\"token\":\"{fake_ghp2}\"}}\n"),
        )
        .unwrap();
        std::fs::write(skill.join("VERSION"), b"0.9.1\n").unwrap();

        let services = LiveServices::new().with_skill_dir(&skill);
        let (status, providers) = (json!({"version": "0.9.1"}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let now = Utc::now();

        let resp = route_with_live_services(
            &http_post(DIAGNOSTICS_EXPORT_PATH, b"{}", &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            now,
        );
        assert_eq!(resp.status, 200);
        let payload: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(payload["schema_version"], SCHEMA_VERSION);
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["schema"], DIAGNOSTICS_SCHEMA_VERSION);
        assert_eq!(payload["included_count"], 4);
        assert_eq!(payload["skipped_count"], 1);
        assert_eq!(payload["missing_count"], 0);
        assert!(payload["redactions"].as_u64().unwrap() > 0);

        let b64 = payload["zip_base64"].as_str().unwrap();
        // Decode base64 and verify length + SHA-256 + PKZIP magic header.
        let zip_bytes = decode_test_base64(b64);
        assert_eq!(zip_bytes.len() as u64, payload["zip_bytes"].as_u64().unwrap());
        assert_eq!(
            hex::encode(Sha256::digest(&zip_bytes)),
            payload["sha256"].as_str().unwrap()
        );
        assert!(zip_bytes.starts_with(b"PK\x03\x04"));

        // Decompress every member in the ZIP and verify zero secrets/personal paths leaked.
        let decompressed = extract_test_zip_members(&zip_bytes);
        assert!(decompressed.contains_key("files/config.json"));
        assert!(decompressed.contains_key("files/daemon/status.json"));
        assert!(decompressed.contains_key("files/daemon/events.jsonl"));
        assert!(decompressed.contains_key("files/VERSION"));
        assert!(decompressed.contains_key("metadata.json"));
        assert!(decompressed.contains_key("manifest.json"));
        assert!(!decompressed.contains_key("files/daemon/install.json"));

        let all_text: String = decompressed
            .values()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        for forbidden in [
            fake_sk,
            "topsecretbearertoken999",
            "MIIBVQIBADANBgkqhkiG9w0",
            concat!("PRIVATE ", "KEY"),
            "example",
            "tailnet-example.ts.net",
            "100.64.12.34",
            fake_ghp1,
            fake_ghp2,
            &skill.to_string_lossy(),
        ] {
            assert!(
                !all_text.contains(forbidden),
                "diagnostics zip leaked forbidden substring: {forbidden}"
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    fn decode_test_base64(s: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let mut acc = 0u32;
        let mut bits = 0u32;
        for b in s.bytes() {
            if b == b'=' {
                break;
            }
            let val = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => panic!("invalid base64 byte {b}"),
            };
            acc = (acc << 6) | u32::from(val);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
                acc &= (1 << bits) - 1;
            }
        }
        out
    }

    fn extract_test_zip_members(archive: &[u8]) -> BTreeMap<String, Vec<u8>> {
        use flate2::read::DeflateDecoder;
        let mut members = BTreeMap::new();
        let mut pos = 0usize;
        while pos + 30 <= archive.len() {
            let sig = u32::from_le_bytes(archive[pos..pos + 4].try_into().unwrap());
            if sig != ZIP_LOCAL_FILE_HEADER_SIG {
                break;
            }
            let comp_len = u32::from_le_bytes(archive[pos + 18..pos + 22].try_into().unwrap()) as usize;
            let name_len = u16::from_le_bytes(archive[pos + 26..pos + 28].try_into().unwrap()) as usize;
            let extra_len = u16::from_le_bytes(archive[pos + 28..pos + 30].try_into().unwrap()) as usize;
            let name_start = pos + 30;
            let data_start = name_start + name_len + extra_len;
            let name = String::from_utf8(archive[name_start..name_start + name_len].to_vec()).unwrap();
            let comp = &archive[data_start..data_start + comp_len];
            let mut decoder = DeflateDecoder::new(comp);
            let mut plain = Vec::new();
            decoder.read_to_end(&mut plain).unwrap();
            members.insert(name, plain);
            pos = data_start + comp_len;
        }
        members
    }
}
