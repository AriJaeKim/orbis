//! Resolve references through the canonical stores only when something expires.
use super::*;
use std::collections::HashMap;

pub(crate) fn expire_uploads(dir: &Path, threads: &Mutex<ThreadStore>, keep: &[Value]) {
    // The following writer measures again under UPLOAD_WRITER. On any incomplete
    // history read leave files intact and let that measurement enforce the cap.
    if crate::storage::verify_dir_no_reparse(dir).is_err() {
        return;
    }
    let Ok(store) = threads.lock() else { return };
    let _writer = UPLOAD_WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let _ = evict_and_measure_uploads(dir, Some(&store), keep);
}

pub(super) fn exclude_references(
    store: &ThreadStore,
    keep: &[Value],
    candidates: &mut HashMap<String, u64>,
) -> io::Result<()> {
    for id in keep.iter().filter_map(|v| v["upload_id"].as_str()) {
        candidates.remove(id);
    }
    for thread in store.list_metadata().map_err(io::Error::other)? {
        if candidates.is_empty() {
            return Ok(());
        }
        let row = store.get_thread(&thread.id).map_err(io::Error::other)?;
        for message in row.messages {
            if let Some(meta) = message.metadata
                && let Some(ids) = meta["upload_ids"].as_array()
            {
                for id in ids.iter().filter_map(Value::as_str) {
                    candidates.remove(id);
                }
            }
            exclude_text(&message.content, candidates);
        }
    }
    crate::http::visit_saved_uploads(store.state_dir(), |text| exclude_text(text, candidates))
        .map_err(|_| io::Error::other("saved thread unavailable"))
}

fn exclude_text(text: &str, candidates: &mut HashMap<String, u64>) {
    // Both plain Markdown and percent-encoded local media URLs end in a
    // daemon filename. Cover legacy prose and fenced references too.
    for (start, _) in text.match_indices(UPLOAD_ID_PREFIX) {
        let tail = &text[start..];
        let len = tail
            .bytes()
            .take(96)
            .take_while(|b| b.is_ascii_alphanumeric() || b"_-.".contains(b))
            .count();
        candidates.remove(tail[..len].trim_end_matches('.'));
    }
}
