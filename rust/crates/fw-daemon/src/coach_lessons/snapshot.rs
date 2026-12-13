use super::parse::load_existing_file;
use super::store::is_sqlite_path;
use super::*;
use crate::http::{Head, Response, SCHEMA_VERSION, error, json_response};
use crate::storage::{
    invalid, read, regular_exists_no_follow, verify_dir_no_reparse, verify_parent_no_reparse,
};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Component, Path, PathBuf};

/// Supported values for the optional `?state=` query filter on `GET /v1/coach/lessons`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LessonStateFilter {
    Active,
    Approved,
    L2Pending,
}

impl LessonStateFilter {
    /// Parse a `?state=` query value (`active`, `approved`, `l2_pending`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "active" => Some(Self::Active),
            "approved" => Some(Self::Approved),
            "l2_pending" => Some(Self::L2Pending),
            _ => None,
        }
    }

    /// Canonical lowercase state string for this filter.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Approved => "approved",
            Self::L2Pending => "l2_pending",
        }
    }
}

/// Bounded, secret-redacted projection of a single Coach Loop lesson.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoachLessonView {
    pub id: String,
    pub title: String,
    pub claim: String,
    pub category: String,
    pub tier: String,
    pub state: String,
    pub nodes: Vec<String>,
    pub note: Option<String>,
}

/// Read-only projection of the local Coach Loop lesson store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoachLessonsSnapshot {
    pub schema_version: u8,
    pub available: bool,
    pub active_count: Option<usize>,
    pub approved_count: Option<usize>,
    pub pending_l2_count: Option<usize>,
    pub lessons: Vec<CoachLessonView>,
    pub pending_l2: Vec<CoachLessonView>,
}

impl CoachLessonsSnapshot {
    /// Fail-closed snapshot for a missing store: `available: false` and `null` counts
    /// so unavailable data is never coerced to zero.
    #[must_use]
    pub const fn unavailable() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            available: false,
            active_count: None,
            approved_count: None,
            pending_l2_count: None,
            lessons: Vec::new(),
            pending_l2: Vec::new(),
        }
    }
}

/// Validate the optional query string for `GET`/`HEAD /v1/coach/lessons`.
///
/// Accepts absent/empty query or a single `state=active|approved|l2_pending`.
pub fn parse_query(query: Option<&str>) -> Result<Option<LessonStateFilter>, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok(None);
    }
    let mut state = None;
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if name != "state" {
            return Err("unknown_query_parameter");
        }
        let parsed = LessonStateFilter::parse(value).ok_or("invalid_state")?;
        if state.replace(parsed).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    Ok(state)
}

/// Handle `GET` or `HEAD /v1/coach/lessons` after bearer auth and method preflight.
pub(crate) fn respond(
    head: &Head<'_>,
    rw: Option<(&Path, &Path)>,
    fw_dir: Option<&Path>,
    explicit_path: Option<&Path>,
) -> Response {
    let filter = match parse_query(head.query) {
        Ok(filter) => filter,
        Err(code) => return error(400, code),
    };
    let result = if let Some(path) = explicit_path {
        load_snapshot_from_path(path, filter)
    } else if let Some((daemon_dir, skill_dir)) = rw {
        load_snapshot_for_dirs_with_fw(daemon_dir, skill_dir, fw_dir, filter)
    } else if let Some(fw) = fw_dir {
        load_sqlite_snapshot_in_dir(fw, filter)
            .map(|opt| opt.unwrap_or_else(CoachLessonsSnapshot::unavailable))
    } else {
        return error(503, "coach_lessons_unavailable");
    };
    match result {
        Ok(snapshot) => {
            let value =
                serde_json::to_value(&snapshot).expect("serializable coach lessons snapshot");
            json_response(200, &value)
        }
        Err(_) => error(503, "coach_lessons_unavailable"),
    }
}

