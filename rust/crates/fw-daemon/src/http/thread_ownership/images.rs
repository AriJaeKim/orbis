//! Private, derived copies of raster attachments on locally owned T3 histories.
//! A single file per conversation makes replacement and deletion independent of
//! user-supplied IDs. Offsets and digests stay in the existing ownership record.
use super::*;
use crate::html_render_safety::image_mime_from_bytes;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};

const INDEX: &str = "_saved_images";
const MAX_IMAGES: usize = 512;
const MAX_ARCHIVE_BYTES: usize = 128 * 1024 * 1024;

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

pub(crate) fn visit_saved_uploads(dir: &Path, mut visit: impl FnMut(&str)) -> Result<()> {
    for (id, row) in links(dir)? {
        if owns_history(&id, &row) && row[OVERSIZED] != true {
            let detail = saved_history(dir, &id)?;
            for message in detail["messages"].as_array().ok_or_else(failed)? {
                for key in ["content", "text"] {
                    if let Some(text) = message[key].as_str() { visit(text); }
                }
                for id in message["metadata"]["upload_ids"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    visit(id);
                }
                for link in message["image_refs"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    visit(link);
                }
            }
        }
    }
    Ok(())
}

fn references(detail: &Value) -> impl Iterator<Item = &str> {
    detail["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .flat_map(|row| {
            let attachments = row["attachments"].as_array().into_iter().flatten()
                .filter(|item| item["type"] == "image")
                .filter_map(|item| item["id"].as_str().filter(|id| t3_chat::attachment_id(id)));
            let refs = row["image_refs"].as_array().into_iter().flatten()
                .filter_map(Value::as_str).filter_map(t3_chat::history::image_target_id);
            attachments.chain(refs)
        })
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
        fields.remove(OVERSIZED);
    }
    row
}

fn read_image(dir: &Path, thread: &str, entry: &Value) -> io::Result<t3_attachments::Image> {
    let invalid = || storage::invalid("invalid saved image");
    let offset = entry["offset"].as_u64().ok_or_else(invalid)?;
    let len = entry["len"].as_u64().ok_or_else(invalid)?;
    if len == 0
        || len > local_media::MAX_LOCAL_MEDIA_BYTES as u64
        || offset.checked_add(len).is_none_or(|end| end > MAX_ARCHIVE_BYTES as u64)
    {
        return Err(invalid());
    }
    let mut reader = open_archive(dir, thread)?;
    reader.seek(SeekFrom::Start(offset))?;
    let mut data = vec![0; len as usize];
    reader.read_exact(&mut data).map_err(|err| {
        if err.kind() == ErrorKind::UnexpectedEof { invalid() } else { err }
    })?;
    if blake3::hash(&data).to_hex().as_str() != entry["digest"].as_str().ok_or_else(invalid)? {
        return Err(invalid());
    }
    Ok((image_mime_from_bytes(&data).ok_or_else(invalid)?, data))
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
        let (_, bytes) = match t3_attachments::live_image(id, userdata) {
            Ok(Some(image)) => image,
            Err(response) if response.status != 503 => continue,
            Ok(None) | Err(_) => {
                let Some(entry) = link[INDEX].get(id) else { continue };
                match read_image(dir, thread, entry) {
                    Ok(image) => image,
                    Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => continue,
                    // A busy archive may contain valid copies. Retry the whole replacement later.
                    Err(_) => return None,
                }
            }
        };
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

// A replay may follow either side of the binary rename. Keep only entries
// whose bytes actually reached disk, including unchanged prior snapshots.
pub(super) fn reconcile(dir: &Path, thread: &str, row: &mut Value) {
    if let Some(index) = row.get_mut(INDEX).and_then(Value::as_object_mut) {
        index.retain(|_, entry| read_image(dir, thread, entry).is_ok());
        if index.is_empty() {
            *row = public_row(row);
        }
    }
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
        read_image(&dir, thread, entry).ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projected_image_refs_keep_large_threads_and_reject_other_routes() {
        let mut refs: Vec<_> = (0..459).map(|n| t3_chat::history::attachment_path(&format!("img{n}"))).collect();
        refs.push("https://example.org/img".into());
        refs.push(t3_chat::history::attachment_path("../outside"));
        let detail = json!({"messages":[{"image_refs":refs,"attachments":[{"type":"image","id":"img0"}]}]});
        assert_eq!(candidates(&detail).count(), 459);
    }

    #[test]
    fn unusable_prior_copy_does_not_block_other_images() {
        let root = storage::tests::TempDir::new("archive-backfill");
        let dir = root.path();
        let live = dir.join("attachments");
        std::fs::create_dir(&live).unwrap();
        let gif = b"GIF89a1234567";
        std::fs::write(live.join("new.gif"), gif).unwrap();
        let detail = json!({"messages":[{"attachments":[
            {"type":"image","id":"old"}, {"type":"image","id":"new"}
        ]}]});
        let check = |offset: u64, digest: &str| {
            let mut link = json!({(INDEX): {"old": {
                "offset": offset, "len": gif.len(), "digest": digest
            }}});
            let bytes = prepare(dir, "t", &mut link, &detail, Some(dir)).unwrap();
            assert_eq!(bytes, gif);
            assert!(link[INDEX].get("old").is_none());
            assert_eq!(link[INDEX]["new"]["offset"], 0);
        };
        let digest = blake3::hash(gif).to_hex();
        check(0, &digest); // Missing archive.
        persist(dir, "t", gif).unwrap();
        check(0, "corrupt");
        check(u64::MAX, &digest);
        check(1, &digest); // Truncated entry.
        std::fs::write(live.join("old.gif"), b"not a valid image").unwrap();
        check(0, &digest); // A live 415 overrides a valid saved copy.
    }
}
