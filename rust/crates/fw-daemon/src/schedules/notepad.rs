//! Per-schedule durable key/value notepad.
//!
//! Limits and semantics adapted from NousResearch/hermes-agent
//! (cron/notepad.py), MIT. See NOTICE.
use super::state_db::{Access, sql};
use super::*;

/// Largest value, in UTF-8 bytes.
pub const MAX_NOTEPAD_VALUE_BYTES: usize = 16 * 1024;
/// Largest key, in characters.
pub const MAX_NOTEPAD_KEY_CHARS: usize = 128;
/// Largest notepad of one schedule: the UTF-8 bytes of every key and value.
pub const MAX_NOTEPAD_TOTAL_BYTES: usize = 64 * 1024;

pub use fw_contract::schedule_state::{NotepadEntry, ScheduleNotepad};

fn validate_key(raw: &str) -> Result<&str, ScheduleError> {
    let key = raw.trim();
    if key.is_empty()
        || key.chars().count() > MAX_NOTEPAD_KEY_CHARS
        || key.chars().any(char::is_control)
    {
        return Err(ScheduleError::invalid_input(format!(
            "notepad key must be 1..={MAX_NOTEPAD_KEY_CHARS} characters without control characters"
        )));
    }
    Ok(key)
}

fn validate_value(value: &str) -> Result<(), ScheduleError> {
    if value.len() > MAX_NOTEPAD_VALUE_BYTES {
        return Err(ScheduleError::NotepadValueTooLarge(value.len()));
    }
    if value.contains('\0') {
        return Err(ScheduleError::InvalidInput(
            "notepad value must not contain NUL".into(),
        ));
    }
    Ok(())
}

fn read_entries(conn: &rusqlite::Connection, id: &str) -> Result<Vec<NotepadEntry>, ScheduleError> {
    let mut statement = sql(conn.prepare(
        "SELECT key, value, updated_at_ms FROM schedule_notepad WHERE job_id = ?1 ORDER BY key",
    ))?;
    let rows = sql(statement.query_map([id], |row| {
        Ok(NotepadEntry {
            key: row.get(0)?,
            value: row.get(1)?,
            updated_at_ms: row.get(2)?,
        })
    }))?;
    sql(rows.collect())
}

fn view(id: &str, entries: Vec<NotepadEntry>) -> ScheduleNotepad {
    ScheduleNotepad {
        schedule_id: id.to_owned(),
        total_bytes: entries.iter().map(|e| e.key.len() + e.value.len()).sum(),
        entries,
        max_key_chars: MAX_NOTEPAD_KEY_CHARS,
        max_value_bytes: MAX_NOTEPAD_VALUE_BYTES,
        max_total_bytes: MAX_NOTEPAD_TOTAL_BYTES,
    }
}

impl ScheduleStore {
    /// Entries of `id`, without checking that the schedule exists.
    pub(super) fn notepad_entries(&self, id: &str) -> Result<Vec<NotepadEntry>, ScheduleError> {
        Ok(self
            .with_state_db(Access::Read, |conn| read_entries(conn, id))?
            .unwrap_or_default())
    }

    pub fn notepad(&self, id: &str) -> Result<ScheduleNotepad, ScheduleError> {
        self.get(id)?
            .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?;
        Ok(view(id, self.notepad_entries(id)?))
    }

    /// Write under the schedule writer lock, so the row cannot outlive a
    /// concurrent delete of its schedule.
    fn edit_notepad(
        &self,
        id: &str,
        access: Access,
        edit: impl FnOnce(&rusqlite::Connection) -> Result<(), ScheduleError>,
    ) -> Result<ScheduleNotepad, ScheduleError> {
        self.mutate_and_persist(|staged| {
            if !staged.contains_key(id) {
                return Err(ScheduleError::NotFound(id.to_owned()));
            }
            let entries = self
                .with_state_db(access, |conn| {
                    edit(conn)?;
                    read_entries(conn, id)
                })?
                .unwrap_or_default();
            Ok((false, view(id, entries)))
        })
    }

    /// Insert or replace one entry. A write over a limit changes nothing.
    pub fn notepad_set(
        &self,
        id: &str,
        key: &str,
        value: &str,
        now_ms: i64,
    ) -> Result<ScheduleNotepad, ScheduleError> {
        let key = validate_key(key)?;
        validate_value(value)?;
        self.edit_notepad(id, Access::Create, |conn| {
            let others: usize = read_entries(conn, id)?
                .iter()
                .filter(|entry| entry.key != key)
                .map(|entry| entry.key.len() + entry.value.len())
                .sum();
            let total = others + key.len() + value.len();
            if total > MAX_NOTEPAD_TOTAL_BYTES {
                return Err(ScheduleError::NotepadFull(total));
            }
            sql(conn.execute(
                "INSERT INTO schedule_notepad (job_id, key, value, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (job_id, key)
                 DO UPDATE SET value = excluded.value, updated_at_ms = excluded.updated_at_ms",
                rusqlite::params![id, key, value, now_ms],
            ))?;
            Ok(())
        })
    }

    /// Remove one entry, or every entry when `key` is `None`. Removing an
    /// absent key succeeds.
    pub fn notepad_remove(
        &self,
        id: &str,
        key: Option<&str>,
    ) -> Result<ScheduleNotepad, ScheduleError> {
        let key = key.map(validate_key).transpose()?;
        self.edit_notepad(id, Access::Edit, |conn| {
            sql(conn.execute(
                "DELETE FROM schedule_notepad WHERE job_id = ?1 AND (?2 IS NULL OR key = ?2)",
                rusqlite::params![id, key],
            ))?;
            Ok(())
        })
    }
}
