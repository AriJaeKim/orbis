use super::arguments::{
    Kind, Spec, as_count, bad, check_args, parse_entry_type, resolve_agent, spec,
};
use super::secrets::secret_findings;
use super::validation::{
    OUTCOMES, SEVERITIES, board_re, channel_handoff_re, check_single_line_field,
    normalize_post_body, validate_post_id,
};
use super::{
    FILTER_MAX, ID_MAX, POST_BODY_MAX, POST_FIELD_MAX, POST_MAX_ENTRY_BYTES, POST_TOOL,
    QUALIFIER_MAX, SUMMARY_MAX, TYPE_FILTER_MAX,
};
use crate::collab::{
    ChannelError, MAX_CHANNEL_BYTES, char_len, is_header_line, is_markdown_h3, load_channel,
    py_strip,
};
use crate::sources::{AppendFileError, append_regular_file, is_safe_path, is_windows_device_path};
use crate::strict_json::redact_secrets;
use crate::tools::{BadArguments, ToolOutput};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, hash_map::RandomState};
use std::fs::{self, OpenOptions};
use std::hash::BuildHasher as _;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

const LOCK_TIMEOUT_SECS: u64 = 15;
const LOCK_STALE_SECS: u64 = 30;
const LOCK_POLL_MS: u64 = 35;

const CODE_REFUSED: i64 = 1;
const CODE_BAD_INPUT: i64 = 2;
const CODE_SECRET: i64 = 3;
const CODE_LOCK: i64 = 4;
const CODE_IO: i64 = 5;
const CODE_STALE: i64 = 6;
const CODE_ROTATION_HOLD: i64 = 8;

// ── collab_post ──────────────────────────────────────────────────────────────

const POST_SPEC: [Spec; 8] = [
    spec("agent", Kind::Str, 1, Some(FILTER_MAX as i128)),
    spec("type", Kind::Str, 1, Some(TYPE_FILTER_MAX as i128)),
    spec("summary", Kind::Str, 0, Some(POST_FIELD_MAX as i128)),
    spec("body", Kind::Str, 1, Some(POST_BODY_MAX as i128)),
    spec("id", Kind::Str, 1, Some(ID_MAX as i128)),
    spec("qualifier", Kind::Str, 1, Some(POST_FIELD_MAX as i128)),
    spec("expect_total", Kind::Int, 0, None),
    spec("allow_stale", Kind::Bool, 0, None),
];

fn post_error(code: i64, msg: impl Into<String>, warnings: Vec<String>) -> ToolOutput {
    ToolOutput {
        payload: json!({
            "ok": false,
            "error": redact_secrets(&msg.into()),
            "code": code,
            "warnings": warnings,
        }),
        is_error: true,
    }
}

fn now_stamp() -> String {
    let ts = Timestamp::now();
    let tz = TimeZone::system();
    let offset = tz.to_offset(ts);
    let dt = offset.to_datetime(ts);
    let secs = offset.seconds();
    let sign = if secs < 0 { '-' } else { '+' };
    let abs = secs.unsigned_abs();
    let oh = abs / 3600;
    let om = (abs % 3600) / 60;
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02} {sign}{oh:02}{om:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
    )
}

/// Exclusive `<channel>.lock` guard matching `collab.py`'s `file_lock`. Another writer may
/// retire the lock after [`LOCK_STALE_SECS`], so ownership is the file's exact content and not
/// its existence.
struct ChannelLock {
    path: PathBuf,
    marker: String,
}

/// Enough for any marker. A longer file is compared by its start only.
const LOCK_MARKER_MAX_BYTES: u64 = 256;

fn lock_marker(path: &Path) -> Option<Vec<u8>> {
    let mut found = Vec::new();
    let file = fs::File::open(path).ok()?;
    file.take(LOCK_MARKER_MAX_BYTES).read_to_end(&mut found).ok()?;
    Some(found)
}

/// Tells apart two locks taken by one process in the same minute.
fn lock_token() -> String {
    let random = RandomState::new().hash_one(Timestamp::now().as_nanosecond());
    format!("{random:016x}")
}

/// Remove the lock only if it still holds `marker`, so a newer writer's lock stays. Checking and
/// removing are two steps; only a lock replaced between them could still be removed by mistake.
fn retire_lock(path: &Path, marker: &[u8]) {
    if lock_marker(path).as_deref() == Some(marker) {
        let _ = fs::remove_file(path);
    }
}

impl ChannelLock {
    fn owned(&self) -> bool {
        lock_marker(&self.path).as_deref() == Some(self.marker.as_bytes())
    }

