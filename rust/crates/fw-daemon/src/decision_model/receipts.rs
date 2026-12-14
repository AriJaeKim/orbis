use super::*;
use crate::storage;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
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
        let clean = |s: &str| match s {
            "routine" | "complex" | "restricted" | "review" | "coding" | "research" | "fast"
            | "escalate" | "accept" | "revise" | "pass" | "fail" | "unknown" | "light" => {
                s.to_owned()
            }
            _ => {
                let digest = format!("{:x}", Sha256::digest(s.as_bytes()));
                format!("hash:{}", &digest[..16])
            }
        };
        let mut row = serde_json::to_vec(&serde_json::json!({
        "timestamp":chrono::Utc::now(),"question_id":clean(&d.question_id),
        "predicted_label":d.predicted_label.as_deref().map(clean),"confidence":d.confidence,"normalized_entropy":d.normalized_entropy,
        "escalated":d.escalated,"backend":d.provenance,"actual_outcome":outcome.map(clean)
        }))?;
        row.push(b'\n');
        if row.len() as u64 > limit {
            return Err(io::Error::other("oversize receipt"));
        }
        if self
            .0
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(storage::invalid(
                "receipt directory contains parent traversal",
            ));
        }
        storage::ensure_dir_no_reparse(&self.0)?;
        let lock_path = self.0.join("decision_receipts.lock");
        storage::regular_exists_no_follow(&lock_path)?;
        let (lock, _) = storage::regular(
            &lock_path,
            OpenOptions::new().read(true).create(true).append(true),
        )?;
        lock.lock()?;
        let path = self.0.join(NAME);
        let backup = self.0.join("decision_receipts.1.jsonl");
        storage::regular_exists_no_follow(&backup)?;
        let open = || {
            storage::regular_exists_no_follow(&path)?;
            storage::regular(&path, OpenOptions::new().create(true).append(true))
                .map(|(file, _)| file)
        };
        let mut file = open()?;
        if file.metadata()?.len() > limit - row.len() as u64 {
            drop(file);
            storage::verify_file_no_reparse(&path)?;
            storage::regular_exists_no_follow(&backup)?;
            fs::rename(&path, &backup)?;
            file = open()?;
        }
        file.write_all(&row)
    }
}
