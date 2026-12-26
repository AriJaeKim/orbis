//! Bounded provider transport shared by chat and local server probes.
#![forbid(unsafe_code)]
use std::time::Duration;
/// Hard upper bound on any HTTP response body read from a provider (2 MiB).
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Hard upper bound on HTTP response header block bytes (32 KiB).
pub const MAX_RESPONSE_HEADER_BYTES: usize = 32 * 1024;
/// Hard upper bound on HTTP response header count.
pub const MAX_RESPONSE_HEADERS: usize = 128;
/// Hard upper bound on combined message content bytes in one request (1 MiB).
pub const MAX_REQUEST_MESSAGES_BYTES: usize = 1024 * 1024;
/// Maximum JSON nesting depth for provider responses.
pub(crate) const MAX_RESPONSE_JSON_DEPTH: usize = 64;

/// Default TCP connect timeout for [`transport::LoopbackHttpTransport`].
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Default TCP write timeout for [`transport::LoopbackHttpTransport`].
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Default TCP read timeout (and total response read deadline) for [`transport::LoopbackHttpTransport`].
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(60);
/// Default absolute end-to-end deadline the native harness passes to every
/// [`transport::ChatTransport`] call (the sum of the default connect, write, and read phase budgets).
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(
    DEFAULT_CONNECT_TIMEOUT.as_secs()
        + DEFAULT_WRITE_TIMEOUT.as_secs()
        + DEFAULT_READ_TIMEOUT.as_secs(),
);
pub(crate) mod endpoint;
pub(crate) mod error;
pub(crate) mod http_wire;
pub(crate) mod secrets;
pub(crate) mod transport;
