//! First-look recovery only. Live records appended after the snapshot keep
//! their normal delivery semantics, even if recovery takes multiple turns.
use super::*;
use crate::core_compat::pacing::saved_view_time;
use crate::turn_budget::USAGE_RESERVE;

fn recent_stop(raw: &[u8], now: f64, status: &Map<String, Value>) -> Option<String> {
    let doc = parse_strict(raw, strict_limits()).ok()?;
    let stamp = ["ts", "at", "timestamp", "created_at", "time"]
        .iter()
        .find_map(|key| doc.get(key).and_then(saved_view_time))?;
    if !(0.0..=STALE_S).contains(&(now - stamp))
        || doc["active"] == false
        || doc["resolved"] == true
        || ["resets_at", "resets_at_epoch", "reset_at", "expires_at"]
            .iter()
            .filter_map(|key| doc.get(key))
            .any(|v| saved_view_time(v).is_none_or(|t| t <= now))
    {
        return None;
    }
    let line = doc["line"].as_str()?;
    let kind = doc["kind"].as_str().unwrap_or_default();
    // A warning may describe a future stop threshold without issuing a stop.
    let warning = |s: &str| s.eq_ignore_ascii_case("warn") || s.eq_ignore_ascii_case("warning");
    if warning(kind)
        || line
            .split(|c: char| !c.is_ascii_alphanumeric())
            .find(|s| !s.is_empty() && !matches!(*s, "USAGE" | "SESSION" | "WEEKLY"))
            .is_some_and(warning)
        || (!delivery::hard(line) && !delivery::hard(kind))
    {
        return None;
    }
    // A newer nominal reading supersedes a threshold crossing in that window.
    if (line.starts_with("USAGE SESSION ") || line.starts_with("USAGE WEEKLY "))
        && status
            .get("updated_at")
            .and_then(saved_view_time)
            .is_some_and(|t| t > stamp)
        && delivery::pace(status, false).is_some_and(|(_, escalated)| !escalated)
    {
        return None;
    }
    Some(if delivery::hard(line) {
        line.to_owned()
    } else {
        format!("{kind}: {line}")
    })
}

pub(super) fn collect(
    (bytes, read_end, _): (Vec<u8>, u64, bool),
    snapshot_end: u64,
    now: f64,
    status: &Map<String, Value>,
    alerts: &mut Vec<String>,
) -> u64 {
    let mut next = read_end - bytes.len() as u64;
    for raw in bytes.split_inclusive(|b| *b == b'\n') {
        if next + raw.len() as u64 > snapshot_end {
            break;
        }
        if let Some(line) = recent_stop(raw, now, status) {
            if alerts.last() != Some(&line) {
                if !alerts.is_empty() {
                    let text = format!("{}\n{line}", alerts.join("\n"));
                    if delivery::encode(
                        crate::event::Wire::Standard,
                        "UserPromptSubmit",
                        false,
                        &text,
                    )
                    .len()
                        > USAGE_RESERVE
                    {
                        break;
                    }
                }
                alerts.push(line);
            }
        }
        next += raw.len() as u64;
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_after_snapshot_is_not_acknowledged() {
        let path = std::env::temp_dir().join(format!(
            "fw-recovery-{}-{}.jsonl",
            std::process::id(),
            now_unix()
        ));
        let first = "{\"line\":\"ignored\"}\r\n";
        fs::write(&path, first).unwrap();
        let chunk = read_chunk(&path, 0);
        let end = chunk.1;
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"line\":\"ESTOP new\"}\n")
            .unwrap();
        let off = collect(chunk, end, now_unix(), &Map::new(), &mut Vec::new());
        assert_eq!(off, first.len() as u64);
        let (lines, next, _) = read_from(&path, off);
        assert_eq!(threshold_lines(&lines), ["ESTOP new"]);
        assert_eq!(next, file_size(&path));
        fs::remove_file(path).unwrap();
    }
}
