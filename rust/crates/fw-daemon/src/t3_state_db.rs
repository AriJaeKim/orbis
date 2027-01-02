//! The one open of T3's state database, `statev2.sqlite`. T3 owns it; Orbis only reads.
use crate::storage::{regular_exists_no_follow, verify_parent_no_reparse};
use rusqlite::{Connection, OpenFlags};
use std::path::Path;

/// SQLite ignores `NOFOLLOW` on Windows, so first refuse a redirected parent,
/// database or sidecar.
pub(crate) fn open_state_db(db: &Path) -> rusqlite::Result<Connection> {
    let refused = |_| rusqlite::Error::InvalidPath(db.to_path_buf());
    verify_parent_no_reparse(db).map_err(refused)?;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut file = db.as_os_str().to_owned();
        file.push(suffix);
        regular_exists_no_follow(Path::new(&file)).map_err(refused)?;
    }
    let conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(crate::sqlite_pool::MIN_BUSY_TIMEOUT)?;
    conn.pragma_update(None, "trusted_schema", false)?;
    Ok(conn)
}
