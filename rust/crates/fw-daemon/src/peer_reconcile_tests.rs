use super::*;
impl Replica {
    fn insert(&mut self, scope: &str, id: &str, c: ReplicaClock, value: u8) {
        let mut rows = Projection::default();
        rows.add(scope, "host-a", id, value).unwrap();
        let k = *rows.0.keys().next().unwrap();
        self.apply(&[record(k, c, value)]).unwrap();
    }
}

#[test]
fn five_changes_in_ten_thousand() {
    let mut a = Replica::default();
    let stamp = ReplicaClock::default();
    let mut rows = Projection::default();
    for id in 0..10_000 {
        rows.add("shared", "host-a", &format!("BL-{id:04}"), 1)
            .unwrap();
    }
    let data: Vec<_> = rows
        .0
        .into_iter()
        .map(|(id, v)| record(id, stamp, v))
        .collect();
    a.apply(&data).unwrap();
    let mut b = a.clone();
    let mut expected = a.clone();
    for (i, id) in [0, 2500, 5000, 7500, 9999].iter().enumerate() {
        let target = if i % 2 == 0 { &mut b } else { &mut a };
        let id = format!("BL-{id:04}");
        let clock = stamp.tick(100, None).unwrap();
        target.insert("shared", &id, clock, 2);
        expected.insert("shared", &id, clock, 2);
    }
    let (mut rounds, mut bytes) = (0, 0);
    a.reconcile(|request| {
        let reply = b.respond(request)?;
        rounds += 1;
        // Include both project tags in the binary HTTP bodies.
        bytes += request.len() + reply.len() + 2 * PROJECT_TAG;
        Ok(reply)
    })
    .unwrap();
    eprintln!("5/10000: {rounds} rounds, {bytes} wire bytes");
    assert!(rounds <= 3);
    assert!(bytes <= 1024);
    assert!(a.records == expected.records && b.records == expected.records);
}

#[test]
fn same_id_cell_collision_and_invalid_reply() {
    let version = |millis| {
        let mut set = Replica::default();
        set.insert(
            "shared",
            "same",
            ReplicaClock {
                millis,
                ..Default::default()
            },
            1,
        );
        set
    };
    // Both hashes land in buckets 6, 2, 0.
    let mut a = version(7);
    let mut b = version(17);
    let mut diff = Range::default().sketch(&a);
    xor(
        diff.as_flattened_mut(),
        Range::default().sketch(&b).as_flattened(),
    );
    assert!(peel(diff).is_none());
    a.reconcile(|request| b.respond(request)).unwrap();
    assert_eq!(a.records, version(17).records);
    assert_eq!(b.records, a.records);
    let mut empty = Replica::default();
    let result = empty.reconcile(|request| {
        let mut reply = b.respond(request)?;
        *reply.last_mut().unwrap() = 7;
        Ok(reply)
    });
    assert_eq!(result, Err(Error::InvalidFrame));
    assert_eq!(empty, Replica::default());
}

#[test]
fn dense_ranges_split_and_corruption_is_atomic() {
    let mut a = Replica::default();
    for i in 0..64 {
        a.insert("shared", &i.to_string(), ReplicaClock::default(), 0);
    }
    let mut b = Replica::default();
    let mut rounds = 0;
    a.reconcile(|request| {
        rounds += 1;
        b.respond(request)
    })
    .unwrap();
    assert!(rounds > 1);
    assert_eq!(a.records, b.records);
    let mut bad = Range::default().request(&a);
    bad[HEADER] ^= 1;
    assert_eq!(b.respond(&bad), Err(Error::Mismatch));
    bad.extend(b"lease=secret");
    assert_eq!(b.respond(&bad), Err(Error::InvalidFrame));
    assert_eq!(a.records, b.records);
}

fn row(origin: &str, value: u8) -> Projection {
    let mut p = Projection::default();
    p.add("shared", origin, "BL-0001", value).unwrap();
    p
}

#[test]
fn skew_rejected_in_both_directions_before_mutation() {
    for millis in [now() + SKEW + 60_000, u64::MAX] {
        let mut poison = Replica::default();
        poison.insert(
            "shared",
            "id",
            ReplicaClock {
                millis,
                ..Default::default()
            },
            1,
        );
        let mut local = Replica::default();
        assert_eq!(
            local.respond(&Range::default().request(&poison)),
            Err(Error::InvalidFrame)
        );
        assert_eq!(
            local.reconcile(|_| {
                let mut reply = vec![1];
                reply.extend(poison.fingerprint());
                reply.extend(poison.records.values().next().unwrap());
                Ok(reply)
            }),
            Err(Error::InvalidFrame)
        );
        assert_eq!(local, Replica::default());
    }
}

