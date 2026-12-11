// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! Recovery hints suitable for display without exposing queries, arguments or provider output.
#![forbid(unsafe_code)]

use rusqlite::{Error, ErrorCode};

/// rusqlite decodes the primary code from an extended SQLite result code.
pub fn database_error(error: &Error) -> &'static str {
    match error.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy) => {
            "Database busy (SQLITE_BUSY). Wait briefly and retry. Check for another daemon using this data directory."
        }
        Some(ErrorCode::DatabaseLocked) => {
            "Database locked (SQLITE_LOCKED). Retry after the other operation finishes."
        }
        Some(ErrorCode::ReadOnly) => {
            "Database is read-only (SQLITE_READONLY). Check directory permissions and whether the disk is writable."
        }
        Some(ErrorCode::SystemIoFailure) => {
            "Database I/O failed (SQLITE_IOERR). Check disk health and free space before retrying."
        }
        Some(ErrorCode::DatabaseCorrupt) => {
            "Database appears damaged (SQLITE_CORRUPT). Preserve the data directory and check daemon logs before restoring a backup."
        }
        Some(ErrorCode::DiskFull) => {
            "Database or disk is full (SQLITE_FULL). Free disk space or check the database size limit, then retry."
        }
        Some(ErrorCode::CannotOpen) => {
            "Cannot open database (SQLITE_CANTOPEN). Check the database path, temporary directory and write permissions."
        }
        Some(ErrorCode::NotADatabase) => {
            "Invalid database file (SQLITE_NOTADB). Preserve the file and verify the configured path before restoring a backup."
        }
        _ => {
            "The daemon could not complete this database request. Retry once, then check the daemon logs."
        }
    }
}

/// Map an unsupported provider capability from a dispatch rejection.
pub fn unsupported_capability(capability: &str) -> Option<&'static str> {
    Some(match capability {
        "queued_messages" => {
            "This provider cannot queue messages. Wait for the active run to finish."
        }
        "active_steering" | "interrupt_restart_steering" => {
            "This provider cannot redirect an active run. Stop it before sending another message."
        }
        "interrupt" => "This provider cannot stop an active run. Wait for it to finish.",
        "native_fork" => "This provider cannot fork a thread. Start a new thread.",
        "fork_from_turn" => "This provider cannot fork from an earlier turn. Start a new thread.",
        "rollback" => "This provider cannot rewind the conversation to this checkpoint.",
        "rollback_snapshot" => {
            "The provider did not confirm its rewound state. Check the conversation before continuing."
        }
        "context_handoff" => {
            "This provider cannot receive the context handoff. Start a new thread with the context you need."
        }
        "strong_terminal_status" => {
            "This provider cannot confirm when its run finishes. Check the run status directly."
        }
        _ => return None,
    })
}

/// Translate common provider failure text without returning the raw diagnostic.
pub fn provider_error(detail: &str) -> &'static str {
    let text = detail.to_ascii_lowercase();
    if text.contains("rate limit")
        || text.contains("rate_limit")
        || text.contains("too many requests")
    {
        "Provider rate limit reached. Wait for the limit to reset, then retry."
    } else if text.contains("unauthorized")
        || text.contains("authentication failed")
        || text.contains("invalid api key")
    {
        "Provider authentication failed. Check the provider credentials, then retry."
    } else if text.contains("context_length_exceeded")
        || text.contains("context window")
        || text.contains("maximum context length")
    {
        "Provider context limit reached. Shorten the request or start a new thread."
    } else if text.contains("timed out") || text.contains("timeout") {
        "Provider request timed out. Check connectivity and retry."
    } else {
        "Provider request failed. Check the daemon logs for details."
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{Connection, ffi};

    #[test]
    fn extended_codes_use_primary_recovery_hint() {
        for (code, label) in [
            (ffi::SQLITE_BUSY_SNAPSHOT, "SQLITE_BUSY"),
            (ffi::SQLITE_LOCKED_SHAREDCACHE, "SQLITE_LOCKED"),
            (ffi::SQLITE_READONLY_DBMOVED, "SQLITE_READONLY"),
            (ffi::SQLITE_IOERR_WRITE, "SQLITE_IOERR"),
            (ffi::SQLITE_CORRUPT_INDEX, "SQLITE_CORRUPT"),
            (ffi::SQLITE_FULL, "SQLITE_FULL"),
            (ffi::SQLITE_CANTOPEN_ISDIR, "SQLITE_CANTOPEN"),
            (ffi::SQLITE_NOTADB, "SQLITE_NOTADB"),
        ] {
            let error =
                Error::SqliteFailure(ffi::Error::new(code), Some("private diagnostic".into()));
            let hint = database_error(&error);
            assert!(hint.contains(label));
            assert!(!hint.contains("private"));
        }
    }

    #[test]
    fn unknown_sql_failure_hides_query_and_driver_details() {
        let db = Connection::open_in_memory().unwrap();
        let error = db.execute("SELECT * FROM private_table", []).unwrap_err();
        let hint = database_error(&error);
        assert!(hint.contains("database request"));
        assert!(hint.contains("daemon logs"));
        assert!(!hint.contains("private_table"));
    }

    #[test]
    fn provider_failures_are_actionable_and_redacted() {
        for (detail, action) in [
            ("RATE_LIMIT", "reset"),
            ("Too Many Requests", "reset"),
            ("Invalid API Key", "credentials"),
            ("authentication failed", "credentials"),
            ("context_length_exceeded", "Shorten"),
            ("maximum context length", "Shorten"),
            ("operation TIMED OUT", "connectivity"),
            ("unexpected response", "daemon logs"),
        ] {
            let hint = provider_error(&format!("{detail}: private payload"));
            assert!(hint.contains(action));
            assert!(!hint.contains("private"));
        }
    }

    #[test]
    fn all_known_policy_rejections_produce_specific_hints() {
        for (capability, hint) in [
            ("queued_messages", "queue"),
            ("active_steering", "redirect"),
            ("interrupt_restart_steering", "redirect"),
            ("interrupt", "stop"),
            ("native_fork", "fork a thread"),
            ("fork_from_turn", "earlier turn"),
            ("rollback", "rewind"),
            ("rollback_snapshot", "confirm its rewound state"),
            ("context_handoff", "handoff"),
            ("strong_terminal_status", "run finishes"),
        ] {
            assert!(unsupported_capability(capability).unwrap().contains(hint));
        }
        assert_eq!(unsupported_capability("unknown"), None);
    }
}
