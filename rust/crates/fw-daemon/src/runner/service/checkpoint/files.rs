//! Keeps managed checkpoint files and the records that name them in step.
//!
//! A path is cleared from its run before the file goes, so nothing the API serves ever
//! names a missing file.

use super::super::*;
use crate::storage::{remove_if_present, verify_dir_no_reparse};
use crate::threads::{StoreError, validate_id};
use fw_core::child_checkpoint::CheckpointContinue;
use std::time::SystemTime;

/// Managed checkpoints, one file per run id, inside the daemon state directory.
const CHECKPOINT_DIR: &str = "child-checkpoints";
/// Checkpoints kept on disk, counting those of running children. Beyond this the oldest
/// stopped runs lose theirs.
pub(in super::super) const MAX_RETAINED_CHECKPOINTS: usize = if cfg!(test) { 3 } else { 64 };
/// Stands in for a checkpoint path in text that outlives the file.
const PATH_PLACEHOLDER: &str = "[checkpoint]";

pub(super) fn checkpoint_dir(store: &ThreadStore) -> Option<PathBuf> {
    std::path::absolute(store.state_dir().join(CHECKPOINT_DIR)).ok()
}

/// A chain that stopped early keeps its checkpoint, so an operator can resume from it.
fn keeps_checkpoint(run: &DelegateRun) -> bool {
    run.state == DelegateState::Blocked
        && run
            .checkpoint
            .as_ref()
            .is_some_and(|c| c.terminal_reason.is_some() && c.latest_checkpoint_path.is_some())
}

/// Applies retention to a run that ended and returns it as stored. Every other end leaves
/// the checkpoint useless: the task finished, was cancelled, or lives on in the fresh
/// child's prompt.
pub(in super::super) fn retire(store: &ThreadStore, run: DelegateRun) -> DelegateRun {
    if keeps_checkpoint(&run) {
        drop_oldest(store, &run.id);
        return run;
    }
    forget(store, run)
}

fn forget(store: &ThreadStore, run: DelegateRun) -> DelegateRun {
    let named = run
        .checkpoint
        .as_ref()
        .is_some_and(|c| c.latest_checkpoint_path.is_some());
    let run = if named {
        match store.clear_checkpoint_path(&run.id) {
            Ok(cleared) => cleared,
            Err(err) => {
                eprintln!("child checkpoint of {} kept: {err}", run.id);
                return run;
            }
        }
    } else {
        run
    };
    remove_files(store, &run.id);
    run
}

fn remove_files(store: &ThreadStore, run_id: &str) {
    if validate_id(run_id).is_err() {
        return;
    }
    let Some(dir) = checkpoint_dir(store).filter(|dir| verify_dir_no_reparse(dir).is_ok()) else {
        return;
    };
    for ext in ["json", "session"] {
        let _ = remove_if_present(&dir.join(format!("{run_id}.{ext}")));
    }
}

/// Drops the oldest checkpoints beyond the limit. Runs that are still going, or whose
/// completion was not delivered yet, keep theirs.
fn drop_oldest(store: &ThreadStore, newest: &str) {
    let Some(dir) = checkpoint_dir(store).filter(|dir| verify_dir_no_reparse(dir).is_ok()) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let id = name.strip_suffix(".json")?.to_owned();
            validate_id(&id).ok()?;
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, id))
        })
        .collect();
    let mut excess = files.len().saturating_sub(MAX_RETAINED_CHECKPOINTS);
    files.sort_unstable();
    for (_, id) in files {
        if excess == 0 {
            return;
        }
        if id == newest {
            continue;
        }
        match store.get_delegate(&id) {
            Ok(run)
                if run.state.is_terminal() && !store.delivery_pending(&id).unwrap_or(true) =>
            {
                forget(store, run);
            }
            Err(StoreError::NotFound(_)) => remove_files(store, &id),
            _ => continue,
        }
        excess -= 1;
    }
}

/// The child's text without the outcome line it repeats and without any other mention of
/// its checkpoint file. Both would outlive the file.
pub(super) fn without_path(text: &str, run_id: &str, path: &str) -> String {
    let mut clean = text
        .lines()
        .filter(|line| {
            serde_json::from_str::<CheckpointContinue>(line.trim().trim_matches('`')).is_err()
        })
        .collect::<Vec<_>>()
        .join("\n");
    for form in [path.replace('\\', "\\\\"), path.replace('\\', "/"), path.to_owned()] {
        if !form.is_empty() {
            clean = clean.replace(&form, PATH_PLACEHOLDER);
        }
    }
    // Redaction or the child may have respelled the folder part.
    let file = format!("{run_id}.json");
    let mut out = String::with_capacity(clean.len());
    let mut rest = clean.as_str();
    while let Some(at) = rest.find(&file) {
        let is_break = |c: char| c.is_whitespace() || "\"'`()<>".contains(c);
        let start = rest[..at]
            .char_indices()
            .rev()
            .find(|(_, c)| is_break(*c))
            .map_or(0, |(i, c)| i + c.len_utf8());
        let folder = &rest[start..at];
        let end = at + file.len();
        if folder.contains(CHECKPOINT_DIR) {
            out.push_str(&rest[..start]);
            out.push_str(PATH_PLACEHOLDER);
        } else {
            out.push_str(&rest[..end]);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_loses_every_spelling_of_its_checkpoint_path() {
        let path = r"C:\Users\example\My Data\.fleet-watch\daemon\child-checkpoints\del_1.json";
        let outcome = serde_json::json!({"outcome": "CONTINUE", "checkpoint_path": path,
            "tokens": 100_000, "sequence": 1});
        let escaped = path.replace('\\', "\\\\");
        let report = format!(
            "CONTINUE\nLexer done\n{outcome}\n`{outcome}`\nSaved at {path}, or \"{escaped}\".\n\
             Also ~/.fleet-watch/daemon/child-checkpoints/del_1.json and src/del_1.json"
        );
        let clean = without_path(&report, "del_1", path);
        assert_eq!(
            clean,
            "CONTINUE\nLexer done\nSaved at [checkpoint], or \"[checkpoint]\".\n\
             Also [checkpoint] and src/del_1.json"
        );
    }

    #[test]
    fn without_path_strips_preempt_yield_outcome_lines() {
        let path = r"C:\Users\example\.fleet-watch\daemon\child-checkpoints\del_9.json";
        let outcome = serde_json::json!({
            "outcome": "CONTINUE",
            "checkpoint_path": path,
            "tokens": 26_600,
            "sequence": 1,
            "reason": "preempt_yield"
        });
        let report = format!("CONTINUE\nYielded cleanly\n{outcome}\n`{outcome}`");
        let clean = without_path(&report, "del_9", path);
        assert_eq!(clean, "CONTINUE\nYielded cleanly");
    }
}
