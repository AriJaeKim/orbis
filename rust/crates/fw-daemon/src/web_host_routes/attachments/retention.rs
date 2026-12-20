//! Resolve references through the canonical stores only when something expires.
use super::*;
use std::collections::HashMap;
use std::time::{Duration, SystemTime};

struct Candidate {
    modified: SystemTime,
    referenced: bool,
}

type Candidates = HashMap<String, Candidate>;

pub(crate) fn expire_uploads(dir: &Path, threads: &Mutex<ThreadStore>, keep: &[Value]) {
    // Failed directory or history scans leave uploads intact. The next writer
    // still charges all bytes against the cap under UPLOAD_WRITER.
    let _ = sweep(dir, threads, keep);
}

fn sweep(dir: &Path, threads: &Mutex<ThreadStore>, keep: &[Value]) -> io::Result<()> {
    crate::storage::verify_dir_no_reparse(dir)?;
    let now = SystemTime::now();
    let ttl = Duration::from_secs(UPLOAD_TTL_SECS);
    let mut candidates = Candidates::new();
    scan_uploads(dir, |id, meta| {
        if let Ok(modified) = meta.modified()
            && now.duration_since(modified).is_ok_and(|age| age > ttl)
        {
            candidates.insert(
                id.to_owned(),
                Candidate {
                    modified,
                    referenced: false,
                },
            );
        }
    })?;
    if candidates.is_empty() {
        return Ok(());
    }

    // Appointment recovery may take the project writer, which precedes threads.
    let state_dir = threads
        .lock()
        .map_err(|_| io::Error::other("thread lock"))?
        .state_dir()
        .to_owned();
    crate::http::visit_saved_uploads(&state_dir, |text| mark_text(text, &mut candidates))
        .map_err(|_| io::Error::other("saved thread unavailable"))?;

    let store = threads
        .lock()
        .map_err(|_| io::Error::other("thread lock"))?;
    let _writer = UPLOAD_WRITER.lock().unwrap_or_else(|e| e.into_inner());
    mark_thread_references(&store, keep, &mut candidates)?;
    for (id, candidate) in candidates {
        let path = dir.join(id);
        // A concurrent sweep may have refreshed the file during history reads.
        let Ok((file, meta)) = crate::storage::regular(
            &path,
            std::fs::File::options()
                .read(true)
                .write(candidate.referenced),
        ) else {
            continue;
        };
        if meta.modified().ok() != Some(candidate.modified) {
            continue;
        }
        if candidate.referenced {
            if crate::storage::reject_hard_links(&file).is_ok() {
                let _ = file.set_modified(now);
            }
        } else {
            drop(file);
            let _ = std::fs::remove_file(path);
        }
    }
    Ok(())
}

fn mark(candidates: &mut Candidates, id: &str) {
    if let Some(entry) = candidates.get_mut(id) {
        entry.referenced = true;
    }
}

fn mark_thread_references(
    store: &ThreadStore,
    keep: &[Value],
    candidates: &mut Candidates,
) -> io::Result<()> {
    for id in keep.iter().filter_map(|v| v["upload_id"].as_str()) {
        mark(candidates, id);
    }
    for thread in store.list_metadata().map_err(io::Error::other)? {
        let row = store.get_thread(&thread.id).map_err(io::Error::other)?;
        for message in row.messages {
            if let Some(meta) = message.metadata
                && let Some(ids) = meta["upload_ids"].as_array()
            {
                for id in ids.iter().filter_map(Value::as_str) {
                    mark(candidates, id);
                }
            }
            mark_text(&message.content, candidates);
        }
    }
    Ok(())
}

fn mark_text(text: &str, candidates: &mut Candidates) {
    // Both plain Markdown and percent-encoded local media URLs end in a
    // daemon filename. Cover legacy prose and fenced references too.
    for (start, _) in text.match_indices(UPLOAD_ID_PREFIX) {
        let tail = &text[start..];
        let len = tail
            .bytes()
            .take(96)
            .take_while(|b| b.is_ascii_alphanumeric() || b"_-.".contains(b))
            .count();
        mark(candidates, tail[..len].trim_end_matches('.'));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn referenced_upload_gets_a_fresh_ttl_and_skips_the_next_sweep() {
        let root = crate::storage::tests::TempDir::new("upload-retention");
        let store = Mutex::new(ThreadStore::open(root.path()).unwrap());
        let dir = root.path().join("uploads");
        std::fs::create_dir(&dir).unwrap();
        let id = "att-kept.png";
        let path = dir.join(id);
        std::fs::File::create(&path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        expire_uploads(&dir, &store, &[serde_json::json!({"upload_id": id})]);
        let refreshed = path.metadata().unwrap().modified().unwrap();
        assert!(refreshed.elapsed().unwrap() < Duration::from_secs(UPLOAD_TTL_SECS));

        // No expired candidates means no history reads, even with a broken history.
        std::fs::write(root.path().join("t3-thread-links.json"), b"invalid").unwrap();
        sweep(&dir, &store, &[]).unwrap();
        assert_eq!(path.metadata().unwrap().modified().unwrap(), refreshed);
    }
}
