// Compile the same private guard as fw-meters/benches/transcript_tail.rs.
// This avoids a public benchmark API and a cross-crate dev dependency.
#[path = "../../../fw-meters/src/transcript_reader/guards.rs"]
mod guards;
use guards::{GuardWindows, TAIL_BUFFER_MAX_BYTES};

pub const TRANSCRIPT_COMPACTION_CHUNK_BYTES: usize = TAIL_BUFFER_MAX_BYTES;

pub fn scalar_lines(text: &str) -> impl Iterator<Item = &[u8]> {
    text.as_bytes().split_inclusive(|&byte| byte == b'\n')
}

pub fn fast_lines(text: &str) -> impl Iterator<Item = &[u8]> {
    // The standard library can specialize a single ASCII delimiter search.
    text.split_inclusive('\n').map(str::as_bytes)
}

pub fn compact(bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut windows = GuardWindows::default();
    for chunk in bytes.chunks(TRANSCRIPT_COMPACTION_CHUNK_BYTES) {
        // Hash windows consume raw bytes. Neither a split record nor a split
        // UTF-8 code point needs to be decoded or reassembled here.
        for fragment in chunk.split_inclusive(|&byte| byte == b'\n') {
            windows.push(fragment);
        }
    }
    (windows.prefix, windows.tail)
}

pub fn check_parity(text: &str) {
    assert!(scalar_lines(text).eq(fast_lines(text)));
    let bytes = text.as_bytes();
    let (prefix, tail) = compact(bytes);
    let windows = GuardWindows { prefix, tail };
    let width = bytes.len().min(guards::TAIL_HASH_WINDOW_BYTES);
    assert_eq!(windows.prefix, bytes[..width]);
    assert_eq!(windows.tail_window(), &bytes[bytes.len() - width..]);
    assert!(windows.tail.len() <= TAIL_BUFFER_MAX_BYTES);
}
