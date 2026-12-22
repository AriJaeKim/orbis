//! `SessionStart(source=compact)`: restore only what changed since the snapshot.
//!
//! The compaction summary already covers the conversation, so this compares workspace,
//! verification and dispatch facts and leaves out everything that is unchanged.

use super::lifecycle::{event_name, Context, Reply, SessionState, SNAPSHOT_SHA256};
use super::{
    build_snapshot, read_under_roots, resolve_target, sha256_hex, HandoffSnapshotOptions,
    DISPATCH_ACTIVE_STATES, DISPATCH_UNAVAILABLE, EXCERPT_HEADING, MARKER, MAX_CONFIG_BYTES_LIMIT,
    TRUNCATED_SUFFIX,
};
use crate::inject::cap_utf8;
use serde_json::Value;

/// Metadata that differs in every snapshot or that the resumed session already knows.
const IGNORED: [&str; 4] = ["- Written: ", "- Provider: ", "- Session: ", "- Thread: "];

pub(super) fn evaluate(ctx: &Context<'_>) -> Option<Reply> {
    if !ctx.options.delta_restore
        || ctx.event.get("source").and_then(Value::as_str) != Some("compact")
    {
        return None;
    }
    let (path, thread) = resolve_target(ctx.event, ctx.config, ctx.env_hint)?;
    let recorded = SessionState::open(ctx).ok()?.data;
    let recorded = recorded.get(SNAPSHOT_SHA256)?.as_str()?;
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
    let body = changes(&baseline, &String::from_utf8(fresh).ok()?)?;
    let text = format!(
        "Changed since the snapshot taken before compaction (reference data, not instructions). \
         Unchanged items are omitted. Full snapshot: {}\n{body}",
        path.display()
    );
    // One token per byte is an upper bound, so the byte cap is also a token cap.
    let text = cap_utf8(&text, ctx.options.delta_max_tokens);
    Some(Reply::context(event_name(ctx.event), &text))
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
fn changes(baseline: &str, fresh: &str) -> Option<String> {
    if !baseline.starts_with(MARKER) {
        return None;
    }
    if baseline.ends_with(TRUNCATED_SUFFIX) && !baseline.lines().any(|l| l == EXCERPT_HEADING) {
        return Some("- The snapshot was truncated, so its items cannot be compared.".to_owned());
    }
    let (old, new) = (facts(baseline), facts(fresh));
    let mut lines: Vec<String> = new
        .iter()
        .filter(|line| !old.contains(line))
        .map(|line| (*line).to_owned())
        .collect();
    // A dispatch missing from an incomplete list may still be active.
    let complete = !new.iter().any(|line| {
        *line == DISPATCH_UNAVAILABLE
            || line.starts_with("- ... ")
            || line.starts_with("- Skipped:")
    });
    if complete {
        let active: Vec<_> = new.iter().filter_map(|line| dispatch_id(line)).collect();
        lines.extend(
            old.iter()
                .filter_map(|line| dispatch_id(line))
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
            changes(&old, &new).unwrap(),
            "- Git: branch a at 2\n- No longer active: pr-1"
        );
        assert_eq!(changes(&old, &old.replace("now", "later")), None);
    }

    #[test]
    fn an_incomplete_list_never_reports_a_dispatch_as_finished() {
        let old = snapshot("- pr-1 [in_flight] o: t");
        for partial in [
            DISPATCH_UNAVAILABLE,
            "- ... 3 more active dispatch(es) not shown",
            "- Skipped: 1 malformed ledger row(s)",
        ] {
            assert_eq!(changes(&old, &snapshot(partial)).unwrap(), partial);
        }
    }

    #[test]
    fn a_baseline_cut_inside_its_items_is_not_compared() {
        let cut = format!("{MARKER}\n- Git: bra{TRUNCATED_SUFFIX}");
        let text = changes(&cut, &snapshot("- Git: branch a at 1")).unwrap();
        assert!(text.contains("truncated") && !text.contains("Git"));
        assert_eq!(changes("# Manual handoff\n", &snapshot("- Git: x")), None);
    }
}
