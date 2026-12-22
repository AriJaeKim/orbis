//! Stage both generations. The primary rename commits the entire batch,
//! including sidecar-only edits to otherwise unchanged sibling records.
use super::{atomic, read, regular_exists_no_follow};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{io, path::Path};

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn record_hash(record: &impl Serialize) -> String {
    digest(&serde_json::to_vec(record).expect("serializable model record"))
}

// Both generations plus the pending envelope and primary digest.
pub(crate) fn staged_limit(limit: usize) -> usize {
    limit.saturating_mul(2).saturating_add(1024)
}

pub(crate) fn select(mut value: Value, primary: &Path, limit: usize) -> io::Result<Value> {
    if let Some(mut next) = value.as_object_mut().and_then(|obj| obj.remove("pending")) {
        let committed = regular_exists_no_follow(primary)?
            && next["primary_sha256"] == digest(&read(primary, limit)?);
        if committed {
            return Ok(next["extensions"].take());
        }
    }
    Ok(value)
}

pub(crate) fn stage(prior: &[u8], primary: &[u8], next: &[u8]) -> io::Result<Vec<u8>> {
    let mut union: Value = serde_json::from_slice(prior)?;
    union["pending"] = serde_json::json!({
        "primary_sha256": digest(primary),
        "extensions": serde_json::from_slice::<Value>(next)?,
    });
    Ok(serde_json::to_vec(&union)?)
}

pub(crate) fn commit(
    primary: &Path,
    bytes: &[u8],
    sidecar: &Path,
    prior: &[u8],
    next: &[u8],
    limit: usize,
) -> io::Result<()> {
    if next.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let changed = !regular_exists_no_follow(primary)? || read(primary, limit)? != bytes;
    // Resolve an interrupted commit before another primary-only edit can
    // invalidate its selector (or accidentally match an abandoned edit).
    if changed && prior == next && regular_exists_no_follow(sidecar)? {
        let existing: Value = serde_json::from_slice(&read(sidecar, staged_limit(limit))?)?;
        if existing.get("pending").is_some() {
            atomic(sidecar, prior, None)?;
        }
    }
    if changed && prior != next {
        let union = stage(prior, bytes, next)?;
        if union.len() > staged_limit(limit) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        atomic(sidecar, &union, None)?;
    }
    if changed {
        atomic(primary, bytes, None)?;
    }
    if prior != next {
        atomic(sidecar, next, None)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn delete_across_large_generations_recovers_either_primary() {
        let root = crate::storage::tests::temp_root("large-sidecar");
        let primary = root.join("primary");
        let sidecar = root.join("extensions");
        let limit = 1000;
        let mut records = serde_json::json!({"keep": "x".repeat(539), "drop": "y".repeat(40)});
        let prior = serde_json::to_vec(&records).unwrap();
        records.as_object_mut().unwrap().remove("drop");
        let next = serde_json::to_vec(&records).unwrap();
        assert_eq!((prior.len(), next.len()), (600, 550));
        commit(&primary, b"old", &sidecar, b"{}", &prior, limit).unwrap();
        let union = stage(&prior, b"new", &next).unwrap();
        assert!(union.len() > limit);
        atomic(&sidecar, &union, None).unwrap();
        let recover = || {
            let bytes = read(&sidecar, staged_limit(limit)).unwrap();
            select(serde_json::from_slice(&bytes).unwrap(), &primary, limit).unwrap()
        };
        assert_eq!(recover(), serde_json::from_slice::<Value>(&prior).unwrap());
        atomic(&primary, b"new", None).unwrap();
        assert_eq!(recover(), records);
        atomic(&primary, b"old", None).unwrap();
        commit(&primary, b"new", &sidecar, &prior, &next, limit).unwrap();
        assert_eq!(fs::read(primary).unwrap(), b"new");
        assert_eq!(fs::read(sidecar).unwrap(), next);
        let _ = fs::remove_dir_all(root);
    }
}
