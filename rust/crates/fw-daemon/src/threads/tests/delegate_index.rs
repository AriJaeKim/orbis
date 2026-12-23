use super::*;
use crate::{
    storage::tests::TempDir,
    threads::{NewDelegate, NewThread},
};
use chrono::Utc;

fn store(root: &TempDir) -> ThreadStore {
    let store = ThreadStore::open(root.path()).unwrap();
    let parent = NewThread {
        id: Some("parent".into()),
        title: "Parent".into(),
        provider: "codex".into(),
        model: "test".into(),
        project_id: None,
    };
    store.create_thread(parent, Utc::now()).unwrap();
    store
}

fn spawn(store: &ThreadStore, id: &str, at: &str) {
    let run = NewDelegate {
        id: Some(id.into()),
        parent_thread_id: "parent".into(),
        provider: "codex".into(),
        model: "test".into(),
        worktree: None,
    };
    store.create_delegate(run, at.parse().unwrap()).unwrap();
}

fn finish(store: &ThreadStore, id: &str, summary: &str, at: &str) {
    let at = at.parse().unwrap();
    store
        .transition_delegate(id, DelegateState::Working, None, at)
        .unwrap();
    store
        .transition_delegate(id, DelegateState::Completed, Some(summary.into()), at)
        .unwrap();
}

/// Move a file's last write into the past, as if it had been quiet since.
fn age(store: &ThreadStore, id: &str) {
    let old = SystemTime::now() - std::time::Duration::from_secs(60);
    let path = store.delegates_dir.join(format!("{id}.json"));
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(old)
        .unwrap();
}

fn parsed(store: &ThreadStore) -> usize {
    store.delegate_index.lock().unwrap().parsed
}

fn ids<'a>(rows: impl IntoIterator<Item = &'a DelegateRow>) -> Vec<&'a str> {
    rows.into_iter().map(|row| row.id.as_str()).collect()
}

#[test]
fn rereads_only_changed_files_and_follows_writes_from_other_stores() {
    let root = TempDir::new("delegate-index-cache");
    let reader = store(&root);
    let writer = ThreadStore::open(root.path()).unwrap();
    for (id, at) in [("a", "2026-01-01T00:00:00Z"), ("b", "2026-01-02T00:00:00Z")] {
        spawn(&writer, id, at);
        age(&writer, id);
    }
    let first = reader.delegate_index().unwrap();
    assert_eq!(ids(first.after(None)), ["b", "a"]);
    assert_eq!(first.counts("parent"), (2, 2));
    assert_eq!(parsed(&reader), 2);
    // Nothing changed: no file is opened and the snapshot is shared.
    assert!(Arc::ptr_eq(&first, &reader.delegate_index().unwrap()));
    assert_eq!(parsed(&reader), 2);

    // Update.
    finish(&writer, "a", "done", "2026-01-03T00:00:00Z");
    let next = reader.delegate_index().unwrap();
    assert_eq!(parsed(&reader), 3);
    assert_eq!(ids(next.after(None)), ["a", "b"]);
    assert_eq!(next.counts("parent"), (2, 1));
    assert_eq!(
        next.after(None).next().unwrap().summary.as_deref(),
        Some("done")
    );
    // A just-written file is read again, because a second write could share its
    // timestamp. Identical content keeps the snapshot.
    assert!(Arc::ptr_eq(&next, &reader.delegate_index().unwrap()));
    assert_eq!(parsed(&reader), 4);
    age(&writer, "a");
    reader.delegate_index().unwrap();
    assert_eq!(parsed(&reader), 5);
    reader.delegate_index().unwrap();
    assert_eq!(parsed(&reader), 5);

    // Create and delete in one step, so the number of files is unchanged.
    spawn(&writer, "c", "2026-01-04T00:00:00Z");
    fs::remove_file(writer.delegates_dir.join("b.json")).unwrap();
    let last = reader.delegate_index().unwrap();
    assert_eq!(ids(last.after(None)), ["c", "a"]);
    assert_eq!(last.counts("parent"), (2, 1));

    // A failed refresh reports the error and loses nothing.
    let path = writer.delegates_dir.join("a.json");
    let good = fs::read(&path).unwrap();
    fs::remove_file(writer.delegates_dir.join("c.json")).unwrap();
    fs::write(&path, b"bad").unwrap();
    assert!(reader.delegate_index().is_err());
    fs::write(&path, good).unwrap();
    assert_eq!(ids(reader.delegate_index().unwrap().after(None)), ["a"]);
}

