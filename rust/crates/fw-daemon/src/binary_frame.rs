//! Shared build identity. Keep a single embedded frame per executable.
use serde::{Deserialize, Serialize};

const FRAME_BYTES: usize = env!("ORBIS_GOLDEN_FRAME").len();
#[used]
pub(crate) static FRAME: [u8; FRAME_BYTES] =
    *env!("ORBIS_GOLDEN_FRAME").as_bytes().first_chunk().unwrap();

// Derive both markers at runtime. Extra marker literals in the executable
// would invalidate the release verifier's uniqueness check.
pub(crate) fn frame_markers() -> (&'static [u8], &'static [u8]) {
    let frame = std::hint::black_box(&FRAME[..]);
    let start = frame.iter().position(|&b| b == b'{').expect("build frame");
    let end = frame.iter().rposition(|&b| b == b'}').expect("build frame");
    (&frame[..start], &frame[end + 1..])
}

pub(crate) const MAX_BINARY_BYTES: usize = 512 << 20;
pub(crate) const MAX_PAYLOAD: usize = 1024;

#[derive(Deserialize, Serialize, PartialEq)]
pub(crate) struct Stamp {
    pub(crate) clean: bool,
    pub(crate) commit_sha: Option<String>,
    pub(crate) protocol: u32,
    pub(crate) target: String,
}

pub(crate) fn parse(payload: &[u8]) -> Option<Stamp> {
    let stamp: Stamp = serde_json::from_slice(payload).ok()?;
    let valid_commit = match &stamp.commit_sha {
        Some(sha) => {
            stamp.clean
                && sha.len() == 40
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }
        None => !stamp.clean,
    };
    (valid_commit
        && stamp.protocol == 1
        && !stamp.target.is_empty()
        && stamp
            .target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && serde_json::to_vec(&stamp).ok()? == payload)
        .then_some(stamp)
}

pub(crate) fn running_stamp() -> Option<Stamp> {
    let (start, end) = frame_markers();
    let frame = std::hint::black_box(&FRAME[..]);
    parse(&frame[start.len()..frame.len() - end.len()])
}
