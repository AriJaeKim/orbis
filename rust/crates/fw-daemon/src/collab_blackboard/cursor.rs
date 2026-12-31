//! The existing AUTOINCREMENT id is the sequence. Clamp delivery time to the
//! previous high water mark even after retention has evicted the last entry.
//! The caller's actual created_ms still controls TTL and newest-first queries.
use super::*;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BlackboardCursor {
    pub updated_ms: i64,
    pub seq: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PositionedEntry {
    pub cursor: BlackboardCursor,
    pub entry: BlackboardEntry,
}

// Keep only position metadata for the last full board of evictions. This
// proves topic membership after deletion without keeping post bodies alive.
const MAX_EVICTED_POSITIONS: usize = DEFAULT_MAX_ENTRIES;
pub(super) const MAX_READER_ACKS: usize = DEFAULT_MAX_ENTRIES;

fn initialized(conn: &Connection) -> rusqlite::Result<bool> {
    conn.prepare_cached(
        "SELECT 1 FROM sqlite_schema WHERE name='blackboard_clock' AND type='table'",
    )?
    .exists([])
}

/// Run under DbPool's immediate writer lock. Older rows keep position (0, id)
/// both before and after upgrade. The trigger also sequences older writers.
pub(super) fn initialize(conn: &Connection) -> rusqlite::Result<()> {
    // The shared pool allows a rollback journal fallback. This store requires WAL.
    let mode: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
    if mode != "wal" {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if !initialized(conn)? {
        initialize_clock(conn)?;
    }
    if conn.prepare_cached(
        "SELECT 1 FROM sqlite_schema WHERE name='blackboard_evicted' AND type='table'",
    )?.exists([])? {
        return Ok(());
    }
    // A separate advance order keeps a slow but active reader ahead of
    // abandoned readers, independent of message timestamps and clock skew.
    conn.execute_batch(&format!(
        "CREATE TABLE blackboard_evicted (
            eviction INTEGER PRIMARY KEY, topic TEXT NOT NULL,
            updated_ms INTEGER NOT NULL, seq INTEGER NOT NULL UNIQUE
         ) STRICT;
         CREATE TRIGGER blackboard_eviction AFTER DELETE ON blackboard_entries BEGIN
            INSERT INTO blackboard_evicted(topic,updated_ms,seq)
                VALUES(OLD.topic,OLD.updated_ms,OLD.id);
            DELETE FROM blackboard_evicted WHERE eviction <= last_insert_rowid()-{MAX_EVICTED_POSITIONS};
         END;
         ALTER TABLE blackboard_ack ADD COLUMN advanced INTEGER NOT NULL DEFAULT 0;
         CREATE INDEX blackboard_ack_age ON blackboard_ack(advanced);"
    ))?;
    trim_acks(conn)
}

fn trim_acks(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM blackboard_ack WHERE (topic,reader) IN (
             SELECT topic,reader FROM blackboard_ack ORDER BY advanced,topic,reader
             LIMIT (SELECT max(0,count(*)-?1) FROM blackboard_ack)
         )",
        [MAX_READER_ACKS as i64],
    )?;
    Ok(())
}

fn initialize_clock(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "ALTER TABLE blackboard_entries ADD COLUMN idempotency_key BLOB;
         ALTER TABLE blackboard_entries ADD COLUMN updated_ms INTEGER NOT NULL DEFAULT 0;
         CREATE UNIQUE INDEX blackboard_retry ON blackboard_entries(idempotency_key)
             WHERE idempotency_key IS NOT NULL;
         CREATE INDEX blackboard_page ON blackboard_entries(topic,updated_ms,id);
         CREATE TABLE blackboard_clock (
             singleton INTEGER PRIMARY KEY CHECK(singleton=1), updated_ms INTEGER NOT NULL
         ) STRICT;
         INSERT INTO blackboard_clock VALUES(1,0);
         CREATE TRIGGER blackboard_sequence AFTER INSERT ON blackboard_entries BEGIN
             UPDATE blackboard_clock SET updated_ms=max(updated_ms,NEW.created_ms);
             UPDATE blackboard_entries SET updated_ms=(SELECT updated_ms FROM blackboard_clock)
                 WHERE id=NEW.id;
         END;
         CREATE TABLE blackboard_ack (
             topic TEXT NOT NULL, reader BLOB NOT NULL, updated_ms INTEGER NOT NULL,
             seq INTEGER NOT NULL, PRIMARY KEY(topic,reader)
         ) STRICT, WITHOUT ROWID;",
    )
}

fn position(row: &rusqlite::Row<'_>) -> rusqlite::Result<BlackboardCursor> {
    Ok(BlackboardCursor {
        updated_ms: row.get(0)?,
        seq: row.get(1)?,
    })
}

