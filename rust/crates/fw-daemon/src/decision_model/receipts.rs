use super::*;
use fw_core::secrets::redact_string;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::PathBuf,
};
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const NAME: &str = "decision_receipts.jsonl";
pub struct ReceiptStore(pub PathBuf);
impl ReceiptStore {
    /// Append a new observation, optionally paired with a verified outcome.
    /// The stable sidecar lock also serializes rotation across processes.
    pub fn append(&self, d: &Decision, outcome: Option<&str>) -> io::Result<()> {
        self.write(d, outcome, MAX_BYTES)
    }
    pub(super) fn write(&self, d: &Decision, outcome: Option<&str>, limit: u64) -> io::Result<()> {
        let clean = |s: &str| {
            if s.len() > MAX_LABEL_BYTES
                || s.chars().any(char::is_whitespace)
                || s.contains(['=', ':'])
            {
                "[REDACTED]".to_owned()
            } else {
                redact_string(s)
            }
        };
        let mut row = serde_json::to_vec(&serde_json::json!({
        "timestamp":chrono::Utc::now(),"question_id":clean(&d.question_id),
        "predicted_label":d.predicted_label.as_deref().map(clean),"confidence":d.confidence,
        "escalated":d.escalated,"backend":d.provenance,"actual_outcome":outcome.map(clean)
        }))?;
        row.push(b'\n');
        if row.len() as u64 > limit {
            return Err(io::Error::other("oversize receipt"));
        }
        fs::create_dir_all(&self.0)?;
        let lock = File::options()
            .read(true)
            .create(true)
            .append(true)
            .open(self.0.join("decision_receipts.lock"))?;
        lock.lock()?;
        let path = self.0.join(NAME);
        let open = || OpenOptions::new().create(true).append(true).open(&path);
        let mut file = open()?;
        if file.metadata()?.len() > limit - row.len() as u64 {
            drop(file);
            fs::rename(&path, self.0.join("decision_receipts.1.jsonl"))?;
            file = open()?;
        }
        file.write_all(&row)
    }
}
