use std::io::{self, BufRead, Read};

use crate::meter::MeterError;

/// Largest quota or probe response Fleet Watch will read (1 MiB). Larger
/// responses are rejected, never truncated.
pub const MAX_QUOTA_RESPONSE_BYTES: usize = 1024 * 1024;

/// Reads a whole line or returns an error as soon as it exceeds the limit.
pub(crate) fn read_line(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
    limit: usize,
) -> io::Result<usize> {
    line.clear();
    let len = Read::take(reader, (limit + 1) as u64).read_until(b'\n', line)?;
    if len > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(len)
}

/// Reads a whole response, failing closed with `InvalidData` once it exceeds
/// `limit`. At most `limit + 1` bytes are ever buffered.
pub(crate) fn read_bounded(reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let len = reader.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    if len > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

/// Reads a quota or probe response under [`MAX_QUOTA_RESPONSE_BYTES`]. Oversized
/// responses are `InvalidData`; other read failures are `Unavailable`.
pub(crate) fn read_quota_response(reader: impl Read) -> Result<Vec<u8>, MeterError> {
    read_bounded(reader, MAX_QUOTA_RESPONSE_BYTES).map_err(|e| match e.kind() {
        io::ErrorKind::InvalidData => MeterError::InvalidData,
        _ => MeterError::Unavailable,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An endless reader that counts how many bytes were pulled from it.
    struct Endless<'a>(&'a mut u64);
    impl Read for Endless<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            buf.fill(b'x');
            *self.0 += buf.len() as u64;
            Ok(buf.len())
        }
    }

    #[test]
    fn quota_cap_is_one_mebibyte() {
        assert_eq!(MAX_QUOTA_RESPONSE_BYTES, 1_048_576);
    }

    #[test]
    fn accepts_payload_at_the_cap() {
        let body = vec![b'a'; MAX_QUOTA_RESPONSE_BYTES];
        let read = read_bounded(body.as_slice(), MAX_QUOTA_RESPONSE_BYTES).unwrap();
        assert_eq!(read.len(), MAX_QUOTA_RESPONSE_BYTES);
    }

    #[test]
    fn rejects_payload_over_the_cap() {
        let body = vec![b'a'; MAX_QUOTA_RESPONSE_BYTES + 1];
        let err = read_bounded(body.as_slice(), MAX_QUOTA_RESPONSE_BYTES).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn endless_stream_fails_closed_without_unbounded_reads() {
        let mut pulled = 0;
        let err = read_bounded(Endless(&mut pulled), MAX_QUOTA_RESPONSE_BYTES).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(pulled, (MAX_QUOTA_RESPONSE_BYTES + 1) as u64);
        let mut pulled = 0;
        assert_eq!(
            read_quota_response(Endless(&mut pulled)),
            Err(MeterError::InvalidData)
        );
    }

    #[test]
    fn endless_line_fails_closed() {
        let mut pulled = 0;
        let mut reader = io::BufReader::new(Endless(&mut pulled));
        let mut line = Vec::new();
        let err = read_line(&mut reader, &mut line, MAX_QUOTA_RESPONSE_BYTES).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(line.len() <= MAX_QUOTA_RESPONSE_BYTES + 1);
    }
}
