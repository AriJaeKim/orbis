//! Memory of cancelled epochs. A checkpoint that was delayed or reordered
//! behind its cancel must not recreate the mirror, even after restart. A source
//! keeps one high-water mark over every epoch it has retired, so new epochs keep
//! increasing when its clock moves backwards. No peer can evict that mark.
use super::*;

pub(super) const WATERMARKS: &str = "t3-handoff-cancel-watermarks.json";
/// Receiver cancellations kept for each sending peer.
pub(super) const MAX_WATERMARKS: usize = 1024;

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Store {
    #[serde(default)]
    floor: u64,
    #[serde(default)]
    marks: Vec<Watermark>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Watermark {
    source: String,
    id: String,
    epoch: u64,
}

// Callers hold the checkpoint lock.
fn read(root: &Path) -> Result<Store> {
    let path = root.join(WATERMARKS);
    if !storage::regular_exists_no_follow(&path).map_err(|_| UNAVAILABLE)? {
        return Ok(Store::default());
    }
    let bytes = storage::read(&path, MAX_BYTES).map_err(|_| UNAVAILABLE)?;
    serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)
}

fn save(root: &Path, store: &mut Store) -> Result<()> {
    loop {
        let bytes = serde_json::to_vec(store).map_err(|_| UNAVAILABLE)?;
        if bytes.len() <= MAX_BYTES {
            return storage::atomic_private(&root.join(WATERMARKS), &bytes)
                .map_err(|_| UNAVAILABLE);
        }
        // Take space from whichever peer holds the most.
        let mut held = std::collections::BTreeMap::<&str, usize>::new();
        for m in &store.marks {
            *held.entry(&m.source).or_default() += 1;
        }
        let largest = held
            .into_iter()
            .max_by_key(|(_, n)| *n)
            .map(|(peer, _)| peer.to_owned())
            .ok_or(UNAVAILABLE)?;
        let i = store.marks.iter().position(|m| m.source == largest);
        store.marks.remove(i.ok_or(UNAVAILABLE)?);
    }
}

/// Raise the source's own high-water mark.
pub(super) fn retire(root: &Path, epoch: u64) -> Result<()> {
    let mut store = read(root)?;
    store.floor = store.floor.max(epoch);
    save(root, &mut store)
}

/// Raise a receiver watermark for `(peer, id)`. A full peer evicts only its own
/// least recently cancelled entry.
pub(super) fn record(root: &Path, source: &str, id: &str, epoch: u64) -> Result<()> {
    if !host(source) || !identifier(id) {
        return Err(INVALID);
    }
    let mut store = read(root)?;
    let mut mark = Watermark {
        source: source.into(),
        id: id.into(),
        epoch,
    };
    let marks = &mut store.marks;
    if let Some(i) = marks.iter().position(|m| m.source == source && m.id == id) {
        mark.epoch = mark.epoch.max(marks.remove(i).epoch);
    }
    marks.push(mark);
    if marks.iter().filter(|m| m.source == source).count() > MAX_WATERMARKS
        && let Some(i) = marks.iter().position(|m| m.source == source)
    {
        marks.remove(i);
    }
    save(root, &mut store)
}

/// The highest epoch this source has retired, or zero.
pub(super) fn floor(root: &Path) -> Result<u64> {
    Ok(read(root)?.floor)
}

pub(super) fn cancelled(root: &Path, source: &str, id: &str, epoch: u64) -> Result<bool> {
    Ok(read(root)?
        .marks
        .iter()
        .any(|m| m.source == source && m.id == id && epoch <= m.epoch))
}