#[test]
fn a_quiet_directory_is_not_scanned_again_until_a_write() {
    let root = TempDir::new("delegate-index-quiet");
    let reader = store(&root);
    let writer = ThreadStore::open(root.path()).unwrap();
    spawn(&writer, "a", "2026-01-01T00:00:00Z");
    let scans = || reader.delegate_index.lock().unwrap().scans;
    // A fresh write is never trusted, however often the list is polled.
    reader.delegate_index().unwrap();
    reader.delegate_index().unwrap();
    assert_eq!(scans(), 2);
    std::thread::sleep(Duration::from_millis(2200));
    let quiet = reader.delegate_index().unwrap();
    assert_eq!(scans(), 3);
    assert!(Arc::ptr_eq(&quiet, &reader.delegate_index().unwrap()));
    assert_eq!(scans(), 3);

    // Update, create and delete each show on the very next read.
    finish(&writer, "a", "done", "2026-01-02T00:00:00Z");
    assert_eq!(reader.delegate_index().unwrap().counts("parent"), (1, 0));
    std::thread::sleep(Duration::from_millis(2200));
    reader.delegate_index().unwrap();
    spawn(&writer, "b", "2026-01-03T00:00:00Z");
    assert_eq!(reader.delegate_index().unwrap().counts("parent"), (2, 1));
    std::thread::sleep(Duration::from_millis(2200));
    reader.delegate_index().unwrap();
    fs::remove_file(writer.delegates_dir.join("b.json")).unwrap();
    assert_eq!(reader.delegate_index().unwrap().counts("parent"), (1, 0));

    // An edit in place waits for the periodic scan.
    std::thread::sleep(Duration::from_millis(2200));
    reader.delegate_index().unwrap();
    let before = scans();
    let at = Instant::now().checked_sub(MAX_SCAN_AGE);
    if let (Some(at), Some(last)) = (at, reader.delegate_index.lock().unwrap().scanned.as_mut()) {
        last.at = at;
    }
    reader.delegate_index().unwrap();
    assert_eq!(scans(), before + usize::from(at.is_some()));
}

#[test]
fn a_store_write_invalidates_even_if_the_directory_stamp_stands_still() {
    let root = TempDir::new("delegate-index-epoch");
    let reader = store(&root);
    let writer = reader.clone();
    spawn(&writer, "a", "2026-01-01T00:00:00Z");
    std::thread::sleep(Duration::from_millis(2200));
    assert_eq!(reader.delegate_index().unwrap().counts("parent"), (1, 1));

    // Pretend the filesystem did not move the directory stamp for this write.
    finish(&writer, "a", "done", "2026-01-02T00:00:00Z");
    std::thread::sleep(Duration::from_millis(2200));
    let stamp = dir_stamp(&reader.delegates_dir, SystemTime::now()).unwrap();
    {
        let mut cache = reader.delegate_index.lock().unwrap();
        cache.scanned.as_mut().unwrap().dir = stamp;
    }
    assert_eq!(reader.delegate_index().unwrap().counts("parent"), (1, 0));
}

#[test]
fn children_page_from_running_to_oldest_without_gaps() {
    let root = TempDir::new("delegate-index-pages");
    let store = store(&root);
    for i in 0..9 {
        let id = format!("d{i}");
        // Pairs share an instant, so the ID must break ties.
        spawn(&store, &id, &format!("2026-01-0{}T00:00:00Z", 1 + i / 2));
        if i > 1 {
            finish(
                &store,
                &id,
                "ok",
                &format!("2026-01-0{}T00:00:00Z", 1 + i / 2),
            );
        }
    }
    let index = store.delegate_index().unwrap();
    let first = index.children("parent", None, 3, 100);
    // The oldest two still run, so they lead. Three finished ones follow.
    assert_eq!(
        ids(first.rows.iter().copied()),
        ["d0", "d1", "d8", "d6", "d7"]
    );
    assert_eq!((first.total, first.running), (9, 2));
    let key = DelegateKey::decode(&first.next.unwrap().encode()).unwrap();
    let second = index.children("parent", Some(&key), 3, 100);
    assert_eq!(ids(second.rows.iter().copied()), ["d4", "d5", "d2"]);
    let last = index.children("parent", second.next.as_ref(), 3, 100);
    assert_eq!(ids(last.rows.iter().copied()), ["d3"]);
    assert!(last.next.is_none());
    // The running rows of a first page are bounded too, and paging reaches the rest.
    let capped = index.children("parent", None, 1, 0);
    assert_eq!(ids(capped.rows.iter().copied()), ["d0"]);
    let rest = index.children("parent", capped.next.as_ref(), 1, 0);
    assert_eq!(ids(rest.rows.iter().copied()), ["d1"]);
    assert_eq!(index.children("other", None, 3, 100).total, 0);
    // A deleted cursor row does not break the next page.
    fs::remove_file(store.delegates_dir.join("d7.json")).unwrap();
    let index = store.delegate_index().unwrap();
    let again = index.children("parent", Some(&key), 3, 100);
    assert_eq!(ids(again.rows.iter().copied()), ["d4", "d5", "d2"]);
    for bad in [
        "",
        "zz",
        "3a",
        &hex::encode("2:1:a"),
        &hex::encode("0:x:a"),
        &hex::encode("0:1:"),
    ] {
        assert!(DelegateKey::decode(bad).is_none(), "{bad}");
    }
}
