use super::*;
use std::{cell::Cell, io};

thread_local! {
    static EDIT: Cell<Option<fn(&Path)>> = const { Cell::new(None) };
    static FAIL_SYNC: Cell<bool> = const { Cell::new(false) };
}

pub(in crate::http::token_efficiency) fn before_rename(path: &Path) {
    if let Some(edit) = EDIT.take() {
        edit(path);
    }
}

pub(in crate::http::token_efficiency) fn after_rename(path: &Path) -> io::Result<()> {
    if FAIL_SYNC.replace(false) {
        assert!(
            fs::read_to_string(path)
                .unwrap()
                .contains("MAX_MCP_OUTPUT_TOKENS")
        );
        return Err(io::Error::other("directory sync failed"));
    }
    Ok(())
}

fn apply() -> Value {
    json!({"providers":["claude"],"dry_run":false})
}

fn history(home: &TempDir) -> Value {
    call(home, Status, Value::Null, 200)["providers"][0]["backups"].clone()
}

#[test]
fn post_rename_failure_reverses_current_write_and_discards_its_backup() {
    for home in [fixture(), TempDir::new("efficiency-missing")] {
        let path = home.path().join(".claude/settings.json");
        let before = fs::read(&path).ok();
        FAIL_SYNC.set(true);
        call(&home, Apply, apply(), 409);
        assert_eq!(fs::read(&path).ok(), before);
        assert_eq!(history(&home), json!([]));
    }
}

#[test]
fn concurrent_edit_after_staging_wins_and_unused_backup_is_removed() {
    for home in [fixture(), TempDir::new("efficiency-race")] {
        EDIT.set(Some(|path| fs::write(path, "{}").unwrap()));
        call(&home, Apply, apply(), 409);
        assert_eq!(
            fs::read(home.path().join(".claude/settings.json")).unwrap(),
            b"{}"
        );
        assert_eq!(history(&home), json!([]));
    }
}

fn edit_second(_: &Path) {
    EDIT.set(Some(|path| fs::write(path, "# new edit").unwrap()));
}

#[test]
fn unwind_discards_both_new_backups_and_preserves_default_rollback() {
    let home = fixture();
    let path = home.path().join(".claude/settings.json");
    let before = fs::read(&path).unwrap();
    call(&home, Apply, apply(), 200);
    let backups = history(&home);
    fs::remove_file(&path).unwrap();
    EDIT.set(Some(edit_second));
    call(
        &home,
        Apply,
        json!({"providers":["claude","codex"],"dry_run":false}),
        409,
    );
    assert!(!path.exists());
    assert_eq!(history(&home), backups);
    assert_eq!(
        call(&home, Status, Value::Null, 200)["providers"][1]["backups"],
        json!([])
    );
    call(&home, Rollback, json!({"provider":"claude"}), 200);
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn failed_undo_retains_only_the_backup_needed_for_recovery() {
    let home = fixture();
    EDIT.set(Some(|_| {
        EDIT.set(Some(|path| {
            fs::write(path, "# changed").unwrap();
            fs::write(
                path.parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .join(".claude/settings.json"),
                "{}",
            )
            .unwrap();
        }))
    }));
    let err = call(
        &home,
        Apply,
        json!({"providers":["claude","codex"],"dry_run":false}),
        500,
    );
    assert!(err.to_string().contains("partial_apply_check_backups"));
    assert_eq!(history(&home).as_array().unwrap().len(), 1);
    assert_eq!(
        call(&home, Status, Value::Null, 200)["providers"][1]["backups"],
        json!([])
    );
    assert_eq!(
        fs::read(home.path().join(".claude/settings.json")).unwrap(),
        b"{}"
    );
}

#[test]
fn rollback_saves_post_apply_edits_byte_for_byte() {
    let home = fixture();
    let path = home.path().join(".claude/settings.json");
    let before = fs::read(&path).unwrap();
    call(&home, Apply, apply(), 200);
    let edited = b"{ \"extra\": \"PRIVATE\" }\r\n";
    fs::write(&path, edited).unwrap();
    let restored = call(&home, Rollback, json!({"provider":"claude"}), 200);
    assert_eq!(fs::read(&path).unwrap(), before);
    let id = &restored["pre_rollback_backup_id"];
    assert_eq!(&history(&home)[0], id);
    call(
        &home,
        Rollback,
        json!({"provider":"claude","backup_id":id}),
        200,
    );
    assert_eq!(fs::read(path).unwrap(), edited);
}

#[test]
fn file_lock_excludes_a_second_daemon() {
    let home = fixture();
    let _lock = storage::lock_provider_files(home.path()).unwrap();
    call(&home, Apply, apply(), 409);
    call(&home, Rollback, json!({"provider":"claude"}), 409);
    assert_eq!(history(&home), json!([]));
}

#[test]
fn retention_preserves_twenty_newest_backups() {
    let home = fixture();
    let mut ids = vec![];
    for n in 0..22 {
        let mut req = apply();
        req["claude"] = json!({"max_mcp_output_tokens":11000+n});
        let report = call(&home, Apply, req, 200);
        ids.insert(0, report["changes"][0]["backup_id"].clone());
    }
    assert_eq!(history(&home), json!(ids[..20]));
}
