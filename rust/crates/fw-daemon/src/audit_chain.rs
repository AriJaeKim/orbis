//! SHA-256 links for the two existing rotating JSONL logs. The domain is the
//! active filename. Wire order is fixed by each record's Serialize implementation.
use fw_core::storage::{FileFingerprint, VerifiedDir};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{io, path::Path, time::Duration};

const RETRY_DELAY: Duration = Duration::from_millis(25);
type Snapshot = [Option<FileFingerprint>; 2];

const ROTATE_BYTES: u64 = 256 * 1024;
// VerifiedDir rotates *before the next write*. Allow one bounded row of overshoot.
const ROW_BYTES: usize = 16 * 1024;
pub(crate) const READ_BYTES: usize = ROTATE_BYTES as usize + ROW_BYTES;
const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

pub(crate) struct Log(pub &'static str, pub &'static str);

#[derive(Serialize, Deserialize)]
struct Entry<T> {
    #[serde(flatten)]
    record: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    prev_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entry_hash: Option<String>,
}

#[derive(Default)]
struct History {
    tip: Option<String>,
    legacy: bool,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid audit chain")
}

impl Log {
    fn digest<T: Serialize>(&self, unsigned: &Entry<T>) -> io::Result<String> {
        let mut hash = Sha256::new();
        hash.update(self.0.as_bytes());
        hash.update([0]);
        hash.update(serde_json::to_vec(unsigned).map_err(|_| invalid())?);
        Ok(hex::encode(hash.finalize()))
    }

    fn inspect<T: Serialize + DeserializeOwned>(&self, dir: &VerifiedDir) -> io::Result<History> {
        let mut history = History::default();
        for name in [self.1, self.0] {
            if !dir.regular_exists(name)? {
                continue;
            }
            let bytes = dir.bounded_read(name, READ_BYTES)?;
            // Rotation renames the old active file before creating and writing its
            // successor. In either crash window retain the verified backup tip.
            if name == self.0 && bytes.is_empty() && (history.tip.is_some() || history.legacy) {
                continue;
            }
            let rows = bytes.strip_suffix(b"\n").ok_or_else(invalid)?;
            for (index, line) in rows.split(|&b| b == b'\n').enumerate() {
                if line.len() >= ROW_BYTES {
                    return Err(invalid());
                }
                let mut row: Entry<T> = serde_json::from_slice(line).map_err(|_| invalid())?;
                // Reject duplicate, unknown or null fields, including partially stripped links.
                if serde_json::to_vec(&row).map_err(|_| invalid())? != line {
                    return Err(invalid());
                }
                match (row.prev_hash.as_deref(), row.entry_hash.take()) {
                    (None, None) if history.tip.is_none() => history.legacy = true,
                    (Some(prev), Some(actual)) => {
                        // Only the first retained backup row may point outside the window.
                        let boundary = name == self.1 && index == 0;
                        if prev.len() != GENESIS.len()
                            || !prev
                                .bytes()
                                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                            || (!boundary && prev != history.tip.as_deref().unwrap_or(GENESIS))
                            || actual != self.digest(&row)?
                        {
                            return Err(invalid());
                        }
                        history.tip = Some(actual);
                    }
                    _ => return Err(invalid()),
                }
            }
        }
        Ok(history)
    }

    // Called only inside the corresponding mutation lock. Never reseed over damage.
    pub(crate) fn append_locked<T: Serialize + DeserializeOwned>(
        &self,
        dir: &VerifiedDir,
        record: &T,
    ) -> io::Result<()> {
        let prev = self
            .inspect::<T>(dir)?
            .tip
            .unwrap_or_else(|| GENESIS.into());
        let mut row = Entry {
            record,
            prev_hash: Some(prev),
            entry_hash: None,
        };
        row.entry_hash = Some(self.digest(&row)?);
        let mut line = serde_json::to_vec(&row).map_err(|_| invalid())?;
        line.push(b'\n');
        if line.len() > ROW_BYTES {
            return Err(invalid());
        }
        dir.rotating_append(self.0, self.1, ROTATE_BYTES, &line)
    }

    fn snapshot(&self, dir: &VerifiedDir) -> io::Result<Snapshot> {
        Ok([dir.file_fingerprint(self.1)?, dir.file_fingerprint(self.0)?])
    }

    // Writers already hold their store lock. Only doctor needs a bounded retry.
    fn inspect_stable(
        &self,
        dir: &VerifiedDir,
        mut read: impl FnMut() -> io::Result<History>,
    ) -> io::Result<History> {
        let before = self.snapshot(dir)?;
        let first = read();
        let after = self.snapshot(dir)?;
        if before == after
            && !matches!(&first, Err(e) if matches!(
                e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::Interrupted
            ))
        {
            return first;
        }

        std::thread::sleep(RETRY_DELAY);
        let retry = self.snapshot(dir)?;
        let second = read();
        let end = self.snapshot(dir)?;
        // A stable retry can resolve an in-place append. Different generations
        // cannot corroborate each other, even if one looks internally valid.
        let ids = |pair: Snapshot| pair.map(|file| file.map(|f| f.id));
        if retry != end || ids(before) != ids(after) || ids(after) != ids(retry) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        second
    }

