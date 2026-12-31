use super::{MAX_OBP_FRAME_BYTES, ObpError};
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

// Repeat this ASCII field vocabulary from byte zero, truncating the final copy.
// Never derive a dictionary from live traffic or carry history between frames.
const SEED: &[u8] = concat!(
    r#"{"epoch":,"cursor":,"domain":"","kind":"","entity_id":"","revision":,"#,
    r#""updated_at_ms":,"status":"","provider":"","model":"","#,
    r#""thread_id":"","tokens":,"quota_remaining":,"reset_at":,"#,
    r#""pacing":,"usage_percent":,"active":,"queued":,"delta":{},"removed":[],"entities":[]}"#,
)
.as_bytes();
pub static OBP_DICT_V1: [u8; 16 * 1024] = {
    let mut bytes = [0; 16 * 1024];
    let mut i = 0;
    while i < bytes.len() {
        bytes[i] = SEED[i % SEED.len()];
        i += 1;
    }
    bytes
};

/// SHA-256 of the generated dictionary, prefixed verbatim to each raw DEFLATE stream.
pub const OBP_DICT_V1_SHA256: [u8; 32] = [
    0x63, 0x67, 0x48, 0xb0, 0x47, 0xc2, 0xd6, 0x33, 0x88, 0xce, 0x2a, 0x59, 0x76, 0xcd, 0x78, 0x62,
    0x64, 0xa6, 0xf7, 0x07, 0x59, 0xf4, 0x7a, 0xab, 0x9a, 0xf1, 0x04, 0xdd, 0x33, 0x35, 0xf1, 0x96,
];

pub(super) fn deflate(input: &[u8]) -> Result<Vec<u8>, ObpError> {
    let mut stream = Compress::new(Compression::new(6), false);
    stream
        .set_dictionary(&OBP_DICT_V1)
        .map_err(|_| ObpError::InvalidDeflate)?;
    let mut out = Vec::with_capacity(MAX_OBP_FRAME_BYTES + 1);
    out.extend_from_slice(&OBP_DICT_V1_SHA256);
    let status = stream
        .compress_vec(input, &mut out, FlushCompress::Finish)
        .map_err(|_| ObpError::InvalidDeflate)?;
    if status != Status::StreamEnd {
        return Err(ObpError::FrameTooLarge);
    }
    Ok(out)
}

pub(super) fn inflate(payload: &[u8]) -> Result<Vec<u8>, ObpError> {
    let input = payload
        .strip_prefix(&OBP_DICT_V1_SHA256)
        .ok_or(ObpError::DictionaryMismatch)?;
    let mut stream = Decompress::new(false);
    stream
        .set_dictionary(&OBP_DICT_V1)
        .map_err(|_| ObpError::InvalidDeflate)?;
    // One sentinel byte distinguishes exact-cap output from expansion past the cap.
    let mut out = Vec::with_capacity(MAX_OBP_FRAME_BYTES + 1);
    let status = stream
        .decompress_vec(input, &mut out, FlushDecompress::Finish)
        .map_err(|_| ObpError::InvalidDeflate)?;
    if out.len() > MAX_OBP_FRAME_BYTES {
        return Err(ObpError::FrameTooLarge);
    }
    if status != Status::StreamEnd || stream.total_in() != input.len() as u64 {
        return Err(ObpError::InvalidDeflate);
    }
    // A small decoded delta must not retain the entire scratch buffer.
    out.shrink_to_fit();
    Ok(out)
}
