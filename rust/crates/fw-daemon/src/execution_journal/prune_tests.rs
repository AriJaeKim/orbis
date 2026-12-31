use super::prune::MAX_SETTLED_SCHEDULE_UNKNOWNS;
use super::*;
use crate::storage::tests::temp_root;
use std::collections::BTreeSet;

fn reserve(dir: &Path, id: &str, root: &str) -> Admission {
    Ticket::begin_submitted(dir, "occurrence", id, &"body", root, None).unwrap()
}

/// Reserve `id` and leave its outcome unknown.
fn unresolved(dir: &Path, id: &str) {
    let Admission::New(ticket) = reserve(dir, id, &schedule_root(id)) else {
        panic!("{id} was not admitted")
    };
    ticket.unknown().unwrap();
}

fn fill_key(root: &str) -> String {
    digest(&("fill", root)).unwrap()
}

/// Fill the journal after its existing unresolved rows. Row `i` finished `i` ms
/// after the first one, and rows are stored newest first.
pub(crate) fn fill(dir: &Path, root: impl Fn(usize) -> String) {
    mutate(dir, |rows, _| {
        let first = rows[0].clone();
        for i in (rows.len()..MAX_TRACKED_REQUEST_IDS).rev() {
            let mut row = first.clone();
            row.root = root(i);
            row.key = fill_key(&row.root);
            row.finished_ms = first.finished_ms.map(|at| at + i as i64);
            rows.push(row);
        }
        Ok(((), true))
    })
    .unwrap();
}

/// Roots of the receipts still in the journal.
pub(crate) fn inline_roots(dir: &Path) -> BTreeSet<String> {
    mutate(dir, |rows, _| {
        Ok((rows.iter().map(|row| row.root.clone()).collect(), false))
    })
    .unwrap()
}

fn overflow_files(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| entry.unwrap().file_name().into_string().ok())
        .filter(|name| name.starts_with("execution-unknown-"))
        .collect()
}

fn scheduled(i: usize) -> String {
    schedule_root(&format!("filled-{i}"))
}

#[test]
fn settled_schedule_receipts_stay_bounded_and_shrink_an_old_overflow() {
    const OLD_FILES: usize = 413;
    let dir = temp_root("prune-bounded");
    unresolved(&dir, "first");
    // Files left by a daemon that never pruned them.
    let template = mutate(&dir, |rows, _| Ok((rows[0].clone(), false))).unwrap();
    for i in 0..OLD_FILES {
        let mut row = template.clone();
        row.key = digest(&("old", i)).unwrap();
        row.root = schedule_root(&format!("old-{i}"));
        std::fs::write(
            overflow_path(&dir, &row.key),
            serde_json::to_vec(&row).unwrap(),
        )
        .unwrap();
    }
    fill(&dir, scheduled);
    unresolved(&dir, "one more");
    assert_eq!(overflow_files(&dir), Vec::<String>::new());
    assert_eq!(inline_roots(&dir).len(), MAX_SETTLED_SCHEDULE_UNKNOWNS + 1);
    // Two more journals of failures never spill a file again.
    for round in 0..2 {
        fill(&dir, |i| schedule_root(&format!("round-{round}-{i}")));
        unresolved(&dir, &format!("after {round}"));
        assert_eq!(overflow_files(&dir), Vec::<String>::new());
        assert!(inline_roots(&dir).len() <= MAX_SETTLED_SCHEDULE_UNKNOWNS + 1);
    }
}

#[test]
fn pruning_drops_the_oldest_receipts_and_keeps_the_newest() {
    let dir = temp_root("prune-order");
    unresolved(&dir, "first");
    fill(&dir, scheduled);
    let Admission::New(ticket) = reserve(&dir, "new", "root") else {
        panic!()
    };
    ticket.release().unwrap();
    let newest = MAX_TRACKED_REQUEST_IDS - MAX_SETTLED_SCHEDULE_UNKNOWNS..MAX_TRACKED_REQUEST_IDS;
    assert_eq!(inline_roots(&dir), newest.map(scheduled).collect());
}

#[test]
fn a_full_journal_spills_its_oldest_ambiguous_receipt() {
    let dir = temp_root("prune-spill-order");
    let Admission::New(ticket) = reserve(&dir, "first", "root_first") else {
        panic!()
    };
    ticket.unknown().unwrap();
    fill(&dir, |i| format!("root_{i}"));
    let spilled = |key: &str| overflow_path(&dir, key).exists();
    let Admission::New(ticket) = reserve(&dir, "second", "root") else {
        panic!()
    };
    assert!(spilled(&digest(&("occurrence", "first")).unwrap()));
    assert_eq!(overflow_files(&dir).len(), 1);
    ticket.unknown().unwrap();
    assert!(matches!(reserve(&dir, "third", "root"), Admission::New(_)));
    assert!(spilled(&fill_key("root_1")));
    assert_eq!(overflow_files(&dir).len(), 2);
}

#[test]
fn receipts_that_are_not_settled_schedule_runs_are_never_pruned() {
    let dir = temp_root("prune-preserve");
    unresolved(&dir, "first");
    // The oldest rows. Age alone must not remove any of them.
    let kept = [
        "client_request",
        "sched-0123456789abcdef",
        "sched-nightly",
        "p_prompt",
    ];
    let archived_row = mutate(&dir, |rows, _| {
        let mut row = rows[0].clone();
        row.key = digest(&"archived")?;
        row.root = "p_archived".into();
        Ok((row, false))
    })
    .unwrap();
    let archive = overflow_path(&dir, &archived_row.key);
    std::fs::write(&archive, serde_json::to_vec(&archived_row).unwrap()).unwrap();
    let broken = overflow_path(&dir, &digest(&"broken").unwrap());
    std::fs::write(&broken, b"broken").unwrap();
    fill(&dir, |i| {
        kept.get(i - 1)
            .map_or_else(|| scheduled(i), |root| (*root).into())
    });
    mutate(&dir, |rows, _| {
        // Two schedule rows that other code still owns.
        for row in rows.iter_mut() {
            row.pinned = row.root == scheduled(10);
            row.loop_key = (row.root == scheduled(11)).then(|| fill_key("loop"));
        }
        Ok(((), true))
    })
    .unwrap();
    unresolved(&dir, "one more");
    let left = inline_roots(&dir);
    for root in kept
        .into_iter()
        .map(str::to_owned)
        .chain([scheduled(10), scheduled(11)])
    {
        assert!(left.contains(&root), "{root}");
    }
    assert!(!left.contains(&scheduled(12)));
    assert!(archive.exists() && broken.exists());
}

#[test]
fn an_unreadable_schedule_store_protects_every_receipt() {
    let dir = temp_root("prune-unreadable");
    std::fs::write(dir.join(crate::schedules::SCHEDULES_FILE_NAME), b"{corrupt").unwrap();
    unresolved(&dir, "first");
    fill(&dir, scheduled);
    unresolved(&dir, "one more");
    // Every receipt survives, and the oldest one moves to a file.
    assert_eq!(inline_roots(&dir).len(), MAX_TRACKED_REQUEST_IDS);
    assert_eq!(overflow_files(&dir).len(), 1);
    assert!(matches!(
        reserve(&dir, "first", &schedule_root("first")),
        Admission::Replay(_)
    ));
}
