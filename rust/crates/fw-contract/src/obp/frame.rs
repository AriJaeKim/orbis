use super::{ObpError, dict};

/// Cap both the length on the wire (excluding header) and the expanded payload.
pub const MAX_OBP_FRAME_BYTES: usize = 262_144;
pub const VERSION: u8 = 1;

pub const HELLO: u8 = 0;
pub const PING: u8 = 1;
pub const SCALAR_TICK: u8 = 2;
pub const ENTITY_DELTA: u8 = 3;
pub const SNAPSHOT: u8 = 4;
pub const COMMAND: u8 = 5;
pub const RECEIPT: u8 = 6;
pub const ERROR: u8 = 7;

pub const CODEC_RAW: u8 = 0;
pub const CODEC_SCALAR_BITMASK: u8 = 1;
pub const CODEC_DEFLATE_DICT: u8 = 2;

pub const CONTROL: u8 = 0;
pub const TELEMETRY: u8 = 1;
pub const ENTITIES: u8 = 2;
pub const PACING: u8 = 3;
pub const QUOTA: u8 = 4;
pub const APPROVALS: u8 = 5;
pub const SECRETS: u8 = 6;
pub const ESTOP: u8 = 7;

pub(super) fn put_varint(out: &mut Vec<u8>, mut n: u64) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

/// Canonical unsigned LEB128. Only one data bit fits in the tenth octet.
pub(super) fn varint(input: &mut &[u8]) -> Result<u64, ObpError> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (&b, rest) = input.split_first().ok_or(ObpError::InvalidVarint)?;
        *input = rest;
        if (shift == 63 && b > 1) || (shift > 0 && b == 0) {
            return Err(ObpError::InvalidVarint);
        }
        value |= u64::from(b & 127) << shift;
        if b < 128 {
            return Ok(value);
        }
    }
    Err(ObpError::InvalidVarint)
}

fn validate(kind: u8, codec: u8, domain: u8) -> Result<(), ObpError> {
    if matches!(domain, APPROVALS | SECRETS | ESTOP) && codec != CODEC_RAW {
        return Err(ObpError::CompressionForbiddenForSensitiveDomain);
    }
    if kind > ERROR
        || domain > ESTOP
        || codec > CODEC_DEFLATE_DICT
        || (kind == SCALAR_TICK) != (codec == CODEC_SCALAR_BITMASK)
        || (matches!(kind, HELLO | PING) && (domain != CONTROL || codec != CODEC_RAW))
    {
        return Err(ObpError::InvalidHeader);
    }
    Ok(())
}

fn check_length(kind: u8, len: usize) -> Result<(), ObpError> {
    if len > MAX_OBP_FRAME_BYTES {
        return Err(ObpError::FrameTooLarge);
    }
    if kind == PING && len > 2 {
        return Err(ObpError::InvalidLength);
    }
    Ok(())
}

/// Layout: kind (bits 7..5), codec (4..3), domain (2..0), 1..3 length bytes,
/// then the encoded payload. The decoded payload excludes the dictionary ID.
#[derive(Debug, Eq, PartialEq)]
pub struct Frame {
    pub kind: u8,
    pub codec: u8,
    pub domain: u8,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn encode(kind: u8, codec: u8, domain: u8, payload: &[u8]) -> Result<Vec<u8>, ObpError> {
        validate(kind, codec, domain)?;
        check_length(kind, payload.len())?;
        let compressed;
        let bytes = if codec == CODEC_DEFLATE_DICT {
            compressed = dict::deflate(payload)?;
            check_length(kind, compressed.len())?;
            &compressed[..]
        } else {
            payload
        };
        let mut out = Vec::with_capacity(4 + bytes.len());
        out.push(kind << 5 | codec << 3 | domain);
        put_varint(&mut out, bytes.len() as u64);
        out.extend_from_slice(bytes);
        Ok(out)
    }

    /// Checks the envelope and decompresses it. Use [Hello::decode] or
    /// [super::decode_delta] for typed payload validation.
    pub fn decode(input: &[u8]) -> Result<Self, ObpError> {
        let (&header, mut rest) = input.split_first().ok_or(ObpError::InvalidHeader)?;
        let (kind, codec, domain) = (header >> 5, (header >> 3) & 3, header & 7);
        validate(kind, codec, domain)?;
        let len = usize::try_from(varint(&mut rest)?).map_err(|_| ObpError::FrameTooLarge)?;
        check_length(kind, len)?;
        if len != rest.len() {
            return Err(ObpError::InvalidLength);
        }
        let payload = if codec == CODEC_DEFLATE_DICT {
            dict::inflate(rest)?
        } else {
            rest.to_vec()
        };
        Ok(Self {
            kind,
            codec,
            domain,
            payload,
        })
    }
}

/// Version 1 uses unsigned counters, two opaque 32-byte digests and a u64 capability set.
#[derive(Debug, Eq, PartialEq)]
pub struct Hello {
    pub version: u8,
    pub epoch: u64,
    pub cursor: u64,
    pub schema_hash: [u8; 32],
    pub bundle_hash: [u8; 32],
    pub capabilities_mask: u64,
}

impl Hello {
    pub fn encode(&self) -> Result<Vec<u8>, ObpError> {
        if self.version != VERSION {
            return Err(ObpError::InvalidHello);
        }
        let mut payload = vec![self.version];
        put_varint(&mut payload, self.epoch);
        put_varint(&mut payload, self.cursor);
        payload.extend_from_slice(&self.schema_hash);
        payload.extend_from_slice(&self.bundle_hash);
        put_varint(&mut payload, self.capabilities_mask);
        Frame::encode(HELLO, CODEC_RAW, CONTROL, &payload)
    }

    pub fn decode(wire: &[u8]) -> Result<Self, ObpError> {
        let frame = Frame::decode(wire)?;
        let Some((&VERSION, mut rest)) = frame.payload.split_first() else {
            return Err(ObpError::InvalidHello);
        };
        if frame.kind != HELLO {
            return Err(ObpError::InvalidHello);
        }
        let epoch = varint(&mut rest)?;
        let cursor = varint(&mut rest)?;
        let (schema_hash, rest) = rest.split_first_chunk().ok_or(ObpError::InvalidHello)?;
        let (bundle_hash, mut rest) = rest.split_first_chunk().ok_or(ObpError::InvalidHello)?;
        let capabilities_mask = varint(&mut rest)?;
        if !rest.is_empty() {
            return Err(ObpError::InvalidHello);
        }
        Ok(Self {
            version: VERSION,
            epoch,
            cursor,
            schema_hash: *schema_hash,
            bundle_hash: *bundle_hash,
            capabilities_mask,
        })
    }
}