fn reader_key(reader: &str) -> Result<[u8; 32], BlackboardError> {
    let reader = BlackboardStore::validate_reader(reader)?;
    Ok(Sha256::digest(reader).into())
}

impl BlackboardStore {
    pub(crate) fn validate_reader(reader: &str) -> Result<&str, BlackboardError> {
        validate_label(reader, MAX_AUTHOR_BYTES, BlackboardError::InvalidReader)
    }

    /// Deliver retained, live rows in insertion order. Start at Default::default()
    /// and resume strictly after the last processed cursor, even if its row is gone.
    pub fn query_topic_after(
        &self,
        topic: &str,
        after: BlackboardCursor,
        limit: usize,
        now_ms: i64,
    ) -> Result<Vec<PositionedEntry>, BlackboardError> {
        let topic = validate_label(topic, MAX_TOPIC_BYTES, BlackboardError::InvalidTopic)?;
        let topic = fw_core::redact::scrub_for_export_cow(topic, None);
        validate_timestamp(now_ms)?;
        if after.updated_ms < 0 || after.seq < 0 {
            return Err(BlackboardError::InvalidCursor);
        }
        let cap = limit.min(MAX_QUERY_LIMIT) as i64;
        let rows = self.pool.read(|conn| {
            let time = if initialized(conn)? {
                "updated_ms"
            } else {
                "0"
            };
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT id,topic,author,kind,body,simhash64,created_ms,ttl_ms,{time} AS delivery_ms
                 FROM blackboard_entries
                 WHERE topic=?1 AND ({time},id)>(?2,?3) AND created_ms+ttl_ms>?4
                 ORDER BY delivery_ms,id LIMIT ?5"
            ))?;
            stmt.query_map(
                params![topic.as_ref(), after.updated_ms, after.seq, now_ms, cap],
                |row| {
                    let entry = read_entry(row)?;
                    let cursor = BlackboardCursor {
                        updated_ms: row.get(8)?,
                        seq: entry.id,
                    };
                    Ok(PositionedEntry { entry, cursor })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()
        })?;
        Ok(rows.unwrap_or_default())
    }

    /// Last acknowledged position for an independent topic subscriber.
    pub fn read_cursor(
        &self,
        topic: &str,
        reader: &str,
    ) -> Result<BlackboardCursor, BlackboardError> {
        let topic = validate_label(topic, MAX_TOPIC_BYTES, BlackboardError::InvalidTopic)?;
        let topic = fw_core::redact::scrub_for_export_cow(topic, None);
        let reader = reader_key(reader)?;
        let cursor = self.pool.read(|conn| {
            if !initialized(conn)? {
                return Ok(None);
            }
            conn.query_row(
                "SELECT updated_ms,seq FROM blackboard_ack WHERE topic=? AND reader=?",
                params![topic.as_ref(), reader],
                position,
            )
            .optional()
        })?;
        Ok(cursor.flatten().unwrap_or_default())
    }

    /// Only a retained or recently evicted position from this topic can
    /// advance the watermark. An exact retry is idempotent. Readers evicted
    /// by the global cap resume from the oldest retained post.
    pub fn ack(
        &self,
        topic: &str,
        reader: &str,
        cursor: BlackboardCursor,
    ) -> Result<BlackboardCursor, BlackboardError> {
        let topic = validate_label(topic, MAX_TOPIC_BYTES, BlackboardError::InvalidTopic)?;
        let topic = fw_core::redact::scrub_for_export_cow(topic, None);
        let reader = reader_key(reader)?;
        if cursor.updated_ms < 0 || cursor.seq <= 0 {
            return Err(BlackboardError::InvalidCursor);
        }
        self.pool.write(|conn| {
            initialize(conn)?;
            let current = conn.query_row(
                "SELECT updated_ms,seq FROM blackboard_ack WHERE topic=? AND reader=?",
                params![topic.as_ref(),reader], position,
            ).optional()?.unwrap_or_default();
            if cursor == current {
                return Ok(Ok(current));
            }
            if cursor < current || !conn.prepare_cached(
                "SELECT 1 FROM blackboard_entries WHERE topic=?1 AND updated_ms=?2 AND id=?3
                 UNION ALL
                 SELECT 1 FROM blackboard_evicted WHERE topic=?1 AND updated_ms=?2 AND seq=?3"
            )?.exists(params![topic.as_ref(), cursor.updated_ms, cursor.seq])? {
                return Ok(Err(BlackboardError::InvalidCursor));
            }
            conn.execute(
                "INSERT OR REPLACE INTO blackboard_ack(topic,reader,updated_ms,seq,advanced)
                 VALUES(?1,?2,?3,?4,(SELECT coalesce(max(advanced),0)+1 FROM blackboard_ack))",
                params![topic.as_ref(),reader,cursor.updated_ms,cursor.seq],
            )?;
            trim_acks(conn)?;
            Ok(Ok(cursor))
        })?
    }
}
