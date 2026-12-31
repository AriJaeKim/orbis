//! Thread-output message types and the injectable reader trait.

use super::*;

/// One redacted message entry returned by `GET /api/thread-output`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadOutputMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

/// Error returned by a [`ThreadOutputReader`] implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadOutputError {
    NotFound,
    InvalidInput(String),
    Unavailable(String),
    Internal(String),
}

impl fmt::Display for ThreadOutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("thread not found"),
            Self::InvalidInput(msg) | Self::Unavailable(msg) | Self::Internal(msg) => {
                f.write_str(msg)
            }
        }
    }
}

impl std::error::Error for ThreadOutputError {}

/// Injectable backend that reads bounded redacted messages for `GET /api/thread-output`.
pub trait ThreadOutputReader: Send + Sync {
    fn read_thread_output(
        &self,
        thread_id: &str,
        max_messages: usize,
        max_bytes: usize,
    ) -> Result<Vec<ThreadOutputMessage>, ThreadOutputError>;
}
