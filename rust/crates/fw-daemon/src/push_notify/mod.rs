//! Opaque outbound alerts. Integration owns device authorization and event selection.
//! Open one sender per daemon directory. Generate once per event and clone for fan-out.
#![forbid(unsafe_code)]

mod payload;
mod registry;
mod relay;
mod sender;
#[cfg(test)]
mod tests;

pub use payload::{Payload, Severity, validate_payload};
pub use registry::Registry;
pub use relay::RelayAllowlist;
pub use sender::{Delivery, PushSender};

/// Deliberately carries no URL, device identifier, token or transport details.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum PushError {
    InvalidPayload,
    InvalidRegistration,
    Storage,
    Unavailable,
    Busy,
    Duplicate,
    Inactive,
    Cancelled,
    Rejected(u16),
    Transport,
    InvalidResponse,
}
