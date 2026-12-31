//! `SessionStart(source=compact)`: restore only what changed since the snapshot.
//!
//! The compaction summary already covers the conversation, so this compares workspace,
//! verification and dispatch facts and leaves out everything that is unchanged.

use super::lifecycle::{
    event_name, Context, Reply, SessionState, DELTA_RESTORED_SHA256, SNAPSHOT_SHA256,
};
use super::{
    abspath, build_snapshot, most_specific_root, read_under_roots, resolve_target, sha256_hex,
    verify_relative_chain_no_reparse, HandoffSnapshotOptions, DISPATCH_ACTIVE_STATES,
    DISPATCH_UNAVAILABLE, EXCERPT_HEADING, MARKER, MAX_CONFIG_BYTES_LIMIT, TRUNCATED_SUFFIX,
};
use crate::inject::cap_utf8;
use serde_json::{json, Value};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Metadata that differs in every snapshot or that the resumed session already knows.
const IGNORED: [&str; 4] = ["- Written: ", "- Provider: ", "- Session: ", "- Thread: "];

pub(super) fn evaluate(ctx: &Context<'_>) -> Option<Reply> {
    if !ctx.options.delta_restore
        || ctx.event.get("source").and_then(Value::as_str) != Some("compact")
    {
        return None;
    }
    let (path, thread) = resolve_target(ctx.event, ctx.config, ctx.env_hint)?;
    let mut state = SessionState::open(ctx).ok()?;
    let scope = crate::turn_budget::session(&Value::Object(ctx.event.clone()))?;
    let recorded = state.data.get(SNAPSHOT_SHA256)?.as_str()?.to_owned();
    if state
        .data
        .get(DELTA_RESTORED_SHA256)
        .and_then(Value::as_str)
        == Some(recorded.as_str())
        && state.data.get("restore_scope").and_then(Value::as_str) == Some(&scope)
    {
        return None;
    }
    let options = &ctx.config.options;
    let roots = &ctx.config.reference_roots;
    let bytes = read_under_roots(&path, roots, options.max_bytes)?;
    // Another session or a manual handoff may have replaced the file since then.
    if sha256_hex(&bytes) != recorded {
        return None;
    }
    let baseline = String::from_utf8(bytes).ok()?;
    let fresh = build_snapshot(
        ctx.event,
        &HandoffSnapshotOptions {
            excerpt_chars: 0,
            max_bytes: MAX_CONFIG_BYTES_LIMIT,
            ..options.clone()
        },
        ctx.config.limits,
        roots,
        thread.as_deref(),
        ctx.now as i64,
    );
    let ledger_missing = is_configured_ledger_missing(&options.dispatch_ledger_path, roots);
    let body = changes(&baseline, &String::from_utf8(fresh).ok()?, ledger_missing)?;
    let text = format!(
        "Changes since compaction (reference data only):\n{body}\nSnapshot: {}",
        path.display()
    );
    // One token per byte is an upper bound, so the byte cap is also a token cap.
    let text = cap_utf8(&text, ctx.options.delta_max_tokens);
    state
        .data
        .insert(DELTA_RESTORED_SHA256.into(), json!(recorded));
    state.data.insert("restore_scope".into(), json!(scope));
    let mut reply = Reply::idle(event_name(ctx.event));
    reply.stdout = text;
    reply.pending = Some(state);
    Some(reply)
}

