//! Durable `output_schema` state, kept beside a delegate record as `<id>.structured`.
//!
//! The delegate record rejects unknown fields, so older daemons could not read it if the
//! state lived there. They skip this file: folder scans only read `*.json`.
#![forbid(unsafe_code)]

use super::{ThreadStore, model::{DelegateState, StoreError}};
use crate::storage::{atomic, read};
use fw_core::output_schema::{
    MAX_OUTPUT_SCHEMA_BYTES, MAX_STRUCTURED_VALUE_BYTES, OutputSchema, parse_output_schema,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;

const RECORD_VERSION: u32 = 1;
/// The schema and value at their caps, plus room for errors and JSON framing, in bytes.
const MAX_RECORD_BYTES: usize = MAX_OUTPUT_SCHEMA_BYTES + MAX_STRUCTURED_VALUE_BYTES + 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StructuredStatus {
    /// The run has not replied yet.
    Pending,
    /// The one corrective attempt was charged and may be running.
    Correcting,
    Valid,
    Invalid,
    /// The run ended without a reply to check, or stopped before the check finished.
    NotValidated,
    /// The stored state could not be read. Never stored.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StructuredRecord {
    version: u32,
    pub(crate) schema: Value,
    pub(crate) status: StructuredStatus,
    /// Provider runs charged so far, including one that has not started yet.
    pub(crate) attempts: u32,
    #[serde(default)]
    pub(crate) errors: Vec<String>,
    #[serde(default)]
    pub(crate) value: Option<Value>,
}

/// The `structured_output` object of a delegate response.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct StructuredView {
    pub(crate) status: StructuredStatus,
    pub(crate) schema_valid: Option<bool>,
    pub(crate) attempts: Option<u32>,
    pub(crate) errors: Vec<String>,
    pub(crate) value: Option<Value>,
}

impl StructuredRecord {
    pub(crate) fn pending(schema: &OutputSchema) -> Self {
        Self {
            version: RECORD_VERSION,
            schema: schema.source().clone(),
            status: StructuredStatus::Pending,
            attempts: 1,
            errors: Vec::new(),
            value: None,
        }
    }
}

impl StructuredView {
    fn from_record(record: StructuredRecord, state: DelegateState) -> Self {
        let status = match record.status {
            // A restart or a failed run leaves these behind. The run cannot finish them now.
            StructuredStatus::Pending | StructuredStatus::Correcting if state.is_terminal() => {
                StructuredStatus::NotValidated
            }
            status => status,
        };
        Self {
            status,
            schema_valid: match status {
                StructuredStatus::Valid => Some(true),
                StructuredStatus::Invalid => Some(false),
                _ => None,
            },
            attempts: Some(record.attempts),
            errors: record.errors,
            value: record.value,
        }
    }

    fn unknown() -> Self {
        Self {
            status: StructuredStatus::Unknown,
            schema_valid: None,
            attempts: None,
            errors: Vec::new(),
            value: None,
        }
    }
}

impl ThreadStore {
    pub(crate) fn write_structured(
        &self,
        id: &str,
        record: &StructuredRecord,
    ) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec(record).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(StoreError::InvalidInput("structured output state too large".into()));
        }
        Ok(atomic(&self.delegate_structured_path(id)?, &bytes, None)?)
    }

    /// `None` when the delegate was started without `output_schema`.
    pub(crate) fn read_structured(&self, id: &str) -> Result<Option<StructuredRecord>, StoreError> {
        let bytes = match read(&self.delegate_structured_path(id)?, MAX_RECORD_BYTES) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let record: StructuredRecord =
            serde_json::from_slice(&bytes).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        if record.version != RECORD_VERSION {
            return Err(StoreError::Corrupt("structured output version".into()));
        }
        Ok(Some(record))
    }

    /// The schema a relaunched child inherits from the run it continues.
    pub(crate) fn structured_schema(&self, id: &str) -> Result<Option<OutputSchema>, StoreError> {
        self.read_structured(id)?
            .map(|record| {
                parse_output_schema(&record.schema)
                    .map_err(|e| StoreError::Corrupt(format!("{}: {}", e.code, e.path)))
            })
            .transpose()
    }

    pub(crate) fn structured_view(&self, id: &str, state: DelegateState) -> Option<StructuredView> {
        match self.read_structured(id) {
            Ok(record) => record.map(|record| StructuredView::from_record(record, state)),
            Err(_) => Some(StructuredView::unknown()),
        }
    }
}
