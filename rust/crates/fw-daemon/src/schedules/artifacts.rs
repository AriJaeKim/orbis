use super::*;
use fw_core::daemon_fs::atomic_with;
use std::io::Write as _;
use std::time::{Duration, SystemTime};

pub(super) const LIMIT: usize = 64 * 1024;
const MAX_ARTIFACT_BYTES: usize = 4 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 512;
const KEEP_COUNT: usize = 8;
const KEEP_AGE: Duration = Duration::from_secs(30 * 86400);
const GAP: &str = "\n... [middle omitted: artifact size limit]\n";

pub(super) fn sanitize_full(raw: &str) -> String {
    let mut text = String::with_capacity(raw.len().min(LIMIT));
    for ch in raw
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
    {
        if text.len() + ch.len_utf8() > LIMIT {
            while text.len() > LIMIT - MARKER.len() {
                text.pop();
            }
            text.push_str(MARKER);
            break;
        }
        text.push(ch);
    }
    text
}

// Canonical occurrence tokens contain colons, illegal in Windows file names.
// The monotonic run number is unique within a schedule.
pub(in crate::schedules) fn output_path(store: &Path, id: &str, occ: &str) -> io::Result<PathBuf> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid schedule output id");
    crate::threads::validate_id(id).map_err(|_| invalid())?;
    let (_, number) = parse_occurrence_id(occ)
        .filter(|(owner, _)| *owner == id)
        .ok_or_else(invalid)?;
    Ok(store
        .with_file_name("schedule-outputs")
        .join(id)
        .join(format!("{number}.txt")))
}

