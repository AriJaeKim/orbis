use super::*;
use crate::storage;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::PathBuf,
};
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const HASH_PREFIX_HEX_LEN: usize = 16;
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
                format!("hash:{}", &digest[..HASH_PREFIX_HEX_LEN])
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
        storage::verify_local_path(&self.0, false)?;
        storage::ensure_dir_no_reparse(&self.0)?;
        let canon = self.0.canonicalize()?;
        storage::verify_local_path(&canon, true)?;
        let lock_path = self.0.join("decision_receipts.lock");
        storage::regular_exists_no_follow(&lock_path)?;
        let (lock, _) = storage::regular(
            &lock_path,
            OpenOptions::new().read(true).create(true).append(true),
        )?;
        storage::reject_hard_links(&lock)?;
        lock.lock()?;
        let path = self.0.join(NAME);
        let backup = self.0.join("decision_receipts.1.jsonl");
        if storage::regular_exists_no_follow(&backup)? {
            let (bf, _) = storage::regular(&backup, OpenOptions::new().read(true))?;
            storage::reject_hard_links(&bf)?;
        }
        let open = || -> io::Result<fs::File> {
            storage::regular_exists_no_follow(&path)?;
            let (file, _) = storage::regular(&path, OpenOptions::new().create(true).append(true))?;
            storage::reject_hard_links(&file)?;
            Ok(file)
        };
        let mut file = open()?;
        if file.metadata()?.len() > limit - row.len() as u64 {
            drop(file);
            storage::verify_file_no_reparse(&path)?;
            if storage::regular_exists_no_follow(&backup)? {
                let (bf, _) = storage::regular(&backup, OpenOptions::new().read(true))?;
                storage::reject_hard_links(&bf)?;
            }
            fs::rename(&path, &backup)?;
            file = open()?;
        }
        file.write_all(&row)
    }
}