fn find_sqlite_store_in_dir(base_dir: &Path) -> io::Result<Option<PathBuf>> {
    if base_dir.as_os_str().is_empty()
        || base_dir
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(invalid("invalid coach lessons directory"));
    }
    verify_dir_no_reparse(base_dir)?;
    let lessons_dir = base_dir.join(DEFAULT_SQLITE_SUBDIR);
    verify_dir_no_reparse(&lessons_dir)?;
    let nested_db = lessons_dir.join(DEFAULT_SQLITE_STORE_FILE);
    if regular_exists_no_follow(&nested_db)? {
        return Ok(Some(nested_db));
    }
    let direct_db = base_dir.join(DEFAULT_SQLITE_STORE_FILE);
    if regular_exists_no_follow(&direct_db)? {
        return Ok(Some(direct_db));
    }
    Ok(None)
}

pub(super) fn sqlite_store_exists_in_dir(base_dir: &Path) -> io::Result<bool> {
    find_sqlite_store_in_dir(base_dir).map(|opt| opt.is_some())
}

/// Read a Coach Loop snapshot from a `lessons/lessons.sqlite3` store under
/// `base_dir`, returning `Ok(None)` when missing and failing closed on redirects
/// or corrupt SQLite/event data.
pub(crate) fn load_sqlite_snapshot_in_dir(
    base_dir: &Path,
    filter: Option<LessonStateFilter>,
) -> io::Result<Option<CoachLessonsSnapshot>> {
    let Some(db_path) = find_sqlite_store_in_dir(base_dir)? else {
        return Ok(None);
    };
    read_sqlite_snapshot(&db_path, filter).map(Some)
}

fn read_sqlite_snapshot(
    db_path: &Path,
    filter: Option<LessonStateFilter>,
) -> io::Result<CoachLessonsSnapshot> {
    let doc = fw_core::coach_sqlite::read(db_path, MAX_STORE_BYTES)
        .map_err(|_| invalid("unreadable or corrupt coach lessons sqlite store"))?;
    let events = doc["events"]
        .as_array()
        .filter(|rows| rows.len() <= MAX_COACH_SQLITE_EVENTS)
        .ok_or_else(|| invalid("missing or oversized coach event log"))?;
    snapshot_from_event_values(events, filter)
}

/// Load a read-only [`CoachLessonsSnapshot`] from `path`.
///
/// Returns `Ok(CoachLessonsSnapshot::unavailable())` when `path` does not exist
/// under a clean (non-redirected) parent directory. Fails closed on symlinks,
/// Windows reparse points, non-regular files, oversized files, or corrupt data.
pub fn load_snapshot_from_path(
    path: &Path,
    filter: Option<LessonStateFilter>,
) -> io::Result<CoachLessonsSnapshot> {
    verify_parent_no_reparse(path)?;
    if !regular_exists_no_follow(path)? {
        return Ok(CoachLessonsSnapshot::unavailable());
    }
    if is_sqlite_path(path) {
        return read_sqlite_snapshot(path, filter);
    }
    load_existing_file(path, filter)
}

/// Resolve and load the Coach lessons store from `skill_dir`/`daemon_dir`.
///
/// Checks an optional `coach_lessons.snapshot_path` (or `coach_lessons_path`) in
/// `<skill_dir>/config.json` first, otherwise probes `coach-lessons.json` and
/// `coach-lessons.jsonl` in `daemon_dir` and `skill_dir`, and falls back to
/// `lessons/lessons.sqlite3` when JSON/JSONL files are absent. Any symlink or
/// Windows reparse point along a probed path fails closed with an error.
pub fn load_snapshot_for_dirs(
    daemon_dir: &Path,
    skill_dir: &Path,
    filter: Option<LessonStateFilter>,
) -> io::Result<CoachLessonsSnapshot> {
    load_snapshot_for_dirs_with_fw(daemon_dir, skill_dir, None, filter)
}

