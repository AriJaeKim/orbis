//! Read complete records, preserving the boundary between history and live appends.
use super::*;
use crate::core_compat::pacing::saved_view_time;
use crate::turn_budget::USAGE_RESERVE;

fn active_line(raw: &[u8], now: f64, status: &Map<String, Value>, history: bool) -> Option<String> {
    let doc = parse_strict(raw, strict_limits()).ok()?;
    let stamp = ["ts", "at", "timestamp", "created_at", "time"]
        .iter()
        .find_map(|key| doc.get(key).and_then(saved_view_time));
    // Legacy live appends may lack a timestamp. History must prove freshness.
    if stamp.map_or(history, |t| !(0.0..=STALE_S).contains(&(now - t)))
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
    // A newer nominal reading supersedes a threshold crossing in that window.
    if (line.starts_with("USAGE SESSION ") || line.starts_with("USAGE WEEKLY "))
        && status
            .get("updated_at")
            .and_then(saved_view_time)
            .is_some_and(|t| stamp.is_some_and(|stamp| t > stamp))
        && delivery::pace(status, false).is_some_and(|(_, escalated)| !escalated)
    {
        return None;
    }
    let line = threshold_line(&doc)?;
    (!history || (delivery::hard(&line) && !delivery::warning(&line))).then_some(line)
}

pub(super) struct Batch<'a> {
    pub now: f64,
    pub status: &'a Map<String, Value>,
    pub alerts: &'a mut Vec<String>,
    pub lines: &'a mut Vec<String>,
    pub fits: &'a dyn Fn(&str) -> bool,
}

impl Batch<'_> {
    pub(super) fn collect(
        &mut self,
        (bytes, read_end, _): (Vec<u8>, u64, bool),
        snapshot_end: Option<u64>,
    ) -> u64 {
        let mut next = read_end - bytes.len() as u64;
        for raw in bytes.split_inclusive(|b| *b == b'\n') {
            let end = next + raw.len() as u64;
            if snapshot_end.is_some_and(|limit| end > limit) {
                break;
            }
            if let Some(line) = active_line(raw, self.now, self.status, snapshot_end.is_some()) {
                if !critical(&line) {
                    self.lines.push(line);
                } else if self.alerts.last() != Some(&line) {
                    if self.alerts.is_empty() {
                        // Only acknowledge a standalone oversized record after
                        // its replacement has passed the normal write/flush path.
                        if !(self.fits)(&line) {
                            self.alerts.push(
                                delivery::emergency(
                                    delivery::hard(&line) && !delivery::warning(&line),
                                )
                                .to_owned(),
                            );
                            return end;
                        }
                    } else {
                        let text = format!("{}\n{line}", self.alerts.join("\n"));
                        if !(self.fits)(&text)
                            || (snapshot_end.is_some()
                                && delivery::encode(
                                    crate::event::Wire::Standard,
                                    "UserPromptSubmit",
                                    false,
                                    &text,
                                )
                                .len()
                                    > USAGE_RESERVE)
                        {
                            break;
                        }
                    }
                    self.alerts.push(line);
                }
            }
            next = end;
        }
        next
    }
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
        let off = Batch {
            now: now_unix(),
            status: &Map::new(),
            alerts: &mut Vec::new(),
            lines: &mut Vec::new(),
            fits: &|_| true,
        }
        .collect(chunk, Some(end));
        assert_eq!(off, first.len() as u64);
        let (lines, next, _) = read_from(&path, off);
        assert_eq!(threshold_lines(&lines), ["ESTOP new"]);
        assert_eq!(next, file_size(&path));
        fs::remove_file(path).unwrap();
    }
}
