use super::observed::{NOW_MS, SIX_HOURS_MS, SIX_HOURS_SECS, service};
use super::*;

fn create(store: &ScheduleStore, name: &str) -> String {
    store
        .create(interval_req(name, SIX_HOURS_SECS), NOW_MS)
        .unwrap()
        .id
}

#[test]
fn a_value_may_hold_exactly_16_kib() {
    let store = ScheduleStore::in_memory();
    let id = create(&store, "notes");
    let full = "é".repeat(MAX_NOTEPAD_VALUE_BYTES / 2);
    let view = store.notepad_set(&id, "k", &full, NOW_MS).unwrap();
    assert_eq!(view.entries[0].value.len(), MAX_NOTEPAD_VALUE_BYTES);
    assert_eq!(
        store.notepad_set(&id, "k", &format!("{full}x"), NOW_MS),
        Err(ScheduleError::NotepadValueTooLarge(MAX_NOTEPAD_VALUE_BYTES + 1))
    );
    assert_eq!(store.notepad(&id).unwrap(), view, "a refused write changes nothing");
}

#[test]
fn a_notepad_may_hold_exactly_64_kib_of_keys_and_values() {
    let store = ScheduleStore::in_memory();
    let id = create(&store, "notes");
    let value = "v".repeat(MAX_NOTEPAD_VALUE_BYTES - 1);
    for key in ["a", "b", "c"] {
        store.notepad_set(&id, key, &value, NOW_MS).unwrap();
    }
    assert_eq!(
        store.notepad_set(&id, "d", &format!("{value}v"), NOW_MS),
        Err(ScheduleError::NotepadFull(MAX_NOTEPAD_TOTAL_BYTES + 1))
    );
    let view = store.notepad_set(&id, "d", &value, NOW_MS).unwrap();
    assert_eq!(view.total_bytes, MAX_NOTEPAD_TOTAL_BYTES);
    // Replacing counts the new value instead of the old one.
    store.notepad_set(&id, "a", &value, NOW_MS + 1).unwrap();
    assert_eq!(
        store.notepad_set(&id, "e", "", NOW_MS),
        Err(ScheduleError::NotepadFull(MAX_NOTEPAD_TOTAL_BYTES + 1))
    );
    // Every schedule has its own budget.
    let other = create(&store, "other");
    store.notepad_set(&other, "a", &value, NOW_MS).unwrap();
}

#[test]
fn entries_are_replaced_removed_and_cleared() {
    let store = ScheduleStore::in_memory();
    let id = create(&store, "notes");
    assert!(store.notepad(&id).unwrap().entries.is_empty());
    assert!(store.notepad_remove(&id, None).unwrap().entries.is_empty());
    store.notepad_set(&id, " b ", "1", NOW_MS).unwrap();
    store.notepad_set(&id, "b", "2", NOW_MS + 1).unwrap();
    let view = store.notepad_set(&id, "a", "", NOW_MS).unwrap();
    let rows: Vec<_> = view
        .entries
        .iter()
        .map(|e| (e.key.as_str(), e.value.as_str(), e.updated_at_ms))
        .collect();
    assert_eq!(rows, [("a", "", NOW_MS), ("b", "2", NOW_MS + 1)]);
    assert_eq!(store.notepad_remove(&id, Some("b")).unwrap().entries.len(), 1);
    assert_eq!(store.notepad_remove(&id, Some("b")).unwrap().entries.len(), 1);
    assert!(store.notepad_remove(&id, None).unwrap().entries.is_empty());
}

#[test]
fn bad_keys_and_unknown_schedules_are_refused() {
    let store = ScheduleStore::in_memory();
    let id = create(&store, "notes");
    let longest = "é".repeat(MAX_NOTEPAD_KEY_CHARS);
    store.notepad_set(&id, &longest, "v", NOW_MS).unwrap();
    for key in ["", "  ", "a\nb", &format!("{longest}x")] {
        assert!(invalid_input(store.notepad_set(&id, key, "v", NOW_MS)));
    }
    assert!(invalid_input(store.notepad_set(&id, "k", "a\0b", NOW_MS)));
    let missing = ScheduleError::NotFound("missing".into());
    assert_eq!(store.notepad("missing"), Err(missing.clone()));
    assert_eq!(store.notepad_set("missing", "k", "v", NOW_MS), Err(missing.clone()));
    assert_eq!(store.notepad_remove("missing", None), Err(missing));
}

#[test]
fn deleting_a_schedule_deletes_only_its_rows() {
    let dir = temp_test_dir("schedule-notepad");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&path).unwrap();
    let (gone, kept) = (create(&store, "gone"), create(&store, "kept"));
    for id in [&gone, &kept] {
        store.notepad_set(id, "k", "v", NOW_MS).unwrap();
    }
    drop(store);
    let store = ScheduleStore::open(&path).unwrap();
    assert_eq!(store.notepad(&gone).unwrap().entries.len(), 1, "notes are durable");
    store.delete(&gone).unwrap();
    let rows: Vec<String> = rusqlite::Connection::open(dir.join("schedule-state.sqlite3"))
        .unwrap()
        .prepare("SELECT job_id FROM schedule_notepad")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows, [kept]);
    assert_eq!(store.notepad(&gone), Err(ScheduleError::NotFound(gone)));
}

#[test]
fn notes_reach_the_next_prompt_and_an_empty_notepad_leaves_it_alone() {
    let (service, dispatcher) = service(ScheduleStore::in_memory());
    let id = create(service.store(), "notes");
    let saved = service.store().get(&id).unwrap().unwrap().prompt;
    service.tick(NOW_MS + SIX_HOURS_MS);
    service.store().notepad_set(&id, "cursor", "row 42", NOW_MS).unwrap();
    service.tick(NOW_MS + 2 * SIX_HOURS_MS);
    let prompts = dispatcher.prompts();
    assert_eq!(prompts[0], saved);
    assert!(prompts[1].starts_with(&saved));
    assert!(prompts[1].contains("\n- cursor: row 42"));
    assert_eq!(service.store().get(&id).unwrap().unwrap().prompt, saved);
}

#[test]
fn reopen_prunes_orphaned_notepad_and_monitor_state_rows() {
    let dir = temp_test_dir("schedule-state-orphans");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&path).unwrap();
    let kept = create(&store, "kept");
    store.notepad_set(&kept, "k", "v", NOW_MS).unwrap();
    drop(store);

    // Simulate a crash between schedules.json persistence and SQLite cascade delete by
    // injecting orphaned rows for a schedule ID that no longer exists in schedules.json.
    let db_path = dir.join("schedule-state.sqlite3");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "INSERT INTO schedule_notepad (job_id, key, value, updated_at_ms) VALUES (?1, 'k', 'v', 1)",
        ["sched-orphan"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO schedule_monitor_state (job_id, config_sha256, output_sha256, excerpt, updated_at_ms)
         VALUES (?1, 'cfg', 'out', 'ex', 1), (?2, 'cfg', 'out', 'ex', 1)",
        [kept.as_str(), "sched-orphan"],
    )
    .unwrap();
    drop(conn);

    // Reopening reconciles schedule-state.sqlite3 against schedules.json.
    let reopened = ScheduleStore::open(&path).unwrap();
    assert_eq!(reopened.notepad(&kept).unwrap().entries.len(), 1);
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    for table in ["schedule_notepad", "schedule_monitor_state"] {
        let rows: Vec<String> = conn
            .prepare(&format!("SELECT job_id FROM {table} ORDER BY job_id"))
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, std::slice::from_ref(&kept), "{table}");
    }
}
