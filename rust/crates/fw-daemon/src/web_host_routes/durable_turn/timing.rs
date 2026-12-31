//! Turn timing columns: `accepted_at`, `rag_ms`, `spawned_at`, `first_event_at`
//! and `first_token_at`. All are nullable, and null means not measured.
use super::*;

/// Added by name like `tool_calls`, so older peers neither read nor write them.
const COLUMNS: [(&str, &str); 5] = [
    ("accepted_at", "TEXT"),
    ("rag_ms", "INTEGER"),
    ("spawned_at", "TEXT"),
    ("first_event_at", "TEXT"),
    ("first_token_at", "TEXT"),
];

pub(super) fn add_columns(db: &Connection) -> rusqlite::Result<()> {
    for (column, kind) in COLUMNS {
        let present = db
            .prepare("SELECT 1 FROM pragma_table_info('turns') WHERE name=?")?
            .exists([column])?;
        if !present {
            db.execute_batch(&format!("ALTER TABLE turns ADD COLUMN {column} {kind}"))?;
        }
    }
    Ok(())
}

/// Copy the timing columns of `row` into the turn's API value.
pub(super) fn read(row: &rusqlite::Row<'_>, turn: &mut Value) -> rusqlite::Result<()> {
    for (column, kind) in COLUMNS {
        turn[column] = if kind == "INTEGER" {
            json!(row.get::<_, Option<i64>>(column)?)
        } else {
            json!(row.get::<_, Option<String>>(column)?)
        };
    }
    Ok(())
}

pub(super) fn save_marks(db: &Connection, id: &str, marks: &TurnMarks) -> rusqlite::Result<()> {
    let [(_, spawned), (_, event), (_, token)] = marks.fields();
    db.execute(
        "UPDATE turns SET spawned_at=?, first_event_at=?, first_token_at=? WHERE prompt_id=?",
        params![spawned, event, token, id],
    )?;
    Ok(())
}
