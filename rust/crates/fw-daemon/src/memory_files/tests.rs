use super::*;
use crate::storage::tests::{RedirectFixture, temp_root};

#[test]
fn parses_valid_slots_and_rejects_traversal_and_reserved_names() {
    assert_eq!(
        MemorySlot::parse_key("global__shared").unwrap(),
        MemorySlot::GlobalShared
    );
    assert_eq!(
        MemorySlot::parse_key("global__agent__neon").unwrap(),
        MemorySlot::GlobalAgent {
            agent_id: "neon".into()
        }
    );
    assert_eq!(
        MemorySlot::parse_key("project__orbis__shared").unwrap(),
        MemorySlot::ProjectShared {
            project_id: "orbis".into()
        }
    );
    assert_eq!(
        MemorySlot::parse_key("project__orbis__agent__astra").unwrap(),
        MemorySlot::ProjectAgent {
            project_id: "orbis".into(),
            agent_id: "astra".into()
        }
    );
    for bad in [
        "",
        "../etc/passwd",
        "global__agent__con",
        "global__agent__shared",
        "project__orbis__agent__a__b",
        "project__Upper__shared",
        "project__nul__shared",
        "unknown__slot",
    ] {
        assert!(MemorySlot::parse_key(bad).is_err(), "should reject {bad}");
    }
}

#[test]
fn enforces_create_only_and_mandatory_sha256_cas_with_crlf_preservation() {
    let store = MemoryFileStore::new(temp_root("fw-mem-cas"));
    let slot = MemorySlot::ProjectShared {
        project_id: "orbis".into(),
    };
    assert!(!store.get(&slot).unwrap().exists);

    // Creating without create_only fails with Conflict
    assert!(matches!(
        store.save(&slot, "hello\r\n", None, false, 1000),
        Err(MemoryFileError::Conflict {
            current_sha256: None
        })
    ));

    // Create succeeds and preserves raw CRLF bytes
    let created = store.save(&slot, "hello\r\n", None, true, 1000).unwrap();
    assert!(!created.backup_created);
    assert_eq!(created.memory_file.content, "hello\r\n");
    let sha1 = created.memory_file.sha256.clone().unwrap();

    // Second create_only fails with 409 carrying current SHA
    assert!(matches!(
        store.save(&slot, "dup", None, true, 2000),
        Err(MemoryFileError::Conflict { current_sha256: Some(ref s) }) if s == &sha1
    ));

    // Update without expected_sha256 fails with Conflict
    assert!(matches!(
        store.save(&slot, "v2", None, false, 2000),
        Err(MemoryFileError::Conflict { current_sha256: Some(ref s) }) if s == &sha1
    ));

    // Update with matching expected_sha256 succeeds and creates a backup
    let updated = store
        .save(&slot, "v2\r\n", Some(&sha1), false, 3000)
        .unwrap();
    assert!(updated.backup_created);
    assert_eq!(updated.memory_file.content, "v2\r\n");
    assert_eq!(store.list().unwrap().len(), 1);
}

#[test]
fn prunes_backups_without_touching_prefix_sibling_slots() {
    let store = MemoryFileStore::new(temp_root("fw-mem-prune"));
    let alpha = MemorySlot::GlobalAgent {
        agent_id: "alpha".into(),
    };
    let alpha_b = MemorySlot::GlobalAgent {
        agent_id: "alpha-b".into(),
    };

    let mut sha_a = store
        .save(&alpha, "a0", None, true, 100)
        .unwrap()
        .memory_file
        .sha256
        .unwrap();
    let sha_b = store
        .save(&alpha_b, "b0", None, true, 100)
        .unwrap()
        .memory_file
        .sha256
        .unwrap();
    let _ = store
        .save(&alpha_b, "b1", Some(&sha_b), false, 200)
        .unwrap();

    for i in 1..=14 {
        sha_a = store
            .save(&alpha, &format!("a{i}"), Some(&sha_a), false, 1000 + i)
            .unwrap()
            .memory_file
            .sha256
            .unwrap();
    }

    let backups: Vec<String> = fs::read_dir(store.backups_dir())
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().to_str().map(str::to_owned))
        .collect();
    let a_count = backups
        .iter()
        .filter(|n| parse_backup_timestamp(n, &alpha.key()).is_some())
        .count();
    let b_count = backups
        .iter()
        .filter(|n| parse_backup_timestamp(n, &alpha_b.key()).is_some())
        .count();
    assert_eq!(a_count, MAX_BACKUPS_PER_SLOT);
    assert_eq!(b_count, 1);
}

#[test]
fn rejects_oversized_content_and_redirected_roots() {
    let store = MemoryFileStore::new(temp_root("fw-mem-limits"));
    let slot = MemorySlot::GlobalShared;
    let huge = "x".repeat(MAX_MEMORY_FILE_BYTES + 1);
    assert!(matches!(
        store.save(&slot, &huge, None, true, 1),
        Err(MemoryFileError::ContentTooLarge { .. })
    ));
    assert!(matches!(
        store.save(&slot, "bad\0nul", None, true, 1),
        Err(MemoryFileError::InvalidInput(_))
    ));

    let fixture = RedirectFixture::new("fw-mem-redirect");
    let bad_store = MemoryFileStore::new(&fixture.link);
    assert!(bad_store.save(&slot, "nope", None, true, 1).is_err());
}