    fn acquire(channel: &Path) -> Result<Self, String> {
        let name = channel
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "invalid channel file name".to_owned())?;
        let lock_path = channel.with_file_name(format!("{name}.lock"));
        if (cfg!(windows) && is_windows_device_path(&lock_path)) || !is_safe_path(&lock_path, None)
        {
            return Err("refusing unsafe channel lock path".to_owned());
        }
        let deadline = Instant::now() + Duration::from_secs(LOCK_TIMEOUT_SECS);
        loop {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(mut f) => {
                    let marker =
                        format!("{} {} {}\n", std::process::id(), now_stamp(), lock_token());
                    if let Err(err) = f.write_all(marker.as_bytes()) {
                        drop(f);
                        let _ = fs::remove_file(&lock_path);
                        return Err(format!("could not write channel lock: {err}"));
                    }
                    return Ok(Self {
                        path: lock_path,
                        marker,
                    });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if !is_safe_path(&lock_path, None) {
                        return Err("refusing unsafe existing channel lock".to_owned());
                    }
                    // Read before the age, so a lock replaced in between is not retired.
                    let marker = lock_marker(&lock_path);
                    if let Ok(meta) = fs::symlink_metadata(&lock_path) {
                        if let Ok(modified) = meta.modified() {
                            if modified
                                .elapsed()
                                .is_ok_and(|age| age > Duration::from_secs(LOCK_STALE_SECS))
                            {
                                if let Some(marker) = marker {
                                    retire_lock(&lock_path, &marker);
                                }
                            }
                        }
                    } else {
                        continue;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                    // Windows can report a lock file being unlinked as PermissionDenied.
                }
                Err(err) => {
                    return Err(format!("could not create channel lock: {err}"));
                }
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "waited {LOCK_TIMEOUT_SECS}s for channel lock; if no writer is running, remove the .lock file"
                ));
            }
            thread::sleep(Duration::from_millis(LOCK_POLL_MS));
        }
    }
}

impl Drop for ChannelLock {
    fn drop(&mut self) {
        retire_lock(&self.path, self.marker.as_bytes());
    }
}