    /// No store locks or writes on a diagnostic read. Never return row data or I/O details.
    pub(crate) fn status<T: Serialize + DeserializeOwned>(&self, dir: &Path) -> &'static str {
        let result = std::path::absolute(dir)
            .and_then(|p| VerifiedDir::strict(&p))
            .and_then(|dir| self.inspect_stable(&dir, || self.inspect::<T>(&dir)));
        match result {
            Ok(history) if history.legacy => "legacy_prefix",
            Ok(history) if history.tip.is_some() => "verified",
            Ok(_) => "absent",
            Err(err) if err.kind() == io::ErrorKind::InvalidData => "invalid",
            Err(_) => "unknown",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;
    use std::fs;

    const LOG: Log = Log("actions.jsonl", "actions.jsonl.1");

    #[derive(Serialize, Deserialize)]
    struct Action {
        id: String,
    }

    fn action(id: &str) -> Action {
        Action { id: id.into() }
    }

    #[test]
    fn audit_rejects_edits_deletions_reordering_and_partial_writes() {
        let tmp = TempDir::new("audit-chain");
        let root = tmp.path();
        let dir = VerifiedDir::strict(root).unwrap();
        let file = root.join(LOG.0);
        for id in ["one", "two", "three"] {
            LOG.append_locked(&dir, &action(id)).unwrap();
        }
        let raw = fs::read_to_string(&file).unwrap();
        let rows: Vec<_> = raw.split_inclusive('\n').collect();
        let first: serde_json::Value = serde_json::from_str(rows[0]).unwrap();
        let second: serde_json::Value = serde_json::from_str(rows[1]).unwrap();
        assert_eq!(first["prev_hash"], GENESIS);
        assert_eq!(first["entry_hash"], second["prev_hash"]);
        let unsigned = format!(
            r#"actions.jsonl{}{{"id":"one","prev_hash":"{GENESIS}"}}"#,
            '\0'
        );
        assert_eq!(first["entry_hash"], hex::encode(Sha256::digest(unsigned)));
        assert_eq!(LOG.status::<Action>(root), "verified");
        for changed in [
            raw.replace("two", "bad"),
            raw.replace("prev_hash", "wrong"),
            raw.replace("entry_hash", "wrong"),
            [rows[0], rows[2]].concat(),
            [rows[1], rows[0], rows[2]].concat(),
            format!("{raw}{{\"id\":\"legacy\"}}\n"),
            raw.trim_end().to_owned(),
        ] {
            fs::write(&file, &changed).unwrap();
            assert_eq!(LOG.status::<Action>(root), "invalid");
            assert!(LOG.append_locked(&dir, &action("four")).is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), changed);
        }
    }

    #[test]
    fn audit_preserves_old_rows_and_verifies_across_rotation() {
        let tmp = TempDir::new("audit-rotate");
        let root = tmp.path();
        let dir = VerifiedDir::strict(root).unwrap();
        let file = root.join(LOG.0);
        let backup = root.join(LOG.1);
        let legacy = "{\"id\":\"legacy\"}\n";
        fs::write(&file, legacy).unwrap();
        LOG.append_locked(&dir, &action("new")).unwrap();
        assert!(fs::read_to_string(&file).unwrap().starts_with(legacy));
        assert_eq!(LOG.status::<Action>(root), "legacy_prefix");
        let large = action(&"x".repeat(14 * 1024));
        for _ in 0..40 {
            LOG.append_locked(&dir, &large).unwrap();
        }
        assert_eq!(LOG.status::<Action>(root), "verified");
        let prior = fs::read_to_string(&backup).unwrap();
        fs::write(&backup, &prior[..prior.trim_end().rfind('\n').unwrap() + 1]).unwrap();
        assert_eq!(LOG.status::<Action>(root), "invalid");
    }

    fn resume_rotation(empty_active: bool) {
        let tmp = TempDir::new("audit-crash");
        let root = tmp.path();
        let dir = VerifiedDir::strict(root).unwrap();
        let active = root.join(LOG.0);
        let backup = root.join(LOG.1);
        LOG.append_locked(&dir, &action("before")).unwrap();
        fs::rename(&active, &backup).unwrap();
        if empty_active {
            fs::write(&active, []).unwrap();
        }
        assert_eq!(LOG.status::<Action>(root), "verified");
        LOG.append_locked(&dir, &action("after")).unwrap();
        let row =
            |path| serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap()).unwrap();
        assert_eq!(row(active)["prev_hash"], row(backup)["entry_hash"]);
        assert_eq!(LOG.status::<Action>(root), "verified");
    }

    #[test]
    fn resumes_missing_active_after_rotation() {
        resume_rotation(false);
    }

    #[test]
    fn resumes_empty_active_after_rotation() {
        resume_rotation(true);
    }

    #[test]
    fn rotation_during_inspection_is_unknown_even_after_a_valid_retry() {
        let tmp = TempDir::new("audit-race");
        let root = tmp.path();
        let dir = VerifiedDir::strict(root).unwrap();
        LOG.append_locked(&dir, &action("original")).unwrap();
        let mut reads = 0;
        let result = LOG.inspect_stable(&dir, || {
            reads += 1;
            if reads == 1 {
                fs::rename(root.join(LOG.0), root.join(LOG.1)).unwrap();
                LOG.append_locked(&dir, &action("next")).unwrap();
                return Err(invalid());
            }
            LOG.inspect::<Action>(&dir)
        });
        assert_eq!(reads, 2);
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::Interrupted);
        assert_eq!(LOG.status::<Action>(root), "verified");
    }

    #[test]
    fn retries_a_transient_invalid_row_or_in_place_append_once() {
        let tmp = TempDir::new("audit-retry");
        let dir = VerifiedDir::strict(tmp.path()).unwrap();
        LOG.append_locked(&dir, &action("original")).unwrap();
        for append in [false, true] {
            let mut reads = 0;
            let result = LOG.inspect_stable(&dir, || {
                reads += 1;
                if reads == 1 {
                    if !append {
                        return Err(invalid());
                    }
                    LOG.append_locked(&dir, &action("next")).unwrap();
                }
                LOG.inspect::<Action>(&dir)
            });
            assert!(result.is_ok());
            assert_eq!(reads, 2);
        }
    }
}