// `str::floor_char_boundary`/`ceil_char_boundary` need Rust 1.91; MSRV is 1.89.
fn floor_boundary(s: &str, index: usize) -> usize {
    let mut index = index.min(s.len());
    while !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_boundary(s: &str, index: usize) -> usize {
    let mut index = index.min(s.len());
    while !s.is_char_boundary(index) {
        index += 1;
    }
    index
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(in crate::schedules) struct Output {
    #[serde(skip)]
    pub(super) fence_epoch: u64,
    original_bytes: usize,
    inline: String,
    artifact: Option<String>,
    omitted: bool,
}

const MAX_STAGED_BYTES: usize = 2 * (MAX_ARTIFACT_BYTES + LIMIT) + 8192;

impl Output {
    pub(super) fn new(raw: &str) -> Self {
        let mut clean = crate::harness_api::redact_text(raw);
        clean.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
        let inline = sanitize_full(&clean);
        let omitted = clean.len() > MAX_ARTIFACT_BYTES;
        let artifact = if omitted {
            let half = (MAX_ARTIFACT_BYTES - GAP.len()) / 2;
            let head = &clean[..floor_boundary(&clean, half)];
            let tail = &clean[ceil_boundary(&clean, clean.len() - half)..];
            Some(format!("{head}{GAP}{tail}"))
        } else {
            (clean.len() > LIMIT).then_some(clean)
        };
        Self {
            fence_epoch: 0,
            original_bytes: raw.len(),
            inline,
            artifact,
            omitted,
        }
    }

    pub(super) fn stage(&self, file: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec(self)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        if bytes.len() > MAX_STAGED_BYTES {
            return Err(crate::storage::invalid("staged schedule output too large"));
        }
        crate::storage::ensure_dir_no_reparse(file.parent().unwrap())?;
        atomic_with(&file.with_extension("staged"), None, |out| out.write_all(&bytes))
    }

    pub(super) fn write(&self, file: &Path) -> io::Result<()> {
        let full = file.with_extension("full");
        prune(
            file.parent().unwrap(),
            &full,
            SystemTime::now(),
            self.artifact.is_some(),
        )?;
        if let Some(text) = &self.artifact {
            crate::storage::atomic(&full, text.as_bytes(), None)?;
        }
        let meta = serde_json::json!(Metadata {
            original_bytes: self.original_bytes as u64,
            truncated: self.artifact.is_some(),
            artifact_truncated: self.omitted,
        });
        crate::storage::atomic(
            &file.with_extension("meta"),
            meta.to_string().as_bytes(),
            None,
        )?;
        atomic_with(file, None, |out| out.write_all(self.inline.as_bytes()))?;
        if let Err(err) = remove_staged(file) {
            eprintln!("schedule staged output remove failed ({}): {err}", file.display());
        }
        Ok(())
    }
}

pub(super) fn read_staged(file: &Path) -> io::Result<Option<Output>> {
    let staged = file.with_extension("staged");
    crate::storage::verify_parent_no_reparse(&staged)?;
    if !crate::storage::regular_exists_no_follow(&staged)? {
        return Ok(None);
    }
    let bytes = crate::storage::read(&staged, MAX_STAGED_BYTES)?;
    let output: Output = serde_json::from_slice(&bytes)
        .map_err(|_| crate::storage::invalid("invalid staged schedule output"))?;
    Ok(Some(output))
}

pub(in crate::schedules) fn remove_staged(file: &Path) -> io::Result<()> {
    let staged = file.with_extension("staged");
    crate::storage::verify_parent_no_reparse(&staged)?;
    if crate::storage::regular_exists_no_follow(&staged)? {
        crate::storage::remove_if_present(&staged)?;
    }
    Ok(())
}

// Per schedule, under the schedule store lock. Reserve space before publishing.
fn prune(dir: &Path, current: &Path, now: SystemTime, reserve: bool) -> io::Result<()> {
    let mut files = Vec::new();
    for item in std::fs::read_dir(dir)? {
        let Ok(item) = item else { continue };
        let path = item.path();
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !crate::schedules::occurrence::valid_artifact_stem(stem) {
            continue;
        }
        if path.extension().and_then(|s| s.to_str()) != Some("full")
            || path == current
            || !crate::storage::regular_exists_no_follow(&path).unwrap_or(false)
        {
            continue;
        }
        let Ok(modified) = std::fs::symlink_metadata(&path).and_then(|m| m.modified()) else {
            continue;
        };
        if now.duration_since(modified).unwrap_or_default() >= KEEP_AGE {
            crate::storage::remove_if_present(&path)?;
        } else {
            files.push((modified, path));
        }
    }
    files.sort_unstable();
    for (_, path) in files
        .into_iter()
        .rev()
        .skip(KEEP_COUNT - usize::from(reserve))
    {
        crate::storage::remove_if_present(&path)?;
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
struct Metadata {
    original_bytes: u64,
    truncated: bool,
    artifact_truncated: bool,
}

fn metadata(file: &Path) -> io::Result<Metadata> {
    let bytes = crate::storage::read(&file.with_extension("meta"), MAX_METADATA_BYTES)?;
    serde_json::from_slice(&bytes).map_err(|_| crate::storage::invalid("invalid output metadata"))
}

pub(super) fn read_artifact(file: &Path) -> io::Result<serde_json::Value> {
    use crate::storage::{read, regular_exists_no_follow, verify_parent_no_reparse};

    verify_parent_no_reparse(file)?;
    let full = file.with_extension("full");
    let has_full = regular_exists_no_follow(&full)?;
    let bytes = if has_full {
        read(&full, MAX_ARTIFACT_BYTES)?
    } else if regular_exists_no_follow(file)? {
        read(file, LIMIT)?
    } else {
        return Err(io::ErrorKind::NotFound.into());
    };
    let output = String::from_utf8(bytes)
        .map_err(|_| crate::storage::invalid("invalid schedule output"))?;
    let meta = match metadata(file) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => Metadata {
            original_bytes: output.len() as u64,
            truncated: has_full || output.ends_with(MARKER),
            artifact_truncated: has_full && output.contains(GAP),
        },
        Err(err) => return Err(err),
    };
    // Keep the detail contract: truncated describes the inline copy.
    let mut response = serde_json::json!(meta);
    response["output"] = output.into();
    Ok(response)
}

pub(super) fn attach_metadata(file: &Path, row: &mut serde_json::Value) {
    let Ok(meta) = metadata(file) else {
        return;
    };
    row["original_bytes"] = meta.original_bytes.into();
    row["truncated"] = meta.truncated.into();
    row["artifact_truncated"] = meta.artifact_truncated.into();
    let full = file.with_extension("full");
    row["artifact_ref"] = serde_json::Value::Null;
    if meta.truncated && crate::storage::regular_exists_no_follow(&full).unwrap_or(false) {
        row["artifact_ref"] = format!(
            "schedule-outputs/{}/{}",
            file.parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy(),
            full.file_name().unwrap().to_string_lossy()
        )
        .into();
    }
}

/// Ensure `.started` exists without replacing an existing inode (renaming over
/// it on Unix would unlink a live flock held in `commit_claims`/`manual_claims`).
pub(super) fn ensure_started_marker(path: &Path, schedule_id: &str, occurrence_id: &str) {
    let Ok(file) = output_path(path, schedule_id, occurrence_id) else {
        return;
    };
    let marker = file.with_extension("started");
    if crate::storage::ensure_dir_no_reparse(marker.parent().unwrap()).is_err()
        || crate::storage::regular_exists_no_follow(&marker).unwrap_or(true)
    {
        return;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    if let Ok((f, _)) = crate::storage::regular(&marker, &mut opts) {
        let _ = f.sync_all();
        #[cfg(unix)]
        if let Some(parent) = marker.parent() {
            let _ = crate::storage::sync_dir(parent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_boundaries_and_tail() {
        for n in [65535, 65536, 65537] {
            let text = format!("{}END", "a ".repeat(n / 2));
            let text = &text[text.len() - n..];
            let output = Output::new(text);
            assert_eq!(output.original_bytes, n);
            assert!(output.inline.len() <= LIMIT);
            if n > LIMIT {
                assert_eq!(output.artifact.as_deref(), Some(text));
            } else {
                assert_eq!(output.inline, text);
                assert!(output.artifact.is_none());
            }
        }
        let text = format!("{}終", "界".repeat(MAX_ARTIFACT_BYTES / 3 + 1));
        let output = Output::new(&text);
        assert!(output.omitted);
        let dir = crate::storage::tests::temp_root("schedule-artifact-omitted");
        let file = dir.join("1.txt");
        output.write(&file).unwrap();
        let response = read_artifact(&file).unwrap();
        assert_eq!(response["original_bytes"], text.len());
        assert_eq!(response["artifact_truncated"], true);
        let full = output.artifact.unwrap();
        assert_eq!(response["output"], full);
        assert!(full.len() <= MAX_ARTIFACT_BYTES && full.ends_with('終'));
        assert!(full.contains(GAP));
    }

    #[test]
    fn artifact_reads_are_bounded_and_reject_redirects_before_fallback() {
        use crate::storage::tests::{RedirectGuard, temp_root};
        let dir = temp_root("schedule-artifact-read");
        let file = dir.join("1.txt");
        let full = file.with_extension("full");
        std::fs::write(&file, "legacy inline").unwrap();
        let inline = read_artifact(&file).unwrap();
        assert_eq!(inline["output"], "legacy inline");
        assert_eq!(inline["truncated"], false);

        let target = temp_root("schedule-artifact-target");
        std::fs::write(target.join("1.full"), "outside").unwrap();
        let parent = RedirectGuard::new(dir.join("redirect"), &target);
        assert!(read_artifact(&parent.0.join("1.txt")).is_err());
        {
            let _leaf = RedirectGuard::new(full.clone(), &target);
            assert!(read_artifact(&file).is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target.join("1.full"), &full).unwrap();
            assert!(read_artifact(&file).is_err());
            std::fs::remove_file(&full).unwrap();
        }
        std::fs::write(&full, vec![b'x'; MAX_ARTIFACT_BYTES + 1]).unwrap();
        assert!(read_artifact(&file).is_err());
    }

    #[test]
    fn retention_skips_foreign_files_and_directories() {
        let dir = crate::storage::tests::temp_root("schedule-foreign");
        for name in ["notes.full", "01.full", "0.full", "+1.full"] {
            std::fs::write(dir.join(name), "keep").unwrap();
        }
        std::fs::create_dir(dir.join("12.full")).unwrap();
        Output::new("ok").write(&dir.join("2.txt")).unwrap();
        prune(
            &dir,
            &dir.join("2.full"),
            SystemTime::now() + KEEP_AGE + Duration::from_secs(1),
            false,
        )
        .unwrap();
        for name in ["notes.full", "01.full", "0.full", "+1.full"] {
            assert_eq!(std::fs::read_to_string(dir.join(name)).unwrap(), "keep");
        }
    }

    #[test]
    fn protected_artifact_retention_and_redaction() {
        let dir = crate::storage::tests::temp_root("schedule-artifact");
        let output = Output::new(&format!(
            "Authorization: Bearer abcdefghijklmnopqrstuvwxyz\n{}FINAL",
            "a ".repeat(LIMIT)
        ));
        for i in 1..=KEEP_COUNT + 1 {
            output.write(&dir.join(format!("{i}.txt"))).unwrap();
        }
        let file = dir.join(format!("{}.txt", KEEP_COUNT + 1));
        let mut row = serde_json::json!({});
        attach_metadata(&file, &mut row);
        assert_eq!(row["original_bytes"], output.original_bytes);
        assert_eq!(row["truncated"], true);
        assert!(row["artifact_ref"].is_string());
        let full = file.with_extension("full");
        let text = std::fs::read_to_string(&full).unwrap();
        assert!(text.ends_with("FINAL"));
        assert!(!text.contains("abcdefghijklmnopqrstuvwxyz"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(full.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        let count = || {
            std::fs::read_dir(&dir)
                .unwrap()
                .filter(|e| {
                    e.as_ref()
                        .unwrap()
                        .path()
                        .extension()
                        .is_some_and(|s| s == "full")
                })
                .count()
        };
        assert_eq!(count(), KEEP_COUNT);
        prune(
            &dir,
            &file,
            SystemTime::now() + KEEP_AGE + Duration::from_secs(1),
            false,
        )
        .unwrap();
        assert_eq!(count(), 0);
        attach_metadata(&file, &mut row);
        assert!(row["artifact_ref"].is_null());
    }

    #[test]
    fn stage_handles_max_size_json_escaped_output() {
        let dir = crate::storage::tests::temp_root("schedule-stage-escaped");
        let file = dir.join("1.txt");
        // Every character expands to 2 bytes when JSON-escaped (\n, \", \\).
        let raw = "\n\"\\".repeat(MAX_ARTIFACT_BYTES / 3 + 1);
        assert!(raw.len() > MAX_ARTIFACT_BYTES);
        let output = Output::new(&raw);
        assert!(output.omitted);
        let artifact = output.artifact.as_deref().unwrap();
        assert!(artifact.len() <= MAX_ARTIFACT_BYTES);
        output.stage(&file).unwrap();
        let staged = read_staged(&file).unwrap().unwrap();
        assert_eq!(staged.original_bytes, raw.len());
        assert_eq!(staged.inline, output.inline);
        assert_eq!(staged.artifact, output.artifact);
        assert_eq!(staged.omitted, output.omitted);
        assert!(file.with_extension("staged").metadata().unwrap().len() as usize <= MAX_STAGED_BYTES);
        remove_staged(&file).unwrap();
        assert!(!file.with_extension("staged").exists());
    }
}
