//! Project memory limits shared by the daemon and MCP boundary.
pub const MAX_KEY_BYTES: usize = 128;
pub const MAX_CONTENT_BYTES: usize = 4096;
pub const MAX_EVIDENCE_BYTES: usize = 512;
pub const MAX_QUERY_BYTES: usize = 512;
pub const MAX_ENTRIES: usize = 256;
pub const DEFAULT_TOP_K: usize = 5;
pub const MAX_TOP_K: usize = 32;
pub const SHA1_LENGTH: usize = 40;
pub const SHA256_LENGTH: usize = 64;
pub const CATEGORIES: &[&str] = &[
    "architecture",
    "build",
    "deploy",
    "convention",
    "gotcha",
    "lesson",
];
