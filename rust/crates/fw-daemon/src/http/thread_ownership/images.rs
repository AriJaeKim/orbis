//! Private, derived copies of raster attachments on locally owned T3 histories.
//! A single file per conversation makes replacement and deletion independent of
//! user-supplied IDs. Offsets and digests stay in the existing ownership record.
use super::*;
use crate::html_render_safety::image_mime_from_bytes;
use std::io::{Read, Seek, SeekFrom};

const INDEX: &str = "_saved_images";
const MAX_IMAGES: usize = 64;
const MAX_ARCHIVE_BYTES: usize = 32 * 1024 * 1024;

fn path(dir: &Path, thread: &str) -> PathBuf {
    dir.join(format!("t3-images-{}.bin", blake3::hash(thread.as_bytes())))
}

fn open_archive(dir: &Path, thread: &str) -> std::io::Result<std::fs::File> {
    storage::verify_local_path(dir, false)?;
    storage::verify_dir_no_reparse(dir)?;
    // The Windows handle check compares the normalized DOS name. Canonicalize
    // the root only, so the final component is still opened without following.
    storage::open_local_file(&path(&dir.canonicalize()?, thread))
}

fn references(detail: &Value) -> impl Iterator<Item = &str> {
    detail["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .flat_map(|row| row["attachments"].as_array().into_iter().flatten())
        .filter(|item| item["type"] == "image")
        .filter_map(|item| item["id"].as_str().filter(|id| t3_chat::attachment_id(id)))
}

fn candidates(detail: &Value) -> impl Iterator<Item = &str> {
    let mut seen = std::collections::BTreeSet::new();
    references(detail)
        .filter(move |id| seen.insert(*id))
        .take(MAX_IMAGES)
}

pub(super) fn public_row(link: &Value) -> Value {
    let mut row = link.clone();
    if let Some(fields) = row.as_object_mut() {
        fields.remove(INDEX);
    }
    row
}

fn read_image(dir: &Path, thread: &str, entry: &Value) -> Option<t3_attachments::Image> {
    let offset = entry["offset"].as_u64()?;
    let len = entry["len"].as_u64()?;
    if len == 0
        || len > local_media::MAX_LOCAL_MEDIA_BYTES as u64
        || offset.checked_add(len)? > MAX_ARCHIVE_BYTES as u64
    {
        return None;
    }
    let mut reader = open_archive(dir, thread).ok()?;
    reader.seek(SeekFrom::Start(offset)).ok()?;
    let mut data = vec![0; len as usize];
    reader.read_exact(&mut data).ok()?;
    if blake3::hash(&data).to_hex().as_str() != entry["digest"].as_str()? {
        return None;
    }
    Some((image_mime_from_bytes(&data)?, data))
}

/// Prepare only from projected T3 attachments. Never follow URLs or paths from
/// message text. Prior copies survive disappearing source files, not denials.
pub(super) fn prepare(
    dir: &Path,
    thread: &str,
    link: &mut Value,
    detail: &Value,
    userdata: Option<&Path>,
) -> Option<Vec<u8>> {
    let mut index = serde_json::Map::new();
    let mut data = Vec::new();
    for id in candidates(detail) {
        let image = match t3_attachments::live_image(id, userdata) {
            Ok(Some(image)) => Some(image),
            Ok(None) => read_image(dir, thread, &link[INDEX][id]),
            Err(_) => None,
        };
        let Some((_, bytes)) = image else { continue };
        if bytes.len() > MAX_ARCHIVE_BYTES - data.len() {
            continue;
        }
        index.insert(
            id.to_owned(),
            json!({
                "offset": data.len(), "len": bytes.len(),
                "digest": blake3::hash(&bytes).to_hex().as_str(),
            }),
        );
        data.extend_from_slice(&bytes);
    }
    if index.is_empty() && link.get(INDEX).is_none() && references(detail).next().is_none() {
        return None;
    }
    let next = Value::Object(index);
    if link[INDEX] == next
        && !data.is_empty()
        && open_archive(dir, thread).is_ok_and(|file| {
            let mut hasher = blake3::Hasher::new();
            let limit = data.len() as u64;
            std::io::copy(&mut file.take(limit + 1), &mut hasher)
                .is_ok_and(|count| count == limit && hasher.finalize() == blake3::hash(&data))
        })
    {
        return None;
    }
    link[INDEX] = next;
    Some(data)
}

pub(super) fn persist(dir: &Path, thread: &str, data: &[u8]) -> std::io::Result<()> {
    if data.is_empty() {
        return storage::remove_if_present(&path(dir, thread));
    }
    storage::atomic_private_local(&path(dir, thread), data)
}

pub(super) fn needs_backfill(
    dir: &Path,
    thread: &str,
    link: &Value,
    detail: &Value,
    userdata: Option<&Path>,
) -> bool {
    let Some(index) = link.get(INDEX).and_then(Value::as_object) else {
        return references(detail).next().is_some();
    };
    if !index.is_empty() && !storage::regular_exists_no_follow(&path(dir, thread)).unwrap_or(false) {
        return true;
    }
    let Some(source) = userdata else { return false };
    if index.len() >= MAX_IMAGES {
        return false;
    }
    let remaining = index.values().fold(MAX_ARCHIVE_BYTES as u64, |remaining, entry| {
        remaining.saturating_sub(entry["len"].as_u64().unwrap_or(0))
    });
    remaining > 0 && candidates(detail).any(|id| {
        !index.contains_key(id) && t3_attachments::ready_for_archive(id, source, remaining)
    })
}

pub(super) fn lookup(svc: &SessionService, id: &str) -> Option<t3_attachments::Image> {
    let dir = root(svc).ok()?;
    // No ownership or snapshot I/O on a successful live image request.
    let _guard = projects::lock_writer(&dir).ok()?;
    let records = links(&dir).ok()?;
    records.iter().find_map(|(thread, link)| {
        let entry = link.get(INDEX)?.get(id)?;
        if !owns_history(thread, link) {
            return None;
        }
        let detail = saved_history(&dir, thread).ok()?;
        if !references(&detail).any(|item| item == id) {
            return None;
        }
        read_image(&dir, thread, entry)
    })
}
