//! Receiver-side memory of cancellations. A checkpoint that was delayed or
//! reordered behind its cancel must not recreate the mirror, even after restart.
use super::*;

pub(super) const WATERMARKS: &str = "t3-handoff-cancel-watermarks.json";
pub(super) const MAX_WATERMARKS: usize = 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Watermark {
    source: String,
    id: String,
    epoch: u64,
}

// Callers hold the checkpoint lock.
fn read(root: &Path) -> Result<Vec<Watermark>> {
    let path = root.join(WATERMARKS);
    if !storage::regular_exists_no_follow(&path).map_err(|_| UNAVAILABLE)? {
        return Ok(Vec::new());
    }
    let bytes = storage::read(&path, MAX_BYTES).map_err(|_| UNAVAILABLE)?;
    serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)
}

/// Raise the watermark for `(source, id)`. The least recently cancelled entry
/// is evicted once the store is full.
pub(super) fn record(root: &Path, source: &str, id: &str, epoch: u64) -> Result<()> {
    if !host(source) || !identifier(id) {
        return Err(INVALID);
    }
    let mut marks = read(root)?;
    let mut mark = Watermark {
        source: source.into(),
        id: id.into(),
        epoch,
    };
    if let Some(i) = marks.iter().position(|m| m.source == source && m.id == id) {
        mark.epoch = mark.epoch.max(marks.remove(i).epoch);
    }
    marks.push(mark);
    loop {
        let bytes = serde_json::to_vec(&marks).map_err(|_| UNAVAILABLE)?;
        if marks.len() <= MAX_WATERMARKS && bytes.len() <= MAX_BYTES {
            return storage::atomic_private(&root.join(WATERMARKS), &bytes)
                .map_err(|_| UNAVAILABLE);
        }
        marks.remove(0);
    }
}

pub(super) fn cancelled(root: &Path, source: &str, id: &str, epoch: u64) -> Result<bool> {
    Ok(read(root)?
        .iter()
        .any(|m| m.source == source && m.id == id && epoch <= m.epoch))
}
