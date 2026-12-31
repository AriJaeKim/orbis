//! Read the version before changing journal mode or running any schema DDL.
//! Recheck inside transactions on connections kept across calls.
use rusqlite::{Connection, Error};
use std::{fmt, io};

#[derive(Debug)]
pub enum MigrationError {
    SchemaVersionTooNew { found: i64, supported: i64 },
    InvalidVersion(i64),
    VerificationFailed(&'static str),
    Sqlite(Error),
    Io(io::Error),
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SchemaVersionTooNew { found, supported } => {
                write!(
                    f,
                    "database schema {found} exceeds supported version {supported}"
                )
            }
            Self::InvalidVersion(v) => write!(f, "invalid schema version {v}"),
            Self::VerificationFailed(reason) => f.write_str(reason),
            Self::Sqlite(e) => e.fmt(f),
            Self::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for MigrationError {}

impl From<Error> for MigrationError {
    fn from(e: Error) -> Self {
        Self::Sqlite(e)
    }
}

impl From<io::Error> for MigrationError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Keep the typed version error as the source for existing rusqlite callers.
impl From<MigrationError> for Error {
    fn from(e: MigrationError) -> Self {
        match e {
            MigrationError::Sqlite(error) => error,
            _ => Error::FromSqlConversionFailure(0, rusqlite::types::Type::Integer, Box::new(e)),
        }
    }
}

/// Accept older schemas for the owner's upgrade path. Never stamp a version here.
pub fn verify_schema_version(conn: &Connection, supported: i64) -> Result<i64, MigrationError> {
    let found: i64 = conn.pragma_query_value(Some("main"), "user_version", |r| r.get(0))?;
    if found < 0 {
        return Err(MigrationError::InvalidVersion(found));
    }
    if found > supported {
        return Err(MigrationError::SchemaVersionTooNew { found, supported });
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_version_fence_never_stamps_or_downgrades() {
        let conn = Connection::open_in_memory().unwrap();
        assert_eq!(verify_schema_version(&conn, 2).unwrap(), 0);
        conn.pragma_update(None, "user_version", 3).unwrap();
        assert!(matches!(
            verify_schema_version(&conn, 2),
            Err(MigrationError::SchemaVersionTooNew {
                found: 3,
                supported: 2
            })
        ));
        assert_eq!(verify_schema_version(&conn, 3).unwrap(), 3);
        conn.pragma_update(None, "user_version", -1).unwrap();
        assert!(matches!(
            verify_schema_version(&conn, 2),
            Err(MigrationError::InvalidVersion(-1))
        ));
    }
}
