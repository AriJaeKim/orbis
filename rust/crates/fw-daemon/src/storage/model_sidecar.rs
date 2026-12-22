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

pub(crate) fn select(mut value: Value, primary: &Path, limit: usize) -> io::Result<Value> {
    if let Some(next) = value.get_mut("pending") {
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
    let changed = !regular_exists_no_follow(primary)? || read(primary, limit)? != bytes;
    // Resolve an interrupted commit before another primary-only edit can
    // invalidate its selector (or accidentally match an abandoned edit).
    if changed && prior == next && regular_exists_no_follow(sidecar)? {
        let existing: Value = serde_json::from_slice(&read(sidecar, limit)?)?;
        if existing.get("pending").is_some() {
            atomic(sidecar, prior, None)?;
        }
    }
    if changed && prior != next {
        let union = stage(prior, bytes, next)?;
        if union.len() > limit {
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