fn load_snapshot_for_dirs_with_fw(
    daemon_dir: &Path,
    skill_dir: &Path,
    fw_dir: Option<&Path>,
    filter: Option<LessonStateFilter>,
) -> io::Result<CoachLessonsSnapshot> {
    verify_dir_no_reparse(skill_dir)?;
    if let Some(configured) = configured_snapshot_path(skill_dir)? {
        return load_snapshot_from_path(&configured, filter);
    }
    verify_dir_no_reparse(daemon_dir)?;
    for dir in [daemon_dir, skill_dir] {
        for name in DEFAULT_SNAPSHOT_FILES {
            let candidate = dir.join(name);
            if regular_exists_no_follow(&candidate)? {
                return load_existing_file(&candidate, filter);
            }
        }
    }
    for dir in [skill_dir, daemon_dir] {
        if let Some(snap) = load_sqlite_snapshot_in_dir(dir, filter)? {
            return Ok(snap);
        }
    }
    if let Some(fw) = fw_dir
        && fw != skill_dir
        && fw != daemon_dir
        && let Some(snap) = load_sqlite_snapshot_in_dir(fw, filter)?
    {
        return Ok(snap);
    }
    Ok(CoachLessonsSnapshot::unavailable())
}

pub(super) fn configured_snapshot_path(skill_dir: &Path) -> io::Result<Option<PathBuf>> {
    let config_path = skill_dir.join("config.json");
    if !regular_exists_no_follow(&config_path)? {
        return Ok(None);
    }
    let limits = Limits::default();
    let bytes = read(&config_path, limits.max_bytes)?;
    let config = parse_strict(&bytes, limits).map_err(|_| invalid("invalid skill config.json"))?;
    let raw = [
        config
            .get("coach_lessons")
            .and_then(|v| v.get("snapshot_path")),
        config.get("coach_lessons_path"),
        config
            .get("workflow_rules")
            .and_then(|v| v.get("coach"))
            .and_then(|v| v.get("snapshot_path")),
    ]
    .into_iter()
    .flatten()
    .find(|v| !v.is_null());
    let Some(raw) = raw else {
        return Ok(None);
    };
    let Some(path_str) = raw.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(invalid(
            "coach_lessons snapshot_path must be a non-empty string",
        ));
    };
    if path_str.contains('\0') {
        return Err(invalid("coach_lessons snapshot_path contains NUL"));
    }
    let path = Path::new(path_str);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(invalid(
            "coach_lessons snapshot_path must not traverse parent directories",
        ));
    }
    if path.is_absolute() {
        return Ok(Some(path.to_path_buf()));
    }
    if path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_))) {
        return Err(invalid(
            "coach_lessons snapshot_path must not be drive-relative",
        ));
    }
    Ok(Some(skill_dir.join(path)))
}

pub(super) fn project_snapshot(
    all_lessons: Vec<CoachLessonView>,
    filter: Option<LessonStateFilter>,
) -> CoachLessonsSnapshot {
    let mut active_count = 0usize;
    let mut approved_count = 0usize;
    let mut pending_l2_count = 0usize;
    let mut pending_l2 = Vec::new();
    let mut filtered = Vec::new();

    for lesson in all_lessons {
        match lesson.state.as_str() {
            "active" => active_count += 1,
            "approved" => approved_count += 1,
            "l2_pending" => {
                pending_l2_count += 1;
                pending_l2.push(lesson.clone());
            }
            _ => {}
        }
        if filter.is_none_or(|f| lesson.state == f.as_str()) {
            filtered.push(lesson);
        }
    }

    CoachLessonsSnapshot {
        schema_version: SCHEMA_VERSION,
        available: true,
        active_count: Some(active_count),
        approved_count: Some(approved_count),
        pending_l2_count: Some(pending_l2_count),
        lessons: cap_tail(filtered),
        pending_l2: cap_tail(pending_l2),
    }
}

fn cap_tail(mut items: Vec<CoachLessonView>) -> Vec<CoachLessonView> {
    if items.len() > MAX_LESSONS {
        let start = items.len() - MAX_LESSONS;
        items.drain(..start);
    }
    items
}
