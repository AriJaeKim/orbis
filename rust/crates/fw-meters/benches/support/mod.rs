const KIB: usize = 1024;
const MIB: usize = KIB * KIB;
/// Transcript size scanned per iteration.
const TRANSCRIPT_BYTES: usize = MIB;
const SHORT_ROW_BYTES: usize = 80;
const MEDIUM_ROW_BYTES: usize = 256;
/// Shorter records exercise compaction. A guard-sized row replaces the tail.
pub const RECORD_BYTES: [usize; 3] = [
    SHORT_ROW_BYTES,
    MEDIUM_ROW_BYTES,
    fw_meters::GUARD_BYTES as usize,
];
/// One real usage row per this many padded rows, so the ledger is not empty.
pub const USAGE_ROW_EVERY: usize = 64;

/// A Claude user row of exactly `bytes` bytes, newline included. The ledger
/// reader skips these without a JSON parse, as it does most transcript lines.
fn padded(bytes: usize, id: usize) -> String {
    let head = format!("{{\"type\":\"user\",\"id\":{id},\"pad\":\"");
    let tail = "\"}\n";
    let pad = bytes
        .checked_sub(head.len() + tail.len())
        .expect("record too short for its header");
    format!("{head}{}{tail}", "x".repeat(pad))
}

fn usage_row(id: usize) -> String {
    format!(
        concat!(
            r#"{{"type":"assistant","requestId":"req-{id}","timestamp":"2026-12-05T00:00:01Z","#,
            r#""message":{{"id":"msg-{id}","model":"claude-model","#,
            r#""usage":{{"input_tokens":{id},"output_tokens":1}}}}}}"#,
            "\n"
        ),
        id = id
    )
}

pub fn transcript(record_bytes: usize) -> String {
    let mut text = String::with_capacity(TRANSCRIPT_BYTES + record_bytes);
    let mut id: usize = 0;
    while text.len() < TRANSCRIPT_BYTES {
        if id.is_multiple_of(USAGE_ROW_EVERY) {
            text.push_str(&usage_row(id));
        } else {
            text.push_str(&padded(record_bytes, id));
        }
        id += 1;
    }
    text
}
