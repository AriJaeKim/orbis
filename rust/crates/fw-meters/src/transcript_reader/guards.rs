/// Bytes covered by each guard hash.
pub const GUARD_BYTES: u64 = 4096;

/// Newest consumed bytes hashed into the tail guard.
pub(super) const TAIL_HASH_WINDOW_BYTES: usize = GUARD_BYTES as usize;

/// Logical tail buffer cap. Short records append until the next one would
/// pass this cap, then one compaction keeps the newest hash window. That
/// replaces a window-sized shift per record with one per window of input.
pub(super) const TAIL_BUFFER_MAX_BYTES: usize = 2 * TAIL_HASH_WINDOW_BYTES;

// A record shorter than the window must fit after compaction, below the cap.
const _: () = assert!(TAIL_BUFFER_MAX_BYTES >= 2 * TAIL_HASH_WINDOW_BYTES - 1);

/// The guard windows over the bytes consumed so far: the first and the most
/// recent [`GUARD_BYTES`] bytes. Built only from verified or consumed bytes, so
/// a concurrent rewrite can never pair new guards with stale state.
///
/// `tail` may hold up to [`TAIL_BUFFER_MAX_BYTES`]; only [`Self::tail_window`]
/// is hashed.
#[derive(Default)]
pub(super) struct GuardWindows {
    pub(super) prefix: Vec<u8>,
    pub(super) tail: Vec<u8>,
}

impl GuardWindows {
    pub(super) fn push(&mut self, bytes: &[u8]) {
        let room = TAIL_HASH_WINDOW_BYTES.saturating_sub(self.prefix.len());
        self.prefix
            .extend_from_slice(&bytes[..room.min(bytes.len())]);
        if bytes.len() >= TAIL_HASH_WINDOW_BYTES {
            // A large record replaces the whole tail with its own last window.
            self.tail.clear();
            self.tail
                .extend_from_slice(&bytes[bytes.len() - TAIL_HASH_WINDOW_BYTES..]);
            return;
        }
        if self.tail.len() + bytes.len() > TAIL_BUFFER_MAX_BYTES {
            let excess = self.tail.len().saturating_sub(TAIL_HASH_WINDOW_BYTES);
            self.tail.drain(..excess);
        }
        self.tail.extend_from_slice(bytes);
    }

    /// The newest [`TAIL_HASH_WINDOW_BYTES`] consumed bytes, or all of them.
    pub(super) fn tail_window(&self) -> &[u8] {
        &self.tail[self.tail.len().saturating_sub(TAIL_HASH_WINDOW_BYTES)..]
    }
}