#[test]
fn restart_remembers_remote_winner_and_next_local_edit_is_causal() {
    let mut local = View::restore(Saved::default(), "a").unwrap();
    local.refresh(row("a", 1), 100).unwrap();
    let mut remote = View::restore(Saved::default(), "b").unwrap();
    remote.refresh(row("a", 2), now() + 4_000).unwrap();
    local
        .replica
        .reconcile(|q| remote.replica.respond(q))
        .unwrap();
    let winner = *remote.replica.records.values().next().unwrap();
    assert!(local.replica.clock() > stamp(&winner));
    let saved = serde_json::to_vec(&local.save()).unwrap();
    let mut restarted = View::restore(serde_json::from_slice(&saved).unwrap(), "a").unwrap();
    assert!(!restarted.refresh(row("a", 1), 500).unwrap());
    assert_eq!(restarted.replica.records[&key(&winner)], winner);
    let before = restarted.replica.clock();
    restarted.refresh(row("a", 3), 501).unwrap();
    assert!(restarted.replica.clock() > before);
    assert_eq!(restarted.replica.records[&key(&winner)][28], 3);
}

#[test]
fn independent_origins_and_tombstones_survive_stale_sync() {
    assert!(Projection::default().add("", "a", "BL-0001", 1).is_err());
    let mut a = View::default();
    let mut b = View::default();
    a.refresh(row("a", 1), 1).unwrap();
    b.refresh(row("b", 2), 1).unwrap();
    a.replica.reconcile(|q| b.replica.respond(q)).unwrap();
    assert_eq!(a.replica.records.len(), 2);
    let mut stale = b.replica.clone();
    a.refresh(Projection::default(), 2).unwrap();
    b.replica.reconcile(|q| a.replica.respond(q)).unwrap();
    stale.reconcile(|q| b.replica.respond(q)).unwrap();
    assert_eq!(stale.records, a.replica.records);
    let mut values: Vec<_> = stale.records.values().map(|r| r[28]).collect();
    values.sort();
    assert_eq!(values, [2, TOMBSTONE]);
}

#[test]
fn capacity_and_request_limits_are_atomic() {
    let mut full = Replica::default();
    let data: Vec<_> = (0..MAX_RECORDS)
        .map(|i| record((i as u128).rotate_right(8), ReplicaClock::default(), 1))
        .collect();
    full.apply(&data).unwrap();
    let before = full.fingerprint();
    let extra = record(999_999, ReplicaClock::default(), 1);
    assert_eq!(full.apply(&[extra]), Err(Error::Capacity));
    let mut other = full.clone();
    let mut partitions = BTreeSet::new();
    full.reconcile(|frame| {
        if frame[0] == 0 {
            return Ok(vec![0]);
        }
        assert_eq!(frame[0], 4);
        partitions.insert(frame[1]);
        other.respond(frame)
    }).unwrap();
    assert_eq!(partitions.len(), 16);
    assert_eq!(before, full.fingerprint());
    let mut empty = Replica::default();
    let mut sender = Replica::default();
    sender.apply(&data[..=MAX_DELTA]).unwrap();
    let mut reply = vec![1];
    reply.extend(sender.fingerprint());
    reply.extend(data[..=MAX_DELTA].as_flattened());
    assert_eq!(
        empty.reconcile(|_| Ok(reply.clone())),
        Err(Error::InvalidFrame)
    );
    assert_eq!(
        empty.respond(&Range::default().request(&sender)),
        Ok(vec![0])
    );
    assert_eq!(empty, Replica::default());
    let mut bad = Range::default().request(&empty);
    bad[HEADER] ^= 1;
    let mut single = Replica::default();
    single.apply(&[extra]).unwrap();
    let original = single.clone();
    assert_eq!(single.respond(&bad), Err(Error::Mismatch));
    assert_eq!(single, original);
}

#[test]
fn removed_outside_range_is_rejected_without_mutation() {
    let mut replica = Replica::default();
    let r = record(u128::MAX, ReplicaClock::default(), 1);
    replica.apply(&[r]).unwrap();
    let before = replica.clone();
    let range = Range { start: 0, bits: 1 };
    let root = range.root(&replica);
    assert_eq!(
        replica.receive(range, &[r], &[], &root, false, 100),
        Err(Error::InvalidFrame)
    );
    assert_eq!(replica, before);
}

#[test]
fn commit_only_changed_rows_and_restore_clock() {
    let dir = crate::storage::tests::TempDir::new("replica-restart");
    let path = dir.path().join(database());
    let mut view = View::load(&path, &[1; 32], "origin").unwrap();
    for value in [1, 2] {
        let mut rows = Projection::default();
        rows.add("p", "origin", "stable", 1).unwrap();
        rows.add("p", "origin", "changing", value).unwrap();
        view.refresh(rows, 100).unwrap();
        assert_eq!(view.replica.pending.len(), if value == 1 { 2 } else { 1 });
        view.persist(&path, &[1; 32]).unwrap();
        let other = View::load(&path, &[2; 32], "origin").unwrap();
        assert!(other.replica.records.is_empty());
        assert_eq!(other.replica.clock.millis, 0);
        let loaded = View::load(&path, &[1; 32], "origin").unwrap();
        assert_eq!(loaded.replica, view.replica);
        assert_eq!(loaded.local, view.local);
        view = loaded;
    }
}

