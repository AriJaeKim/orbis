//! Portable preferences are a closed, typed subset of config.json. Never copy
//! arbitrary strings, paths, provider records, nested objects or user-defined keys.
use crate::{
    default_skill_dir, invalid_args, json_strict, ok_out,
    path_safety::{self, ReadErrorKind},
    take_value, CliOutput, EXIT_INVALID_ARGS, EXIT_REFUSED, EXIT_RUNTIME,
};
use chrono::{DateTime, Utc};
use fw_core::{daemon_fs, secrets, storage::VerifiedDir};
use serde_json::{json, Map, Value};
use std::{
    io,
    path::{Path, PathBuf},
};

const VERSION: u64 = 1;
const MAX_BYTES: usize = 1024 * 1024;
const HELP: &str = "Usage: fleet-watch config export [--output NEW_FILE] [--skill-dir DIR] [--json]
       fleet-watch config import FILE [--dry-run] [--skill-dir DIR] [--json]

Export reset_weekday, reset_hour, work_days, auto_reset, interval_s, remind_min,
meter_max_age_min and toast from config.json. Import merges only those fields.
Preview with --dry-run before applying. Omitted settings stay unchanged.";

type Object = Map<String, Value>;
type Result<T> = std::result::Result<T, (i32, &'static str)>;
const BAD_BUNDLE: (i32, &str) = (
    EXIT_INVALID_ARGS,
    "invalid or unsupported portable config bundle",
);
const BAD_PATH: (i32, &str) = (
    EXIT_INVALID_ARGS,
    "expected a safe regular file of at most 1 MiB",
);

fn io_error(error: io::Error) -> (i32, &'static str) {
    match error.kind() {
        io::ErrorKind::PermissionDenied => (EXIT_REFUSED, "config access denied"),
        io::ErrorKind::AlreadyExists => (EXIT_INVALID_ARGS, "output already exists"),
        _ => (EXIT_RUNTIME, "config I/O failed"),
    }
}

fn portable(key: &str, v: &Value) -> bool {
    if secrets::is_forbidden_secret_field(key) {
        return false;
    }
    match key {
        "toast" | "auto_reset" => v.is_boolean(),
        "reset_hour" => v.as_u64().is_some_and(|n| n < 24),
        "reset_weekday" => v.as_u64().is_some_and(|n| n < 7),
        "work_days" => v.as_array().is_some_and(|days| {
            (1..=7).contains(&days.len())
                && days
                    .iter()
                    .enumerate()
                    .all(|(i, d)| d.as_u64().is_some_and(|n| n < 7) && !days[..i].contains(d))
        }),
        "interval_s" | "remind_min" | "meter_max_age_min" => {
            v.as_f64().is_some_and(|n| n.is_finite() && n > 0.0)
        }
        _ => false,
    }
}

fn load(path: &Path) -> Result<Object> {
    match path_safety::read_bytes_safe(path, None, MAX_BYTES) {
        Ok(bytes) => json_strict::parse_object_strict(&bytes)
            .map_err(|_| (EXIT_INVALID_ARGS, "invalid config.json")),
        Err(ReadErrorKind::Missing) => Ok(Object::new()),
        Err(_) => Err(BAD_PATH),
    }
}

fn export(path: &Path, output: Option<&Path>) -> Result<Value> {
    let mut settings = load(path)?;
    settings.retain(|key, value| portable(key, value));
    let bundle = json!({"schema_version": VERSION, "exported_at": Utc::now().to_rfc3339(), "settings": settings});
    if let Some(out) = output {
        let (safe, _) = path_safety::prepare_safe_path(out, false).map_err(|_| BAD_PATH)?;
        let parent = safe.parent().ok_or(BAD_PATH)?;
        let name = safe.file_name().and_then(|s| s.to_str()).ok_or(BAD_PATH)?;
        let dir = VerifiedDir::strict(parent).map_err(io_error)?;
        if !dir
            .create_exclusive(name, format!("{bundle:#}\n").as_bytes())
            .map_err(io_error)?
        {
            return Err((EXIT_INVALID_ARGS, "output already exists"));
        }
    }
    Ok(bundle)
}

fn settings(path: &Path) -> Result<Object> {
    let bytes = path_safety::read_bytes_safe(path, None, MAX_BYTES).map_err(|_| BAD_PATH)?;
    let mut root = json_strict::parse_object_strict(&bytes).map_err(|_| BAD_BUNDLE)?;
    // Accept redirected --json output only when it is exactly our success envelope.
    if let Some(data) = root.get("data") {
        if crate::output::envelope("config", crate::EXIT_OK, data.clone(), "")
            != Value::Object(root.clone())
        {
            return Err(BAD_BUNDLE);
        }
        root = data.as_object().ok_or(BAD_BUNDLE)?.clone();
    }
    if root.len() != 3
        || root.get("schema_version").and_then(Value::as_u64) != Some(VERSION)
        || root
            .get("exported_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .is_none()
    {
        return Err(BAD_BUNDLE);
    }
    let Some(Value::Object(values)) = root.remove("settings") else {
        return Err(BAD_BUNDLE);
    };
    if !values.iter().all(|(k, v)| portable(k, v)) {
        return Err(BAD_BUNDLE);
    }
    Ok(values)
}

fn import(path: &Path, input: &Path, dry_run: bool) -> Result<Value> {
    let values = settings(input)?;
    // Share the daemon's config writer lock. A preview never even creates a lock file.
    let _lock = if dry_run {
        None
    } else {
        Some(daemon_fs::store_lock(&path.with_file_name("config.json.lock")).map_err(io_error)?)
    };
    let mut current = load(path)?;
    let mut changes = Vec::new();
    for (key, after) in values {
        let before = current.get(&key);
        if before == Some(&after) {
            continue;
        }
        if before.is_some_and(|v| !v.is_null() && !portable(&key, v)) {
            return Err((
                EXIT_INVALID_ARGS,
                "invalid local preference, cannot display a safe diff",
            ));
        }
        changes.push(json!({"key":key, "op":if before.is_some() {"replace"} else {"add"}, "before":before, "after":after}));
        current.insert(key, after);
    }
    if !changes.is_empty() {
        let mut bytes = serde_json::to_vec_pretty(&current).map_err(|_| BAD_BUNDLE)?;
        bytes.push(b'\n');
        if bytes.len() > MAX_BYTES {
            return Err(BAD_PATH);
        }
        if !dry_run {
            daemon_fs::atomic_private(path, &bytes).map_err(io_error)?;
        }
    }
    Ok(json!({"dry_run":dry_run, "changes":changes}))
}

fn execute(args: &[String]) -> Result<Value> {
    let usage = (EXIT_INVALID_ARGS, HELP);
    let (action, rest) = args.split_first().ok_or(usage)?;
    let mut dir = None;
    let mut file = None;
    let mut dry_run = false;
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        match arg {
            "--skill-dir" if dir.is_none() => {
                dir = Some(PathBuf::from(
                    take_value(rest, &mut i, arg).map_err(|_| usage)?,
                ))
            }
            "--output" if action == "export" && file.is_none() => {
                file = Some(Path::new(take_value(rest, &mut i, arg).map_err(|_| usage)?))
            }
            "--dry-run" if action == "import" && !dry_run => dry_run = true,
            s if action == "import" && !s.starts_with('-') && !s.is_empty() && file.is_none() => {
                file = Some(Path::new(s))
            }
            _ => return Err(usage),
        }
        i += 1;
    }
    let dir = dir.unwrap_or_else(default_skill_dir);
    let (root, _) = path_safety::prepare_safe_path(&dir, true).map_err(|_| BAD_PATH)?;
    let path = root.join("config.json");
    match action.as_str() {
        "export" => export(&path, file),
        "import" => import(&path, file.ok_or(usage)?, dry_run),
        _ => Err(usage),
    }
}

pub(crate) fn run(args: &[String]) -> CliOutput {
    if args.iter().any(|s| matches!(s.as_str(), "-h" | "--help")) {
        return ok_out(HELP.into());
    }
    match execute(args) {
        Ok(report) => ok_out(format!("{report:#}")),
        Err((exit_code, message)) => CliOutput {
            exit_code,
            ..invalid_args(message, false)
        },
    }
}