pub(super) fn collab_post(
    channel: &Path,
    args: &Map<String, Value>,
) -> Result<ToolOutput, BadArguments> {
    check_args(POST_TOOL, args, &POST_SPEC)?;
    for key in ["type", "body"] {
        if !args.contains_key(key) {
            return Err(bad(POST_TOOL, format_args!("{key} is required")));
        }
    }
    let allow_stale = args
        .get("allow_stale")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let expect_total = as_count(args.get("expect_total"));
    if expect_total.is_none() && !allow_stale {
        return Err(bad(
            POST_TOOL,
            "use expect_total=total_entries or allow_stale=true",
        ));
    }
    if let Some(s) = args.get("summary").and_then(Value::as_str) {
        if char_len(py_strip(s)) > SUMMARY_MAX {
            return Err(bad(
                POST_TOOL,
                format_args!("summary must be at most {SUMMARY_MAX} characters"),
            ));
        }
    }
    if let Some(q) = args.get("qualifier").and_then(Value::as_str) {
        if char_len(py_strip(q)) > QUALIFIER_MAX {
            return Err(bad(
                POST_TOOL,
                format_args!("qualifier must be at most {QUALIFIER_MAX} characters"),
            ));
        }
    }
    let me = match resolve_agent(args.get("agent"))? {
        Some(agent) => agent,
        None => {
            return Err(BadArguments(
                "agent is required: pass your Roster prefix (e.g. C, AB or CB1). This server is shared, so it does not know who you are"
                    .to_owned(),
            ));
        }
    };
    let t = parse_entry_type(
        POST_TOOL,
        args.get("type").and_then(Value::as_str).unwrap_or(""),
    )?;

    let warnings: Vec<String> = Vec::new();
    let raw_id = args.get("id").and_then(Value::as_str);
    let raw_qualifier = args.get("qualifier").and_then(Value::as_str);
    let raw_summary = args.get("summary").and_then(Value::as_str);
    let raw_body = args.get("body").and_then(Value::as_str).unwrap_or("");

    for (flag, val) in [
        ("--id", raw_id),
        ("--qualifier", raw_qualifier),
        ("--summary", raw_summary),
    ] {
        if let Err(msg) = check_single_line_field(flag, val) {
            return Ok(post_error(CODE_BAD_INPUT, msg, warnings));
        }
    }

    let ident = match validate_post_id(&t, raw_id, &me) {
        Ok(id) => id,
        Err(msg) => return Ok(post_error(CODE_BAD_INPUT, msg, warnings)),
    };

    let qualifier = if let Some(q) = raw_qualifier {
        let stripped = py_strip(q);
        if stripped.is_empty() {
            return Ok(post_error(CODE_BAD_INPUT, "--qualifier is empty", warnings));
        }
        if char_len(stripped) > QUALIFIER_MAX
            || stripped.contains(" — ")
            || stripped.contains(" -- ")
        {
            return Ok(post_error(
                CODE_BAD_INPUT,
                format!("--qualifier must be at most {QUALIFIER_MAX} characters, without ' — '"),
                warnings,
            ));
        }
        Some(stripped.to_owned())
    } else {
        None
    };

    let first_word = qualifier
        .as_deref()
        .and_then(|q| q.split_whitespace().next())
        .unwrap_or("");
    if t == "FINDING" && !SEVERITIES.contains(&first_word.to_uppercase().as_str()) {
        return Ok(post_error(
            CODE_BAD_INPUT,
            "a FINDING needs --qualifier starting with its severity: P0, P1, P2 or P3",
            warnings,
        ));
    }
    if t == "RESPONSE" && !OUTCOMES.contains(&first_word.to_ascii_lowercase().as_str()) {
        return Ok(post_error(
            CODE_BAD_INPUT,
            format!(
                "a RESPONSE needs --qualifier starting with one of {}",
                OUTCOMES.join(", ")
            ),
            warnings,
        ));
    }
    if t == "STATUS" {
        if let Some(q) = qualifier.as_deref() {
            let low_first = first_word.to_ascii_lowercase();
            if (low_first == "claim" || low_first == "sign") && !board_re().is_match(q) {
                return Ok(post_error(
                    CODE_BAD_INPUT,
                    "a Board qualifier looks like 'claim 2 lead', 'claim 2 partner' or 'sign 2'",
                    warnings,
                ));
            }
        }
    }
    if t == "HANDOFF" {
        if let Some(q) = qualifier.as_deref() {
            if q.to_ascii_lowercase().starts_with("channel") {
                let Some(caps) = channel_handoff_re().captures(q) else {
                    return Ok(post_error(
                        CODE_BAD_INPUT,
                        "hand the channel's tables over with --qualifier 'channel to <prefix>'",
                        warnings,
                    ));
                };
                if resolve_agent(Some(&Value::String(caps[1].to_owned()))).is_err() {
                    return Ok(post_error(
                        CODE_BAD_INPUT,
                        "hand the channel's tables over with --qualifier 'channel to <prefix>'",
                        warnings,
                    ));
                }
            }
        }
    }

    let summary = raw_summary.map(py_strip).unwrap_or("");
    if char_len(summary) > SUMMARY_MAX || summary.contains(" — ") || summary.contains(" -- ") {
        return Ok(post_error(
            CODE_BAD_INPUT,
            format!("--summary must be one line, at most {SUMMARY_MAX} characters, without ' — '"),
            warnings,
        ));
    }

    let body = match normalize_post_body(raw_body) {
        Ok(b) => b,
        Err(msg) => return Ok(post_error(CODE_BAD_INPUT, msg, warnings)),
    };

    let mut header = format!("### [{me}] {} · {t}", now_stamp());
    if let Some(ref id) = ident {
        header.push(' ');
        header.push_str(id);
    }
    if let Some(ref q) = qualifier {
        header.push_str(" · ");
        header.push_str(q);
    }
    if !summary.is_empty() {
        header.push_str(" — ");
        header.push_str(summary);
    }

    let entry = format!("{header}\n\n{body}\n");
    if entry.len() > POST_MAX_ENTRY_BYTES {
        return Ok(post_error(
            CODE_BAD_INPUT,
            format!("entry exceeds maximum size ({POST_MAX_ENTRY_BYTES} bytes)"),
            warnings,
        ));
    }
    let heading_count = entry.split('\n').filter(|l| is_markdown_h3(l)).count();
    if !is_header_line(&header) || heading_count != 1 {
        return Ok(post_error(
            CODE_IO,
            "internal check failed: the entry would not parse as exactly one entry",
            warnings,
        ));
    }

    let hits = secret_findings(&entry);
    if !hits.is_empty() {
        let kinds: BTreeSet<&str> = hits.iter().map(|(k, _)| *k).collect();
        let lines: Vec<String> = hits.iter().map(|(_, n)| n.to_string()).collect();
        return Ok(post_error(
            CODE_SECRET,
            format!(
                "refusing to post: the entry looks like it contains a secret ({}; entry line {}). Describe the secret instead of pasting it.",
                kinds.into_iter().collect::<Vec<_>>().join(", "),
                lines.join(", ")
            ),
            warnings,
        ));
    }

    if (cfg!(windows) && is_windows_device_path(channel)) || !is_safe_path(channel, None) {
        return Ok(post_error(
            CODE_REFUSED,
            "channel is not a plain file (links, junctions and devices are refused)",
            warnings,
        ));
    }

    let lock = match ChannelLock::acquire(channel) {
        Ok(guard) => guard,
        Err(msg) => return Ok(post_error(CODE_LOCK, msg, warnings)),
    };

    let ch = match load_channel(channel) {
        Ok(ch) => ch,
        Err(ChannelError::RotationHold(msg)) => {
            return Ok(post_error(CODE_ROTATION_HOLD, msg, warnings));
        }
        Err(ChannelError::Read(msg)) => return Ok(post_error(CODE_BAD_INPUT, msg, warnings)),
    };
    if ch.utf16 {
        return Ok(post_error(
            CODE_REFUSED,
            "the channel is saved as UTF-16 and collab_post appends UTF-8; save it as UTF-8 first",
            warnings,
        ));
    }
    let total = ch.parsed.entries().len();
    if !ch.has_channel_mark && total == 0 {
        return Ok(post_error(
            CODE_REFUSED,
            "channel is not an agent-collab channel (no channel marker and no entries)",
            warnings,
        ));
    }
    if let Some(expected) = expect_total {
        if expected != total as i128 {
            return Ok(post_error(
                CODE_STALE,
                format!(
                    "the channel moved on: it has {total} entries, not the {expected} you expected. Re-read the end of the channel, then post again (PROTOCOL §2: re-read immediately before writing)"
                ),
                warnings,
            ));
        }
    }

    let lead = match ch.trailing_newlines {
        2 => "",
        1 => "\n",
        _ => "\n\n",
    };
    let payload = format!("{lead}{entry}");
    if ch.size_bytes.saturating_add(payload.len()) > MAX_CHANNEL_BYTES {
        return Ok(post_error(
            CODE_REFUSED,
            format!(
                "appending would exceed maximum channel size ({MAX_CHANNEL_BYTES} bytes); archive it"
            ),
            warnings,
        ));
    }

    if !lock.owned() {
        return Ok(post_error(
            CODE_LOCK,
            "another writer took over the channel lock; nothing was posted. Re-read the end of the channel, then post again",
            warnings,
        ));
    }
    if let Err(err) = append_regular_file(channel, payload.as_bytes()) {
        let msg = match err {
            AppendFileError::Missing => "channel disappeared before append".to_owned(),
            AppendFileError::UnsafePath => {
                "channel is not a plain file (links, junctions and devices are refused)".to_owned()
            }
            AppendFileError::ChangedDuringWrite => {
                "channel changed during append; re-read before retrying".to_owned()
            }
            AppendFileError::Io(e) => format!("couldn't append to channel: {e}"),
        };
        return Ok(post_error(CODE_IO, msg, warnings));
    }

    match load_channel(channel) {
        Ok(after) if after.parsed.entries().len() == total + 1 => {}
        Ok(_) => {
            return Ok(post_error(
                CODE_IO,
                "wrote the entry, but reading back did not confirm exactly one new entry; read the end of the channel before retrying",
                warnings,
            ));
        }
        Err(e) => {
            let msg = match e {
                ChannelError::Read(m) | ChannelError::RotationHold(m) => m,
            };
            return Ok(post_error(
                CODE_IO,
                format!("appended, but couldn't read channel back to confirm it: {msg}"),
                warnings,
            ));
        }
    }

    Ok(ToolOutput {
        payload: json!({
            "ok": true,
            "agent": me,
            "index": total,
            "heading": header,
            "total_entries": total + 1,
            "next_since": total + 1,
            "warnings": warnings,
        }),
        is_error: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn age(path: &Path) {
        let old = std::time::SystemTime::now() - Duration::from_secs(LOCK_STALE_SECS + 5);
        fs::File::options().write(true).open(path).unwrap().set_modified(old).unwrap();
    }

    #[test]
    fn a_delayed_owner_never_removes_the_next_writers_lock() {
        let dir = std::env::temp_dir().join(format!("fw-mcp-lock-{}", lock_token()));
        fs::create_dir(&dir).unwrap();
        let channel = dir.join("collab.md");
        let path = dir.join("collab.md.lock");
        let first = ChannelLock::acquire(&channel).unwrap();
        assert!(first.owned());
        age(&path);
        let second = ChannelLock::acquire(&channel).unwrap();
        assert!(!first.owned(), "the retired owner must not append");
        assert!(second.owned());
        drop(first);
        assert!(second.owned(), "a late unlock keeps the new lock");
        // A writer that read the old marker as stale cannot retire the new lock either.
        retire_lock(&path, b"1 old marker\n");
        assert!(second.owned());
        drop(second);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "nothing is left behind");
        fs::remove_dir(&dir).unwrap();
    }
}
