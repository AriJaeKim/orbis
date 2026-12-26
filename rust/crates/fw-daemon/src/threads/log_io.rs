#![forbid(unsafe_code)]

use super::{
    model::{
        MAX_MESSAGE_CONTENT_BYTES, MAX_THREAD_FILE_BYTES, NewMessage, NewThread,
        STORE_SCHEMA_VERSION, StoreError, StoredPermissionCeiling, StoredThread, StoredThreadBody,
        ThreadCeiling, ThreadMessage, ThreadRecord,
    },
    store::ThreadStore,
    validation::{
        generate_id, parse_strict_record, validate_finish_reason, validate_id,
        validate_message_metadata, validate_output_kind, validate_project_id, validate_role,
        validate_thread_role, validate_timestamp,
    },
    verified_log::Prefix,
};
use crate::runner::PermissionModeExt;
use crate::storage::{atomic, read};
use chrono::{DateTime, Utc};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

include!("log_io/persistence.rs");

include!("log_io/appends.rs");
