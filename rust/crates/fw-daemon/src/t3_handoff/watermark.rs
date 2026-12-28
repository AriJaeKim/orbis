//! Memory of cancelled epochs. A checkpoint that was delayed or reordered
//! behind its cancel must not recreate the mirror, even after restart. A source
//! keeps one high-water mark over every epoch it has retired, so new epochs keep
//! increasing when its clock moves backwards. No peer can evict that mark.
use super::*;

pub(super) const WATERMARKS: &str = "t3-handoff-cancel-watermarks.json";
/// Receiver cancellations kept for each sending peer.
pub(super) const MAX_WATERMARKS: usize = 1024;
/// Stored bytes of those cancellations. Identifiers can be long, so the count
/// alone would let one peer fill the store.
pub(super) const MAX_PEER_BYTES: usize = 128 * 1024;
// Raising the source floor must never fail for lack of space.
const FLOOR_ROOM: usize = 64;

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

fn save(root: &Path, store: &Store) -> Result<()> {
    let bytes = serde_json::to_vec(store).map_err(|_| UNAVAILABLE)?;
    if bytes.len() > MAX_BYTES {
        return Err("t3_cancel_capacity");
    }
    storage::atomic_private(&root.join(WATERMARKS), &bytes).map_err(|_| UNAVAILABLE)
}

fn size(mark: &Watermark) -> usize {
    // The separating comma included.
    serde_json::to_vec(mark).map_or(usize::MAX, |bytes| bytes.len() + 1)
}

/// Raise the source's own high-water mark.
pub(super) fn retire(root: &Path, epoch: u64) -> Result<()> {
    let mut store = read(root)?;
    store.floor = store.floor.max(epoch);
    save(root, &store)
}

/// Raise a receiver watermark for `(peer, id)`. A peer over its count or byte
/// quota, or writing into a full store, gives up only its own least recently
/// cancelled entries. An insertion that would need another peer's is refused.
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
    let mut total = serde_json::to_vec(&store).map_err(|_| UNAVAILABLE)?.len();
    let own = store.marks.iter().filter(|m| m.source == source);
    let (mut count, mut bytes) = own.fold((0, 0), |(n, b), m| (n + 1, b + size(m)));
    while count > MAX_WATERMARKS || bytes > MAX_PEER_BYTES || total > MAX_BYTES - FLOOR_ROOM {
        // The newest entry is the one being recorded.
        if count <= 1 {
            return Err("t3_cancel_capacity");
        }
        let i = store.marks.iter().position(|m| m.source == source);
        let gone = size(&store.marks.remove(i.ok_or(UNAVAILABLE)?));
        count -= 1;
        bytes -= gone;
        total -= gone;
    }
    save(root, &store)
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