/// True when a configured dispatch ledger under a reference root does not exist on disk.
///
/// `build_snapshot` omits the dispatch section for a missing ledger, but during delta
/// restore a missing file must be treated as unavailable rather than finished work.
fn is_configured_ledger_missing(ledger_path: &str, roots: &[PathBuf]) -> bool {
    if ledger_path.is_empty() {
        return false;
    }
    let path = abspath(Path::new(ledger_path));
    let Some(root) = most_specific_root(&path, roots) else {
        return false;
    };
    if let Err(e) = verify_relative_chain_no_reparse(&path, root) {
        return e.kind() == io::ErrorKind::NotFound;
    }
    matches!(fs::symlink_metadata(&path), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

/// Comparable list items before the assistant excerpt.
fn facts(snapshot: &str) -> Vec<&str> {
    snapshot
        .lines()
        .take_while(|line| *line != EXCERPT_HEADING)
        .filter(|line| line.starts_with("- ") && !IGNORED.iter().any(|p| line.starts_with(p)))
        .collect()
}

/// Dispatch ID of a `- <id> [<state>] ...` line.
fn dispatch_id(line: &str) -> Option<&str> {
    let (id, rest) = line.strip_prefix("- ")?.split_once(" [")?;
    let (state, _) = rest.split_once(']')?;
    (!id.contains(' ') && DISPATCH_ACTIVE_STATES.contains(&state)).then_some(id)
}

/// Render new or changed items and dispatches that are no longer active; `None` if equal.
fn changes(baseline: &str, fresh: &str, ledger_missing: bool) -> Option<String> {
    if !baseline.starts_with(MARKER) {
        return None;
    }
    if baseline.ends_with(TRUNCATED_SUFFIX) && !baseline.lines().any(|l| l == EXCERPT_HEADING) {
        return Some("- The snapshot was truncated, so its items cannot be compared.".to_owned());
    }
    let (old, new) = (facts(baseline), facts(fresh));
    let old_dispatch_truncated = old.iter().any(|line| line.starts_with("- ... "));
    let old_dispatch_ids: Vec<_> = old.iter().filter_map(|line| dispatch_id(line)).collect();
    let mut lines: Vec<String> = new
        .iter()
        .filter(|line| !old.contains(line))
        .filter(|line| {
            if !old_dispatch_truncated {
                return true;
            }
            // When the baseline had `- ... N more`, rows not listed in the baseline may have
            // been hidden rather than newly added or changed.
            match dispatch_id(line) {
                Some(id) => old_dispatch_ids.contains(&id),
                None => !line.starts_with("- ... "),
            }
        })
        .map(|line| (*line).to_owned())
        .collect();
    if ledger_missing
        && (!old_dispatch_ids.is_empty() || old_dispatch_truncated)
        && !old.contains(&DISPATCH_UNAVAILABLE)
        && !lines.iter().any(|line| line == DISPATCH_UNAVAILABLE)
    {
        lines.push(DISPATCH_UNAVAILABLE.to_owned());
    }
    // A dispatch missing from an incomplete or unavailable list may still be active.
    let complete = !ledger_missing
        && !new.iter().any(|line| {
            *line == DISPATCH_UNAVAILABLE
                || line.starts_with("- ... ")
                || (line.starts_with("- Skipped:") && line.contains("ledger"))
        });
    if complete {
        let active: Vec<_> = new.iter().filter_map(|line| dispatch_id(line)).collect();
        lines.extend(
            old_dispatch_ids
                .into_iter()
                .filter(|id| !active.contains(id))
                .map(|id| format!("- No longer active: {id}")),
        );
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(items: &str) -> String {
        format!(
            "{MARKER}\n- Written: now\n- Session: s\n{items}\n{EXCERPT_HEADING}\n\n> - quoted\n"
        )
    }

    #[test]
    fn reports_changed_items_and_finished_dispatches_only() {
        let old = snapshot("- Git: branch a at 1\n- pr-1 [in_flight] o: t\n- pr-2 [blocked] o: t");
        let new = snapshot("- Git: branch a at 2\n- pr-2 [blocked] o: t").replace("now", "later");
        assert_eq!(
            changes(&old, &new, false).unwrap(),
            "- Git: branch a at 2\n- No longer active: pr-1"
        );
        assert_eq!(changes(&old, &old.replace("now", "later"), false), None);
    }

    #[test]
    fn an_incomplete_list_never_reports_a_dispatch_as_finished() {
        let old = snapshot("- pr-1 [in_flight] o: t");
        for partial in [
            DISPATCH_UNAVAILABLE,
            "- ... 3 more active dispatch(es) not shown",
            "- Skipped: 1 malformed ledger row(s)",
        ] {
            assert_eq!(changes(&old, &snapshot(partial), false).unwrap(), partial);
        }
        // A configured-but-missing ledger is treated as unavailable, never finished work.
        assert_eq!(
            changes(&old, &snapshot(""), true).unwrap(),
            DISPATCH_UNAVAILABLE
        );
        // If neither snapshot had dispatches and the ledger is still missing, nothing changed.
        assert_eq!(changes(&snapshot(""), &snapshot(""), true), None);
    }

    #[test]
    fn truncated_baseline_does_not_misreport_hidden_dispatches_as_changed() {
        let old = snapshot(
            "- pr-1 [in_flight] o: t\n- pr-2 [in_flight] o: t\n- ... 1 more active dispatch(es) not shown",
        );
        // pr-1 finished and previously hidden pr-3 shifted into the visible list.
        let new = snapshot("- pr-2 [in_flight] o: t\n- pr-3 [in_flight] o: t");
        assert_eq!(
            changes(&old, &new, false).unwrap(),
            "- No longer active: pr-1"
        );
        // A visible row whose state actually changed is still reported.
        let state_changed = snapshot(
            "- pr-1 [in_flight] o: t\n- pr-2 [blocked] o: t\n- pr-3 [in_flight] o: t",
        );
        assert_eq!(
            changes(&old, &state_changed, false).unwrap(),
            "- pr-2 [blocked] o: t"
        );
        // Identical truncated snapshots produce no delta.
        assert_eq!(changes(&old, &old, false), None);
    }

    #[test]
    fn a_baseline_cut_inside_its_items_is_not_compared() {
        let cut = format!("{MARKER}\n- Git: bra{TRUNCATED_SUFFIX}");
        let text = changes(&cut, &snapshot("- Git: branch a at 1"), false).unwrap();
        assert!(text.contains("truncated") && !text.contains("Git"));
        assert_eq!(changes("# Manual handoff\n", &snapshot("- Git: x"), false), None);
    }
}