#[test]
fn fixed_clock_skew_boundary_for_request_and_reply() {
    let now = 1_000_000;
    for reply in [false, true] {
        for offset in [5_000, 5_001] {
            let mut sender = Replica::default();
            sender.insert(
                "shared",
                "id",
                ReplicaClock {
                    millis: now + offset,
                    ..Default::default()
                },
                2,
            );
            let mut receiver = Replica::default();
            let r = *sender.records.values().next().unwrap();
            let result = receiver.receive(
                Range::default(),
                &[],
                &[r],
                &sender.fingerprint(),
                reply,
                now,
            );
            if offset == 5_000 {
                result.unwrap();
                assert_eq!(receiver.records, sender.records);
                assert!(receiver.clock > stamp(&r));
            } else {
                assert_eq!(result, Err(Error::InvalidFrame));
                assert_eq!(receiver, Replica::default());
            }
        }
    }
}

#[test]
fn concurrent_bookmark_edits_converge_and_keep_writer_after_restart() {
    let dir = crate::storage::tests::TempDir::new("replica-concurrent");
    let path = dir.path().join(database());
    let mut a = View::restore(Saved::default(), "a").unwrap();
    let mut b = View::restore(Saved::default(), "b").unwrap();
    // Each peer edits all 100 shared keys independently before exchanging.
    let mut left = Projection::default();
    let mut right = Projection::default();
    let start = now() - 100;
    for i in 0..100 {
        let id = i.to_string();
        left.add("", "bookmarks", &id, 4).unwrap();
        right.add("", "bookmarks", &id, 5).unwrap();
        a.refresh(Projection(left.0.clone()), start + i).unwrap();
        b.refresh(Projection(right.0.clone()), start + 4_999 + i)
            .unwrap();
    }
    let expected = b.replica.records.clone();
    a.replica.reconcile(|q| b.replica.respond(q)).unwrap();
    b.replica.reconcile(|q| a.replica.respond(q)).unwrap();
    assert_eq!(expected.len(), 100);
    for (view, scope, origin, rows) in [(&mut a, [1; 32], "a", left), (&mut b, [2; 32], "b", right)]
    {
        assert_eq!(view.replica.records, expected);
        view.persist(&path, &scope).unwrap();
        let mut restored = View::load(&path, &scope, origin).unwrap();
        assert!(!restored.refresh(rows, start + 10_000).unwrap());
        assert_eq!(restored.replica, view.replica);
        let db = rusqlite::Connection::open(&path).unwrap();
        let mut stmt = db
            .prepare("SELECT id,version,hlc,origin FROM winner_metadata WHERE scope=?1")
            .unwrap();
        let mut rows = stmt.query([scope]).unwrap();
        let mut count = 0;
        while let Some(row) = rows.next().unwrap() {
            let id = u128::from_be_bytes(row.get(0).unwrap());
            let r = expected[&id];
            assert_eq!(row.get::<_, Vec<u8>>(1).unwrap(), &r[16..]);
            assert_eq!(row.get::<_, Vec<u8>>(2).unwrap(), &r[16..28]);
            assert_eq!(
                row.get::<_, Vec<u8>>(3).unwrap(),
                stamp(&r).replica.to_be_bytes()
            );
            count += 1;
        }
        assert_eq!(count, 100);
    }
}

#[test]
fn invalid_local_metadata_is_rejected_on_reload() {
    let dir = crate::storage::tests::TempDir::new("replica-invalid-local");
    let path = dir.path().join(database());
    let mut view = View::load(&path, &[1; 32], "origin").unwrap();
    view.refresh(row("origin", 1), 100).unwrap();
    view.persist(&path, &[1; 32]).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE winners SET local=?1", [TOMBSTONE])
        .unwrap();
    assert!(matches!(
        View::load(&path, &[1; 32], "origin"),
        Err(Error::Storage)
    ));
}

#[test]
fn projection_capacity_allows_edits_and_preserves_tombstones_on_overflow() {
    let mut rows = Projection::default();
    rows.add("project", "host", "one", 1).unwrap();
    let id = *rows.0.keys().next().unwrap();
    for i in 1..MAX_RECORDS {
        rows.0.insert((i as u128).rotate_right(8), 1);
    }
    rows.add("project", "host", "one", 2).unwrap();
    assert_eq!(rows.add("project", "host", "extra", 1), Err(Error::Capacity));
    let mut view = View::default();
    view.refresh(rows, 10).unwrap();
    let mut changed = Projection(view.local.clone());
    changed.0.remove(&id);
    view.refresh(changed, 11).unwrap();
    let before = view.replica.clone();
    assert_eq!(view.replica.records[&id][28], TOMBSTONE);
    let mut replacement = Projection(view.local.clone());
    replacement.add("project", "host", "extra", 1).unwrap();
    assert_eq!(view.refresh(replacement, 12), Err(Error::Capacity));
    assert_eq!(view.replica, before);
    assert_eq!(view.local.len(), MAX_RECORDS - 1);
}
