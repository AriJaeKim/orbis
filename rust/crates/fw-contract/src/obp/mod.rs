//! OBP/1 binary frame codec. Each call handles one independent frame.
//! Transport, negotiation, replay policy and connection state live outside this module.
mod dict;
mod frame;
mod scalar_tick;

pub use dict::{OBP_DICT_V1, OBP_DICT_V1_SHA256};
pub use frame::*;
pub use scalar_tick::{ScalarTick, decode_delta, encode_delta};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObpError {
    CompressionForbiddenForSensitiveDomain,
    InvalidHeader,
    InvalidLength,
    InvalidVarint,
    InvalidHello,
    InvalidTick,
    FrameTooLarge,
    DictionaryMismatch,
    InvalidDeflate,
}

#[cfg(test)]
mod tests;
